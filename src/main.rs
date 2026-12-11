//! DebugShare - a tiny self-hosted file dump with logins and an admin user manager.

use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{
        SaltString,
        rand_core::{OsRng, RngCore},
    },
};
use axum::{
    Form, Json, Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Extension, FromRequestParts, Multipart, Path, Query, State,
        multipart::MultipartError,
    },
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use tokio::{io::AsyncWriteExt, sync::RwLock};
use tokio_util::io::ReaderStream;

mod files;
mod gifs;
mod settings;
mod invites;
mod messenger;
mod quota;
mod serial;
mod status;
mod uploads;

const APP_NAME: &str = "DebugShare";
/// Taken from Cargo.toml, so bumping `version` there is the only step.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const COOKIE: &str = "debugshare_session";
const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// A login is never kept longer than this, even if it is used every day.
const SESSION_MAX_AGE: u64 = 30 * 24 * 3600;
const MIN_PASSWORD: usize = 8;

const INDEX_HTML: &str = include_str!("../static/index.html");
const LOGIN_HTML: &str = include_str!("../static/login.html");
const XTERM_JS: &str = include_str!("../static/vendor/xterm.js");
const XTERM_CSS: &str = include_str!("../static/vendor/xterm.css");
const XTERM_FIT_JS: &str = include_str!("../static/vendor/addon-fit.js");
const MESSENGER_JS: &str = include_str!("../static/messenger.js");
const FLASH_JS: &str = include_str!("../static/flash.js");
const ESPTOOL_JS: &str = include_str!("../static/vendor/esptool.js");
const LOGO_SVG: &str = include_str!("../static/logo.svg");

// ---------- state ----------

#[derive(Clone, Serialize, Deserialize)]
struct UserRec {
    username: String,
    hash: String,
    admin: bool,
    /// Storage limit in bytes; None = the default, quota::UNLIMITED = no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quota: Option<u64>,
}

struct Session {
    /// Public id for the admin status page (the cookie token itself is never shown).
    id: String,
    username: String,
    expires: Instant,
    ip: String,
    via: &'static str,
    ua: String,
    created: u64,
    last_seen: u64,
}

struct AppState {
    /// One private folder per user: <data>/home/<username>/
    home_dir: PathBuf,
    /// In-progress uploads (same filesystem as home_dir).
    tmp_dir: PathBuf,
    users_path: PathBuf,
    shares_path: PathBuf,
    shares: RwLock<Vec<files::ShareRec>>,
    invites_path: PathBuf,
    invites: RwLock<Vec<invites::Invite>>,
    users: RwLock<Vec<UserRec>>,
    sessions: Mutex<HashMap<String, Session>>,
    secure_cookie: bool,
    streams: serial::Streams,
    uploads: uploads::Uploads,
    monitor: status::Monitor,
    usage: quota::UsageCache,
    messenger: messenger::Hub,
    gifs: gifs::Library,
    settings: settings::Store,
}

type St = State<Arc<AppState>>;

// ---------- errors ----------

struct AppError(StatusCode, String);

impl AppError {
    fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        eprintln!("io error: {e}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "I/O error".into())
    }
}

impl From<MultipartError> for AppError {
    fn from(e: MultipartError) -> Self {
        Self(StatusCode::BAD_REQUEST, format!("upload error: {e}"))
    }
}

type R<T> = Result<T, AppError>;

// ---------- helpers ----------

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_pw(pw: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .expect("hashing failed")
        .to_string()
}

fn verify_pw(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

async fn hash_pw_async(pw: String) -> String {
    tokio::task::spawn_blocking(move || hash_pw(&pw))
        .await
        .unwrap()
}

async fn verify_pw_async(pw: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || verify_pw(&pw, &hash))
        .await
        .unwrap_or(false)
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Reduce an uploaded filename to a safe basename, or None if nothing usable is left.
fn sanitize(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next()?;
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_string();
    if cleaned.is_empty() || cleaned.len() > 255 {
        None
    } else {
        Some(cleaned)
    }
}

fn valid_username(u: &str) -> bool {
    (1..=32).contains(&u.len())
        && u.starts_with(|c: char| c.is_ascii_alphanumeric()) // also keeps "." / ".." out of home paths
        && u.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Move a finished temp upload to its final name without ever overwriting an existing file.
fn place_file(dir: &FsPath, tmp: &FsPath, name: &str) -> std::io::Result<String> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 0..10_000 {
        let candidate = if n == 0 {
            name.to_string()
        } else {
            format!("{stem} ({n}){ext}")
        };
        match std::fs::hard_link(tmp, dir.join(&candidate)) {
            Ok(()) => {
                let _ = std::fs::remove_file(tmp);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // Filesystems without hard links (exFAT/FAT USB disks): check-then-rename.
            Err(_) => {
                let target = dir.join(&candidate);
                if target.exists() {
                    continue;
                }
                std::fs::rename(tmp, &target).or_else(|_| {
                    std::fs::copy(tmp, &target)?;
                    std::fs::remove_file(tmp)
                })?;
                return Ok(candidate);
            }
        }
    }
    Err(std::io::Error::other("too many files with the same name"))
}

/// Atomically write a JSON file readable only by the service user.
async fn save_json<T: Serialize + ?Sized>(path: &FsPath, value: &T) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap()).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await?;
    }
    tokio::fs::rename(&tmp, path).await
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl AppState {
    async fn save_users(&self, users: &[UserRec]) -> std::io::Result<()> {
        save_json(&self.users_path, users).await
    }

    fn drop_sessions_for(&self, username: &str) {
        self.sessions
            .lock()
            .unwrap()
            .retain(|_, s| s.username != username);
    }

    /// Log a user in: create a session and return the Set-Cookie value.
    fn start_session(&self, username: String, c: &status::ClientIp, headers: &HeaderMap) -> String {
        let token = random_hex(32);
        let mut sessions = self.sessions.lock().unwrap();
        let now = Instant::now();
        sessions.retain(|_, s| s.expires > now);
        sessions.insert(
            token.clone(),
            Session {
                id: random_hex(8),
                username,
                expires: now + SESSION_TTL,
                ip: c.ip.clone(),
                via: c.via,
                ua: status::user_agent(headers),
                created: now_secs(),
                last_seen: now_secs(),
            },
        );
        self.session_cookie(&token, SESSION_TTL.as_secs(), c.https)
    }

    /// Log out every session of `username` except the one with `keep` as its token.
    fn drop_other_sessions(&self, username: &str, keep: &str) {
        self.sessions.lock().unwrap().retain(|t, s| s.username != username || t == keep);
    }

    /// `Secure` (HTTPS-only) whenever the browser came over HTTPS, or always with
    /// DEBUGSHARE_SECURE_COOKIE=1. LAN logins over plain http still work.
    fn session_cookie(&self, token: &str, max_age: u64, https: bool) -> String {
        format!(
            "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
            if self.secure_cookie || https { "; Secure" } else { "" }
        )
    }
}

// ---------- auth extractors ----------

struct CurrentUser {
    username: String,
    admin: bool,
}

fn unauthorized(parts: &Parts) -> Response {
    if parts.uri.path().starts_with("/api/") || parts.uri.path().starts_with("/ws/") {
        AppError(StatusCode::UNAUTHORIZED, "not logged in".into()).into_response()
    } else {
        Redirect::to("/login").into_response()
    }
}

impl FromRequestParts<Arc<AppState>> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<AppState>) -> Result<Self, Response> {
        let token = cookie_value(&parts.headers, COOKIE).ok_or_else(|| unauthorized(parts))?;
        let username = {
            let mut sessions = st.sessions.lock().unwrap();
            match sessions.get_mut(&token) {
                Some(s) if s.expires > Instant::now() && now_secs().saturating_sub(s.created) < SESSION_MAX_AGE => {
                    s.expires = Instant::now() + SESSION_TTL;
                    s.last_seen = now_secs();
                    if let Some(c) = parts.extensions.get::<status::ClientIp>() {
                        if s.ip != c.ip {
                            s.ip = c.ip.clone();
                            s.via = c.via;
                        }
                    }
                    s.username.clone()
                }
                _ => {
                    sessions.remove(&token);
                    return Err(unauthorized(parts));
                }
            }
        };
        let users = st.users.read().await;
        let u = users
            .iter()
            .find(|u| u.username == username)
            .ok_or_else(|| unauthorized(parts))?;
        Ok(CurrentUser {
            username: u.username.clone(),
            admin: u.admin,
        })
    }
}

struct AdminUser(CurrentUser);

impl FromRequestParts<Arc<AppState>> for AdminUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<AppState>) -> Result<Self, Response> {
        let u = CurrentUser::from_request_parts(parts, st).await?;
        if !u.admin {
            return Err(AppError(StatusCode::FORBIDDEN, "admin only".into()).into_response());
        }
        Ok(AdminUser(u))
    }
}

// ---------- pages & login ----------

/// Changes whenever an embedded asset changes. Asset URLs carry it (`?v=`), so Cloudflare's
/// and browsers' caches never serve an old script with a new page.
fn asset_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let mut h: u64 = 0xcbf29ce484222325; // FNV-1a
        for part in [XTERM_JS, XTERM_CSS, XTERM_FIT_JS, MESSENGER_JS, FLASH_JS, ESPTOOL_JS, LOGO_SVG] {
            for b in part.bytes() {
                h = (h ^ b as u64).wrapping_mul(0x100000001b3);
            }
        }
        format!("{:x}", h & 0xffff_ffff)
    })
}

async fn index(_u: CurrentUser) -> Response {
    (
        [(header::CACHE_CONTROL, "no-cache")],
        Html(
            INDEX_HTML
                .replace("{{APP_NAME}}", APP_NAME)
                .replace("{{VERSION}}", VERSION)
                .replace("{{V}}", asset_version()),
        ),
    )
        .into_response()
}

async fn login_page() -> Html<String> {
    Html(LOGIN_HTML.replace("{{APP_NAME}}", APP_NAME).replace("{{V}}", asset_version()))
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

/// A real Argon2 hash to check against when the username doesn't exist, so unknown and
/// known usernames take the same time (no guessing which accounts exist).
fn dummy_hash() -> String {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_pw(&random_hex(16))).clone()
}

async fn login(
    State(st): St,
    Extension(c): Extension<status::ClientIp>,
    headers: HeaderMap,
    Form(f): Form<LoginForm>,
) -> Response {
    if let Some(wait) = st.monitor.blocked_for(&c) {
        println!("Blocked login from {} ({}): too many failures, {wait}s left", c.ip, c.via);
        return Redirect::to(&format!("/login?locked={}", wait.div_ceil(60))).into_response();
    }
    tokio::time::sleep(st.monitor.user_delay(&f.username)).await;
    let hash = {
        let users = st.users.read().await;
        users
            .iter()
            .find(|u| u.username == f.username)
            .map(|u| u.hash.clone())
    };
    let known = hash.is_some();
    let ok = verify_pw_async(f.password, hash.unwrap_or_else(dummy_hash)).await;
    let result = match (known, ok) {
        (true, true) => Ok(()),
        (true, false) => Err("wrong password"),
        (false, _) => Err("unknown user"),
    };
    st.monitor.attempt(&c, "login", &f.username, result);
    if result.is_err() {
        tokio::time::sleep(Duration::from_millis(500)).await;
        return Redirect::to("/login?error=1").into_response();
    }
    (
        [(
            header::SET_COOKIE,
            st.start_session(f.username, &c, &headers),
        )],
        Redirect::to("/"),
    )
        .into_response()
}

async fn logout(State(st): St, Extension(c): Extension<status::ClientIp>, headers: HeaderMap) -> Response {
    if let Some(t) = cookie_value(&headers, COOKIE) {
        st.sessions.lock().unwrap().remove(&t);
    }
    (
        [(header::SET_COOKIE, st.session_cookie("", 0, c.https))],
        Redirect::to("/login"),
    )
        .into_response()
}

fn asset(ctype: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, ctype),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

// ---------- me ----------

async fn me(u: CurrentUser, State(st): St) -> Json<serde_json::Value> {
    let storage = quota::summary(&st, &u.username).await;
    let klipy = settings::klipy_for(&st, &u.username).await;
    Json(serde_json::json!({ "username": u.username, "admin": u.admin, "app": APP_NAME, "storage": storage, "klipy": klipy }))
}

#[derive(Deserialize)]
struct ChangePw {
    current: String,
    new: String,
}

async fn change_my_password(
    u: CurrentUser,
    State(st): St,
    headers: HeaderMap,
    Json(b): Json<ChangePw>,
) -> R<StatusCode> {
    if b.new.len() < MIN_PASSWORD {
        return Err(AppError::bad(format!("password must be at least {MIN_PASSWORD} characters")));
    }
    let old_hash = {
        let users = st.users.read().await;
        users
            .iter()
            .find(|x| x.username == u.username)
            .map(|x| x.hash.clone())
            .unwrap_or_default()
    };
    if !verify_pw_async(b.current, old_hash).await {
        return Err(AppError(
            StatusCode::FORBIDDEN,
            "current password is wrong".into(),
        ));
    }
    let new_hash = hash_pw_async(b.new).await;
    let mut users = st.users.write().await;
    if let Some(x) = users.iter_mut().find(|x| x.username == u.username) {
        x.hash = new_hash;
    }
    st.save_users(&users).await?;
    drop(users);
    // Anyone else logged in as you (another device, or someone who had your password) is logged out.
    st.drop_other_sessions(&u.username, &cookie_value(&headers, COOKIE).unwrap_or_default());
    Ok(StatusCode::NO_CONTENT)
}

// ---------- admin: users ----------

#[derive(Serialize)]
struct UserView {
    username: String,
    admin: bool,
    used: u64,
    /// effective limit (None = unlimited)
    limit: Option<u64>,
    /// the user's own setting: None = default
    custom: Option<u64>,
}

async fn list_users(_a: AdminUser, State(st): St) -> Json<serde_json::Value> {
    let list: Vec<(String, bool, Option<u64>)> =
        st.users.read().await.iter().map(|u| (u.username.clone(), u.admin, u.quota)).collect();
    let mut out = Vec::new();
    for (username, admin, custom) in list {
        out.push(UserView {
            used: quota::used(&st, &username).await,
            limit: quota::limit(&st, &username).await,
            username,
            admin,
            custom,
        });
    }
    Json(serde_json::json!({ "users": out, "default_limit": quota::default_limit() }))
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
    #[serde(default)]
    admin: bool,
}

async fn create_user(_a: AdminUser, State(st): St, Json(b): Json<NewUser>) -> R<StatusCode> {
    if !valid_username(&b.username) {
        return Err(AppError::bad(
            "username: 1-32 chars, letters, digits, _ - .",
        ));
    }
    if b.password.len() < MIN_PASSWORD {
        return Err(AppError::bad(format!("password must be at least {MIN_PASSWORD} characters")));
    }
    let hash = hash_pw_async(b.password).await;
    let mut users = st.users.write().await;
    if users.iter().any(|u| u.username.eq_ignore_ascii_case(&b.username)) {
        return Err(AppError(StatusCode::CONFLICT, "user already exists".into()));
    }
    tokio::fs::create_dir_all(st.home(&b.username)).await?;
    users.push(UserRec {
        username: b.username,
        hash,
        admin: b.admin,
        quota: None,
    });
    st.save_users(&users).await?;
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
struct UpdateUser {
    password: Option<String>,
    admin: Option<bool>,
    /// "5G", "500M", "unlimited" or "default"
    quota: Option<String>,
}

async fn update_user(
    AdminUser(me): AdminUser,
    State(st): St,
    Path(name): Path<String>,
    Json(b): Json<UpdateUser>,
) -> R<StatusCode> {
    if b.admin == Some(false) && name == me.username {
        return Err(AppError::bad("you can't remove your own admin rights"));
    }
    let relogin = b.password.is_some() || b.admin.is_some();
    let new_hash = match b.password {
        Some(p) if p.len() < MIN_PASSWORD => {
            return Err(AppError::bad(format!("password must be at least {MIN_PASSWORD} characters")));
        }
        Some(p) => Some(hash_pw_async(p).await),
        None => None,
    };
    let mut users = st.users.write().await;
    let u = users
        .iter_mut()
        .find(|u| u.username == name)
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such user".into()))?;
    if let Some(h) = new_hash {
        u.hash = h;
    }
    if let Some(a) = b.admin {
        u.admin = a;
    }
    if let Some(q) = &b.quota {
        u.quota = quota::parse_size(q).map_err(AppError::bad)?;
    }
    st.save_users(&users).await?;
    drop(users);
    // A new password or changed rights take effect immediately (a quota change doesn't need it).
    if name != me.username && relogin {
        st.drop_sessions_for(&name);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_user(
    AdminUser(me): AdminUser,
    State(st): St,
    Path(name): Path<String>,
) -> R<StatusCode> {
    if name == me.username {
        return Err(AppError::bad("you can't delete yourself"));
    }
    let mut users = st.users.write().await;
    let before = users.len();
    users.retain(|u| u.username != name);
    if users.len() == before {
        return Err(AppError(StatusCode::NOT_FOUND, "no such user".into()));
    }
    st.save_users(&users).await?;
    drop(users);
    st.drop_sessions_for(&name);
    quota::forget(&st, &name);
    files::forget_user(&st, &name).await?;
    messenger::forget_user(&st, &name).await?;
    gifs::forget_user(&st, &name).await;
    settings::forget_user(&st, &name).await;
    // Their private files go with them.
    let home = st.home(&name);
    if tokio::fs::metadata(&home).await.is_ok() {
        tokio::fs::remove_dir_all(&home).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------- browser security ----------

/// Runs on every request:
/// * refuses state-changing requests sent from another site (on top of SameSite=Strict
///   cookies and JSON-only APIs);
/// * adds headers that stop framing (clickjacking), MIME sniffing, and loading scripts or
///   connections from anywhere but this site.
async fn security(State(st): St, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use axum::http::{HeaderValue, Method};
    let unsafe_method = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let cross_site = req.headers().get("sec-fetch-site").is_some_and(|v| v == "cross-site");
    if unsafe_method && (cross_site || !serial::origin_ok(req.headers())) {
        return AppError(StatusCode::FORBIDDEN, "cross-site request refused".into()).into_response();
    }
    let https = req.extensions().get::<status::ClientIp>().is_some_and(|c| c.https);
    // Same-host WebSockets, spelled out for browsers whose 'self' doesn't cover ws:/wss:.
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)))
        .unwrap_or("")
        .to_string();
    // KLIPY GIF search (when an admin switched it on): browsers call its API and load its
    // media directly, as KLIPY requires. Otherwise nothing outside this site is reachable.
    let (klipy_api, klipy_media) = if st.settings.klipy_on().await {
        (format!(" {}", settings::KLIPY_API), format!(" {}", settings::KLIPY_MEDIA.join(" ")))
    } else {
        (String::new(), String::new())
    };
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let csp = format!(
        "default-src 'self'; script-src 'self' 'unsafe-inline' blob:; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:{klipy_media}; media-src 'self' blob:{klipy_media}; worker-src 'self' blob:; \
         connect-src 'self'{}{klipy_api}; frame-ancestors 'none'; base-uri 'none'; object-src 'none'; form-action 'self'",
        if host.is_empty() { String::new() } else { format!(" ws://{host} wss://{host}") }
    );
    let mut set = |k: &'static str, v: &str| {
        if !h.contains_key(k) {
            if let Ok(v) = HeaderValue::from_str(v) {
                h.insert(k, v);
            }
        }
    };
    set("content-security-policy", &csp);
    set("x-content-type-options", "nosniff");
    set("x-frame-options", "DENY");
    set("referrer-policy", "same-origin");
    set("cross-origin-opener-policy", "same-origin");
    set(
        "permissions-policy",
        "camera=(self), microphone=(self), display-capture=(self), serial=(self), geolocation=(), payment=(), usb=()",
    );
    if https {
        set("strict-transport-security", "max-age=15552000");
    }
    res
}

// ---------- main ----------

#[tokio::main]
async fn main() {
    if std::env::args().skip(1).any(|a| a == "--version" || a == "-V") {
        println!("{APP_NAME} {VERSION}");
        return;
    }
    let bind = std::env::var("DEBUGSHARE_BIND").unwrap_or_else(|_| "0.0.0.0:8090".into());
    let data_dir =
        PathBuf::from(std::env::var("DEBUGSHARE_DATA").unwrap_or_else(|_| "./data".into()));
    let secure_cookie =
        std::env::var("DEBUGSHARE_SECURE_COOKIE").is_ok_and(|v| v == "1" || v == "true");

    let home_dir = data_dir.join("home");
    let tmp_dir = data_dir.join("tmp");
    let users_path = data_dir.join("users.json");
    let shares_path = data_dir.join("shares.json");
    std::fs::create_dir_all(&home_dir).expect("cannot create data directory");
    // Clean up interrupted uploads.
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("cannot create tmp directory");

    let users: Vec<UserRec> = match std::fs::read(&users_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("users.json is corrupt"),
        Err(_) => Vec::new(),
    };
    let invites_path = data_dir.join("invites.json");
    let invites: Vec<invites::Invite> = match std::fs::read(&invites_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("invites.json is corrupt"),
        Err(_) => Vec::new(),
    };
    let shares: Vec<files::ShareRec> = match std::fs::read(&shares_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("shares.json is corrupt"),
        Err(_) => Vec::new(),
    };

    let state = Arc::new(AppState {
        home_dir,
        tmp_dir,
        users_path,
        shares_path,
        shares: RwLock::new(shares),
        invites_path,
        invites: RwLock::new(invites),
        users: RwLock::new(users),
        sessions: Mutex::new(HashMap::new()),
        secure_cookie,
        streams: Mutex::new(HashMap::new()),
        uploads: Mutex::new(HashMap::new()),
        monitor: status::Monitor::new(),
        usage: Mutex::new(HashMap::new()),
        messenger: messenger::Hub::load(&data_dir),
        gifs: gifs::Library::load(&data_dir),
        settings: settings::Store::load(&data_dir),
    });

    // First run: create an admin account.
    {
        let mut users = state.users.write().await;
        if users.is_empty() {
            let (pw, generated) = match std::env::var("DEBUGSHARE_ADMIN_PASSWORD") {
                Ok(p) if !p.is_empty() => (p, false),
                _ => (random_hex(8), true),
            };
            users.push(UserRec {
                username: "admin".into(),
                hash: hash_pw(&pw),
                admin: true,
                quota: None,
            });
            state
                .save_users(&users)
                .await
                .expect("cannot write users.json");
            if generated {
                println!("Created initial user 'admin' with password: {pw}");
            } else {
                println!("Created initial user 'admin' from DEBUGSHARE_ADMIN_PASSWORD");
            }
        }
        for u in users.iter() {
            std::fs::create_dir_all(state.home(&u.username)).expect("cannot create home folder");
        }
    }

    let app = Router::new()
        .route("/", get(index))
        .route("/login", get(login_page).post(login))
        .route("/signup", get(invites::signup_page))
        .route("/api/signup", post(invites::signup))
        .route("/api/invites", get(invites::list).post(invites::create))
        .route("/api/invites/{code}", delete(invites::revoke))
        .route("/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/admin/settings", get(settings::get).put(settings::put))
        .route("/api/me/password", post(change_my_password))
        .route(
            "/static/xterm.js",
            get(|| async { asset("text/javascript", XTERM_JS) }),
        )
        .route(
            "/static/xterm.css",
            get(|| async { asset("text/css", XTERM_CSS) }),
        )
        .route(
            "/static/addon-fit.js",
            get(|| async { asset("text/javascript", XTERM_FIT_JS) }),
        )
        .route(
            "/static/flash.js",
            get(|| async { asset("text/javascript", FLASH_JS) }),
        )
        .route(
            "/static/esptool.js",
            get(|| async { asset("text/javascript", ESPTOOL_JS) }),
        )
        .route("/api/files", get(files::list).delete(files::delete))
        .route("/api/folders", post(files::mkdir))
        .route(
            "/api/upload",
            post(files::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/upload/start", post(uploads::start))
        .route(
            "/api/upload/{id}",
            put(uploads::put_chunk)
                .delete(uploads::cancel)
                .layer(DefaultBodyLimit::disable()),
        )
        .route("/api/upload/{id}/finish", post(uploads::finish))
        .route("/files/{root}", get(files::download_root))
        .route("/files/{root}/{*path}", get(files::download))
        .route("/api/people", get(files::people))
        .route("/api/shared-with-me", get(files::shared_with_me))
        .route(
            "/api/shares",
            get(files::my_shares).post(files::create_share),
        )
        .route("/api/shares/{id}", delete(files::delete_share))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/users/{name}", put(update_user).delete(delete_user))
        .route("/api/streams", get(serial::list))
        .route("/ws/serial/publish", get(serial::publish))
        .route("/ws/serial/view/{id}", get(serial::view))
        .route("/api/friends", get(messenger::list_friends))
        .route("/api/friends/request", post(messenger::request))
        .route("/api/friends/accept", post(messenger::accept))
        .route("/api/friends/{user}", delete(messenger::remove))
        .route(
            "/api/convs",
            get(messenger::list_convs).post(messenger::create_group),
        )
        .route("/api/convs/{id}", put(messenger::edit_group))
        .route("/api/convs/{id}/leave", post(messenger::leave_group))
        .route("/api/chat/{conv}", get(messenger::history))
        .route("/api/chat/{conv}/read", post(messenger::mark_read))
        .route("/api/chat/{conv}/msg/{id}", axum::routing::delete(messenger::delete_message))
        .route("/api/chat/{conv}/file/{id}", get(messenger::attachment))
        .route(
            "/api/gifs",
            get(gifs::list).post(gifs::upload).layer(DefaultBodyLimit::max(gifs::MAX_ITEM + 4096)),
        )
        .route("/api/gifs/from-chat", post(gifs::from_chat))
        .route("/api/gifs/{id}", get(gifs::file).put(gifs::retag).delete(gifs::remove))
        .route("/ws/call/{id}", get(messenger::media_socket))
        .route("/api/ice", get(messenger::ice))
        .route("/ws/messenger", get(messenger::socket))
        .route(
            "/static/logo.svg",
            get(|| async { asset("image/svg+xml", LOGO_SVG) }),
        )
        .route(
            "/favicon.ico",
            get(|| async { asset("image/svg+xml", LOGO_SVG) }),
        )
        .route(
            "/static/messenger.js",
            get(|| async { asset("text/javascript", MESSENGER_JS) }),
        )
        .route("/api/status", get(status::get_status))
        .route("/api/status/sessions/{id}", delete(status::kick_session))
        .layer(axum::middleware::from_fn_with_state(state.clone(), security))
        .layer(axum::middleware::from_fn_with_state(state.clone(), status::track))
        .with_state(state.clone());

    tokio::spawn(uploads::reaper(state.clone()));
    tokio::spawn(quota::resync(state));

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .unwrap_or_else(|e| panic!("cannot bind {bind}: {e}"));
    println!("{APP_NAME} {VERSION} listening on http://{bind}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .unwrap();
}
