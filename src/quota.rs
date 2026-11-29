//! Per-user storage quotas.
//!
//! * Everything under a user's home counts against that user, including files other people
//!   upload into a folder they shared with edit rights (the owner pays).
//! * Unfinished chunked uploads are reserved up front, so parallel uploads can't overshoot.
//! * Limit: the user's own (`UserRec::quota`, set by an admin) or the default from
//!   `DEBUGSHARE_QUOTA` (10G if unset; `unlimited` allowed).
//! * Independently of quotas, uploads are refused if they'd leave less than
//!   [`MIN_FREE_DISK`] free on the disk.
//!
//! Usage is cached and kept up to date on upload/delete; the cache is dropped every few
//! minutes so it re-syncs with the disk.

use std::sync::OnceLock;

use super::*;

/// Stored in `UserRec::quota` for "no limit".
pub const UNLIMITED: u64 = u64::MAX;
const MIN_FREE_DISK: u64 = 2 * 1024 * 1024 * 1024;

pub type UsageCache = Mutex<HashMap<String, u64>>;

/// The default limit for users without their own (None = unlimited).
pub fn default_limit() -> Option<u64> {
    static D: OnceLock<Option<u64>> = OnceLock::new();
    *D.get_or_init(|| {
        let raw = std::env::var("DEBUGSHARE_QUOTA").unwrap_or_else(|_| "10G".into());
        match parse_size(&raw) {
            Ok(Some(UNLIMITED)) => None,
            Ok(Some(n)) => Some(n),
            _ => {
                eprintln!("DEBUGSHARE_QUOTA={raw:?} is not a size, using 10G");
                Some(10 << 30)
            }
        }
    })
}

/// "5G", "500M", "1.5T", "2048" (bytes), "unlimited" -> Some(UNLIMITED), "default"/"" -> None.
pub fn parse_size(s: &str) -> Result<Option<u64>, String> {
    let t = s.trim().to_ascii_lowercase().replace(' ', "");
    if t.is_empty() || t == "default" {
        return Ok(None);
    }
    if ["unlimited", "none", "∞", "inf"].contains(&t.as_str()) {
        return Ok(Some(UNLIMITED));
    }
    let t = t.trim_end_matches("ib").trim_end_matches('b');
    let (num, mult) = match t.char_indices().last() {
        Some((i, 'k')) => (&t[..i], 1u64 << 10),
        Some((i, 'm')) => (&t[..i], 1 << 20),
        Some((i, 'g')) => (&t[..i], 1 << 30),
        Some((i, 't')) => (&t[..i], 1 << 40),
        _ => (t, 1),
    };
    let n: f64 = num.parse().map_err(|_| format!("{s:?} is not a size – use e.g. 500M, 5G, 1T or unlimited"))?;
    if !(n.is_finite() && n >= 0.0) || n * mult as f64 >= UNLIMITED as f64 {
        return Err(format!("{s:?} is out of range"));
    }
    Ok(Some((n * mult as f64) as u64))
}

pub fn fmt_size(n: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", units[i]) }
}

/// Effective limit for `user` (None = unlimited).
pub async fn limit(st: &AppState, user: &str) -> Option<u64> {
    let own = st.users.read().await.iter().find(|u| u.username == user).and_then(|u| u.quota);
    match own {
        Some(UNLIMITED) => None,
        Some(n) => Some(n),
        None => default_limit(),
    }
}

fn dir_size(p: &FsPath) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            // DirEntry::metadata doesn't follow symlinks
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) if m.is_file() => m.len(),
            _ => 0,
        })
        .sum()
}

/// Size of a file or folder on disk (for deletes).
pub async fn size_of(p: PathBuf) -> u64 {
    tokio::task::spawn_blocking(move || match std::fs::symlink_metadata(&p) {
        Ok(m) if m.is_dir() => dir_size(&p),
        Ok(m) if m.is_file() => m.len(),
        _ => 0,
    })
    .await
    .unwrap_or(0)
}

/// Bytes stored in `user`'s home.
pub async fn used(st: &AppState, user: &str) -> u64 {
    if let Some(n) = st.usage.lock().unwrap().get(user) {
        return *n;
    }
    let n = size_of(st.home(user)).await;
    st.usage.lock().unwrap().insert(user.to_string(), n);
    n
}

/// Adjust the cached usage after an upload (+) or delete (-).
pub fn adjust(st: &AppState, user: &str, delta: i64) {
    if let Some(n) = st.usage.lock().unwrap().get_mut(user) {
        *n = n.saturating_add_signed(delta);
    }
}

pub fn forget(st: &AppState, user: &str) {
    st.usage.lock().unwrap().remove(user);
}

/// Drop the cache now and then so it re-syncs with what's really on disk.
pub async fn resync(st: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(300));
    loop {
        tick.tick().await;
        st.usage.lock().unwrap().clear();
    }
}

fn free_disk(p: &FsPath) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and a properly sized out-struct.
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

/// May `extra` more bytes be stored for `owner`? `uploader` is who is asking (for the message).
/// `reserved` = bytes of other unfinished uploads into this owner's space.
pub async fn check(st: &AppState, owner: &str, uploader: &str, extra: u64, reserved: u64) -> R<()> {
    if let Some(free) = free_disk(&st.home_dir) {
        if free.saturating_sub(extra) < MIN_FREE_DISK {
            return Err(AppError(
                StatusCode::INSUFFICIENT_STORAGE,
                format!("the server's disk is nearly full ({} free) – ask an admin", fmt_size(free)),
            ));
        }
    }
    let Some(max) = limit(st, owner).await else { return Ok(()) };
    let used = used(st, owner).await;
    if used.saturating_add(reserved).saturating_add(extra) <= max {
        return Ok(());
    }
    let left = max.saturating_sub(used + reserved);
    let msg = if owner == uploader {
        format!(
            "not enough storage: {} needed, {} left (you've used {} of your {})",
            fmt_size(extra),
            fmt_size(left),
            fmt_size(used),
            fmt_size(max)
        )
    } else {
        format!("not enough storage in {owner}'s space: {} needed, {} left", fmt_size(extra), fmt_size(left))
    };
    Err(AppError(StatusCode::PAYLOAD_TOO_LARGE, msg))
}

/// `{used, limit}` for a user (limit null = unlimited), for the UI.
pub async fn summary(st: &AppState, user: &str) -> serde_json::Value {
    serde_json::json!({ "used": used(st, user).await, "limit": limit(st, user).await })
}

/// Bytes `owner` may still add (None = unlimited), after `reserved` bytes of unfinished uploads.
pub async fn remaining(st: &AppState, owner: &str, reserved: u64) -> Option<u64> {
    let max = limit(st, owner).await?;
    Some(max.saturating_sub(used(st, owner).await.saturating_add(reserved)))
}
