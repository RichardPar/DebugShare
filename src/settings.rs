//! Site settings an admin changes in the Settings tab, kept in `<data>/settings.json`.
//!
//! So far: KLIPY GIF search (an outside GIF service). KLIPY's integration rules require the
//! browser to call their API and load their media directly (no proxying or caching here), so
//! when it's on, logged-in pages get the app key plus an anonymous per-user id, and the
//! content-security policy lets browsers reach KLIPY's domains. When it's off, none of that
//! happens and browsers never contact KLIPY.

use super::*;

/// Domains browsers may reach while KLIPY is on (from KLIPY's network requirements).
pub const KLIPY_API: &str = "https://api.klipy.com";
pub const KLIPY_MEDIA: &[&str] = &["https://static.klipy.com", "https://static1.klipy.com", "https://static2.klipy.com"];

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub klipy_enabled: bool,
    #[serde(default)]
    pub klipy_key: String,
    /// off | low | medium | high (KLIPY's content_filter)
    #[serde(default = "default_filter")]
    pub klipy_filter: String,
    /// username -> random id sent to KLIPY as customer_id (stable, but not the username)
    #[serde(default)]
    pub klipy_ids: HashMap<String, String>,
}

fn default_filter() -> String {
    "medium".into()
}

pub struct Store {
    path: PathBuf,
    pub s: RwLock<Settings>,
}

impl Store {
    pub fn load(data_dir: &FsPath) -> Store {
        let path = data_dir.join("settings.json");
        let s = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).expect("settings.json is corrupt"),
            Err(_) => Settings { klipy_filter: default_filter(), ..Default::default() },
        };
        Store { path, s: RwLock::new(s) }
    }
    async fn save(&self, s: &Settings) -> std::io::Result<()> {
        save_json(&self.path, s).await
    }
    /// Is KLIPY usable right now (switched on and a key set)?
    pub async fn klipy_on(&self) -> bool {
        let s = self.s.read().await;
        s.klipy_enabled && !s.klipy_key.is_empty()
    }
}

fn valid_key(k: &str) -> bool {
    (8..=200).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// What a logged-in page needs to use KLIPY, or null when it's off.
pub async fn klipy_for(st: &AppState, user: &str) -> serde_json::Value {
    {
        let s = st.settings.s.read().await;
        if !(s.klipy_enabled && !s.klipy_key.is_empty()) {
            return serde_json::Value::Null;
        }
        if let Some(id) = s.klipy_ids.get(user) {
            return serde_json::json!({ "key": s.klipy_key, "customer_id": id, "filter": s.klipy_filter });
        }
    }
    let mut s = st.settings.s.write().await;
    let id = s.klipy_ids.entry(user.to_string()).or_insert_with(|| random_hex(16)).clone();
    let v = serde_json::json!({ "key": s.klipy_key, "customer_id": id, "filter": s.klipy_filter });
    if let Err(e) = st.settings.save(&s).await {
        eprintln!("settings write failed: {e}");
    }
    v
}

pub async fn forget_user(st: &AppState, user: &str) {
    let mut s = st.settings.s.write().await;
    if s.klipy_ids.remove(user).is_some() {
        let _ = st.settings.save(&s).await;
    }
}

/// `GET /api/admin/settings`
pub async fn get(_a: AdminUser, State(st): St) -> Json<serde_json::Value> {
    let s = st.settings.s.read().await;
    Json(serde_json::json!({
        "klipy": { "enabled": s.klipy_enabled, "key": s.klipy_key, "filter": s.klipy_filter }
    }))
}

#[derive(Deserialize)]
pub struct Put {
    klipy_enabled: bool,
    #[serde(default)]
    klipy_key: String,
    #[serde(default)]
    klipy_filter: String,
}

/// `PUT /api/admin/settings` `{klipy_enabled, klipy_key, klipy_filter}`
pub async fn put(_a: AdminUser, State(st): St, Json(b): Json<Put>) -> R<StatusCode> {
    let key = b.klipy_key.trim().to_string();
    if !key.is_empty() && !valid_key(&key) {
        return Err(AppError::bad("that doesn't look like a KLIPY app key (letters, digits, - and _ only)"));
    }
    if b.klipy_enabled && key.is_empty() {
        return Err(AppError::bad("enter the KLIPY app key to switch it on"));
    }
    let filter = if b.klipy_filter.is_empty() { default_filter() } else { b.klipy_filter.clone() };
    if !matches!(filter.as_str(), "off" | "low" | "medium" | "high") {
        return Err(AppError::bad("content filter must be off, low, medium or high"));
    }
    let mut s = st.settings.s.write().await;
    s.klipy_enabled = b.klipy_enabled;
    s.klipy_key = key;
    s.klipy_filter = filter;
    st.settings.save(&s).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Is this a media URL KLIPY handed out (https on one of their media hosts)?
pub fn klipy_media_url(u: &str) -> bool {
    u.len() <= 500
        && KLIPY_MEDIA.iter().any(|h| u.strip_prefix(h).is_some_and(|rest| rest.starts_with('/')))
        && u.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'"' | b'\'' | b'<' | b'>' | b'\\' | b'`'))
}
