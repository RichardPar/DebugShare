//! Invite codes: admins create them, people use one to make their own account.

use super::*;

const SIGNUP_HTML: &str = include_str!("../static/signup.html");
/// No look-alike characters (0/O, 1/I/L), so codes can be read out or typed by hand.
const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 12;

#[derive(Clone, Serialize, Deserialize)]
pub struct Invite {
    /// Canonical form: upper case, no dashes.
    pub code: String,
    pub note: String,
    pub created_by: String,
    pub created: u64,
    pub expires: Option<u64>,
    pub max_uses: u32,
    pub used_by: Vec<String>,
}

impl Invite {
    fn usable(&self, now: u64) -> bool {
        (self.used_by.len() as u32) < self.max_uses && self.expires.is_none_or(|e| now < e)
    }
}

fn new_code() -> String {
    let mut buf = [0u8; CODE_LEN];
    OsRng.fill_bytes(&mut buf);
    // 256 % 31 bias is negligible for an invite code.
    buf.iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

/// Accept "abcd-efgh-jkmn", " ABCD EFGH JKMN " etc.
fn canonical(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn pretty(code: &str) -> String {
    code.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

#[derive(Serialize)]
pub struct InviteView {
    code: String,
    note: String,
    created_by: String,
    created: u64,
    expires: Option<u64>,
    max_uses: u32,
    used_by: Vec<String>,
    status: &'static str,
}

fn view(i: &Invite, now: u64) -> InviteView {
    let status = if (i.used_by.len() as u32) >= i.max_uses {
        "used up"
    } else if i.expires.is_some_and(|e| now >= e) {
        "expired"
    } else {
        "active"
    };
    InviteView {
        code: pretty(&i.code),
        note: i.note.clone(),
        created_by: i.created_by.clone(),
        created: i.created,
        expires: i.expires,
        max_uses: i.max_uses,
        used_by: i.used_by.clone(),
        status,
    }
}

// ---------- admin ----------

pub async fn list(_a: AdminUser, State(st): St) -> Json<Vec<InviteView>> {
    let now = now_secs();
    let invites = st.invites.read().await;
    let mut out: Vec<_> = invites.iter().map(|i| view(i, now)).collect();
    out.sort_by(|a, b| b.created.cmp(&a.created));
    Json(out)
}

#[derive(Deserialize)]
pub struct NewInvite {
    #[serde(default)]
    note: String,
    /// 0 = never expires
    #[serde(default = "default_days")]
    days: u64,
    #[serde(default = "default_uses")]
    uses: u32,
}
fn default_days() -> u64 {
    7
}
fn default_uses() -> u32 {
    1
}

pub async fn create(
    AdminUser(me): AdminUser,
    State(st): St,
    Json(b): Json<NewInvite>,
) -> R<Json<InviteView>> {
    if !(1..=100).contains(&b.uses) {
        return Err(AppError::bad("uses must be between 1 and 100"));
    }
    if b.days > 365 {
        return Err(AppError::bad("expiry can be at most 365 days"));
    }
    let now = now_secs();
    let inv = Invite {
        code: new_code(),
        note: b
            .note
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect::<String>()
            .trim()
            .to_string(),
        created_by: me.username,
        created: now,
        expires: (b.days > 0).then(|| now + b.days * 86400),
        max_uses: b.uses,
        used_by: Vec::new(),
    };
    let mut invites = st.invites.write().await;
    invites.push(inv.clone());
    save_json(&st.invites_path, &*invites).await?;
    Ok(Json(view(&inv, now)))
}

pub async fn revoke(_a: AdminUser, State(st): St, Path(code): Path<String>) -> R<StatusCode> {
    let code = canonical(&code);
    let mut invites = st.invites.write().await;
    let before = invites.len();
    invites.retain(|i| i.code != code);
    if invites.len() == before {
        return Err(AppError(StatusCode::NOT_FOUND, "no such invite".into()));
    }
    save_json(&st.invites_path, &*invites).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- public sign-up ----------

pub async fn signup_page() -> Response {
    (
        [
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Html(SIGNUP_HTML.replace("{{APP_NAME}}", APP_NAME).replace("{{V}}", asset_version())),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct SignupBody {
    code: String,
    username: String,
    password: String,
}

fn bad_code() -> AppError {
    AppError(
        StatusCode::FORBIDDEN,
        "that invite code is not valid (wrong, expired or already used)".into(),
    )
}

pub async fn signup(
    State(st): St,
    Extension(c): Extension<status::ClientIp>,
    headers: HeaderMap,
    Json(b): Json<SignupBody>,
) -> R<Response> {
    if let Some(wait) = st.monitor.blocked_for(&c) {
        return Err(AppError(
            StatusCode::TOO_MANY_REQUESTS,
            format!("too many failed attempts – try again in {} min", wait.div_ceil(60)),
        ));
    }
    let code = canonical(&b.code);
    let username = b.username.trim().to_string();

    let code_ok = st
        .invites
        .read()
        .await
        .iter()
        .any(|i| i.code == code && i.usable(now_secs()));
    if !code_ok {
        st.monitor
            .attempt(&c, "sign-up", &username, Err("bad invite code"));
        tokio::time::sleep(Duration::from_millis(700)).await; // slow down guessing
        return Err(bad_code());
    }
    if !valid_username(&username) {
        return Err(AppError::bad(
            "username: 1-32 chars, letters, digits, _ - . (starting with a letter or digit)",
        ));
    }
    if b.password.len() < MIN_PASSWORD {
        return Err(AppError::bad(format!("password must be at least {MIN_PASSWORD} characters")));
    }
    let hash = hash_pw_async(b.password).await;

    // Re-check everything under the write locks (users before invites, always).
    {
        let mut users = st.users.write().await;
        let mut invites = st.invites.write().await;
        if users
            .iter()
            .any(|u| u.username.eq_ignore_ascii_case(&username))
        {
            st.monitor
                .attempt(&c, "sign-up", &username, Err("username taken"));
            return Err(AppError(
                StatusCode::CONFLICT,
                "that username is taken".into(),
            ));
        }
        let inv = invites
            .iter_mut()
            .find(|i| i.code == code && i.usable(now_secs()))
            .ok_or_else(bad_code)?;
        inv.used_by.push(username.clone());
        tokio::fs::create_dir_all(st.home(&username)).await?;
        users.push(UserRec {
            username: username.clone(),
            hash,
            admin: false,
            quota: None,
        });
        st.save_users(&users).await?;
        save_json(&st.invites_path, &*invites).await?;
    }
    println!(
        "New account '{username}' created with an invite code from {} ({})",
        c.ip, c.via
    );
    st.monitor.attempt(&c, "sign-up", &username, Ok(()));
    Ok((
        [(header::SET_COOKIE, st.start_session(username, &c, &headers))],
        StatusCode::NO_CONTENT,
    )
        .into_response())
}
