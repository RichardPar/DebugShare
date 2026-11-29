//! Admin status page: who is logged in, live connections, per-IP activity and login attempts.
//!
//! Everything here is in memory and starts empty after a restart. Failed logins are also
//! printed to the service log (journalctl) so there is a lasting record.

use std::{
    collections::{BTreeSet, VecDeque},
    net::SocketAddr,
    sync::atomic::{AtomicU64, Ordering},
};

use axum::{
    extract::{ConnectInfo, Request},
    middleware::Next,
};

use super::*;

/// Distinct client addresses remembered (least recently seen dropped first).
const MAX_IPS: usize = 1000;
/// Login / sign-up attempts remembered.
const MAX_EVENTS: usize = 500;
/// A session counts as "online" if it made a request this recently (the page polls every 5 s).
pub const ONLINE_SECS: u64 = 30;

/// The real client address of a request, added to every request by [`track`].
#[derive(Clone)]
pub struct ClientIp {
    pub ip: String,
    /// "tunnel" (via cloudflared), "proxy" (another local reverse proxy), "local" or "direct"
    pub via: &'static str,
}

/// Forwarding headers are only trusted from a proxy on this machine (cloudflared connects
/// from localhost); anyone else could simply make them up.
fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> ClientIp {
    let peer_ip = peer.ip().to_canonical();
    if peer_ip.is_loopback() {
        let hdr = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && v.len() <= 64)
        };
        if let Some(ip) = hdr("cf-connecting-ip") {
            return ClientIp { ip, via: "tunnel" };
        }
        if let Some(ip) = hdr("x-forwarded-for") {
            return ClientIp { ip, via: "proxy" };
        }
        return ClientIp { ip: peer_ip.to_string(), via: "local" };
    }
    ClientIp { ip: peer_ip.to_string(), via: "direct" }
}

pub fn user_agent(headers: &HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

#[derive(Serialize)]
struct IpStat {
    ip: String,
    via: &'static str,
    first: u64,
    last: u64,
    requests: u64,
    /// accounts seen from this address
    users: BTreeSet<String>,
    ua: String,
    logins_ok: u32,
    logins_failed: u32,
}

#[derive(Clone, Serialize)]
struct LoginEvent {
    time: u64,
    ip: String,
    via: &'static str,
    username: String,
    /// "login" | "sign-up"
    kind: &'static str,
    ok: bool,
    /// why it failed, or "" on success
    reason: String,
}

#[derive(Clone, Serialize)]
pub struct Conn {
    pub kind: &'static str,
    pub user: String,
    pub ip: String,
    pub via: &'static str,
    pub detail: String,
    pub since: u64,
}

pub struct Monitor {
    started: u64,
    ips: Mutex<HashMap<String, IpStat>>,
    events: Mutex<VecDeque<LoginEvent>>,
    conns: Mutex<HashMap<u64, Conn>>,
    next_conn: AtomicU64,
}

impl Monitor {
    pub fn new() -> Self {
        Monitor {
            started: now_secs(),
            ips: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
        }
    }

    fn hit(&self, c: &ClientIp, user: Option<String>, ua: String) {
        let now = now_secs();
        let mut ips = self.ips.lock().unwrap();
        if !ips.contains_key(&c.ip) && ips.len() >= MAX_IPS {
            if let Some(oldest) = ips.values().min_by_key(|s| s.last).map(|s| s.ip.clone()) {
                ips.remove(&oldest);
            }
        }
        let s = ips.entry(c.ip.clone()).or_insert_with(|| IpStat {
            ip: c.ip.clone(),
            via: c.via,
            first: now,
            last: now,
            requests: 0,
            users: BTreeSet::new(),
            ua: String::new(),
            logins_ok: 0,
            logins_failed: 0,
        });
        s.last = now;
        s.via = c.via;
        s.requests += 1;
        if !ua.is_empty() {
            s.ua = ua;
        }
        if let Some(u) = user {
            s.users.insert(u);
        }
    }

    /// Record a login or sign-up attempt.
    pub fn attempt(&self, c: &ClientIp, kind: &'static str, username: &str, result: Result<(), &str>) {
        let username: String = username.chars().filter(|c| !c.is_control()).take(40).collect();
        if let Some(s) = self.ips.lock().unwrap().get_mut(&c.ip) {
            match result {
                Ok(()) => {
                    s.logins_ok += 1;
                    s.users.insert(username.clone());
                }
                Err(_) => s.logins_failed += 1,
            }
        }
        if let Err(why) = result {
            println!("Failed {kind} for '{username}' from {} ({}): {why}", c.ip, c.via);
        }
        let mut ev = self.events.lock().unwrap();
        if ev.len() >= MAX_EVENTS {
            ev.pop_front();
        }
        ev.push_back(LoginEvent {
            time: now_secs(),
            ip: c.ip.clone(),
            via: c.via,
            username,
            kind,
            ok: result.is_ok(),
            reason: result.err().unwrap_or("").to_string(),
        });
    }

    /// Register a long-lived connection (WebSocket); it is listed until the guard is dropped.
    pub fn open_conn(st: &Arc<AppState>, conn: Conn) -> ConnGuard {
        let id = st.monitor.next_conn.fetch_add(1, Ordering::Relaxed);
        st.monitor.conns.lock().unwrap().insert(id, conn);
        ConnGuard { st: st.clone(), id }
    }
}

pub struct ConnGuard {
    st: Arc<AppState>,
    id: u64,
}

impl ConnGuard {
    pub fn set_detail(&self, detail: String) {
        if let Some(c) = self.st.monitor.conns.lock().unwrap().get_mut(&self.id) {
            c.detail = detail;
        }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.st.monitor.conns.lock().unwrap().remove(&self.id);
    }
}

/// Middleware: work out the client address, count the request, and make the address
/// available to handlers as `Extension<ClientIp>`.
pub async fn track(State(st): St, ConnectInfo(peer): ConnectInfo<SocketAddr>, mut req: Request, next: Next) -> Response {
    let c = client_ip(req.headers(), peer);
    let user = cookie_value(req.headers(), COOKIE)
        .and_then(|t| st.sessions.lock().unwrap().get(&t).map(|s| s.username.clone()));
    st.monitor.hit(&c, user, user_agent(req.headers()));
    req.extensions_mut().insert(c);
    next.run(req).await
}

// ---------- API ----------

#[derive(Serialize)]
struct SessionView {
    id: String,
    username: String,
    ip: String,
    via: &'static str,
    ua: String,
    created: u64,
    last_seen: u64,
    online: bool,
    /// the admin's own current session
    current: bool,
}

pub async fn get_status(AdminUser(_me): AdminUser, State(st): St, headers: HeaderMap) -> Json<serde_json::Value> {
    let now = now_secs();
    let my_token = cookie_value(&headers, COOKIE).unwrap_or_default();

    let mut sessions: Vec<SessionView> = {
        let sessions = st.sessions.lock().unwrap();
        let alive = Instant::now();
        sessions
            .iter()
            .filter(|(_, s)| s.expires > alive)
            .map(|(token, s)| SessionView {
                id: s.id.clone(),
                username: s.username.clone(),
                ip: s.ip.clone(),
                via: s.via,
                ua: s.ua.clone(),
                created: s.created,
                last_seen: s.last_seen,
                online: now.saturating_sub(s.last_seen) <= ONLINE_SECS,
                current: *token == my_token,
            })
            .collect()
    };
    sessions.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));

    let mut conns: Vec<Conn> = st.monitor.conns.lock().unwrap().values().cloned().collect();
    conns.sort_by(|a, b| a.since.cmp(&b.since));

    let mut ips: Vec<serde_json::Value> = {
        let ips = st.monitor.ips.lock().unwrap();
        let mut v: Vec<&IpStat> = ips.values().collect();
        v.sort_by(|a, b| b.last.cmp(&a.last));
        v.into_iter().map(|s| serde_json::to_value(s).unwrap()).collect()
    };
    ips.truncate(300);

    let logins: Vec<LoginEvent> = st.monitor.events.lock().unwrap().iter().rev().cloned().collect();
    let failed_24h = logins.iter().filter(|e| !e.ok && now.saturating_sub(e.time) < 86400).count();

    Json(serde_json::json!({
        "now": now,
        "started": st.monitor.started,
        "online_secs": ONLINE_SECS,
        "sessions": sessions,
        "connections": conns,
        "uploads": uploads::summary(&st),
        "ips": ips,
        "logins": logins,
        "failed_24h": failed_24h,
    }))
}

/// Log out one session (by its public id, not the cookie token).
pub async fn kick_session(AdminUser(_me): AdminUser, State(st): St, Path(id): Path<String>) -> R<StatusCode> {
    let mut sessions = st.sessions.lock().unwrap();
    let before = sessions.len();
    sessions.retain(|_, s| s.id != id);
    if sessions.len() == before {
        return Err(AppError(StatusCode::NOT_FOUND, "no such session".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}
