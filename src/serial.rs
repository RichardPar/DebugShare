//! Live serial port sharing.
//!
//! The owner's browser drives the port with the Web Serial API and holds one WebSocket
//! (`/ws/serial/publish`) for as long as the port is selected:
//!   owner -> server  binary: bytes read from the port
//!                    text:   {"share":{"<user>":<can control>,...}} {"status":{"open":bool,"baud":n}}
//!   server -> owner  binary: keystrokes typed by a viewer (write them to the port)
//!                    text:   {"cmd":"open"|"close"} / {"cmd":"baud","baud":n} from a viewer
//!
//! The port is private until the owner shares it with specific users, each either watch-only
//! or allowed to control (type, open/close, change baud). Viewers (`/ws/serial/view/{id}`) get
//! the scrollback, then live bytes and status updates.

use std::collections::VecDeque;

use axum::{
    body::Bytes,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
};
use tokio::sync::{broadcast, mpsc};

use super::*;

/// Keep-alive: proxies (Cloudflare drops WebSockets idle for ~100 s) must see traffic even
/// when the device is quiet. Browsers answer pings automatically.
const PING_EVERY: Duration = Duration::from_secs(30);

fn ping_timer() -> tokio::time::Interval {
    tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY)
}

/// Scrollback kept per port, replayed to a viewer when they join.
const BUF_CAP: usize = 64 * 1024;
const BAUDS: &[u32] = &[
    300, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 74880, 115200, 230400, 250000, 460800,
    500000, 921600, 1000000, 1500000, 2000000, 3000000,
];

#[derive(Clone)]
enum Ev {
    Data(Bytes),
    /// sharing list changed
    Perm,
    /// open / baud changed
    Status,
    Closed,
}

enum ToOwner {
    Input(Bytes),
    Cmd(String),
}

pub struct Stream {
    owner: String,
    label: String,
    baud: u32,
    open: bool,
    /// device unplugged, owner's page waiting to reopen it
    waiting: bool,
    /// user -> may control
    allowed: HashMap<String, bool>,
    viewers: usize,
    buf: VecDeque<u8>,
    tx: broadcast::Sender<Ev>,
    to_owner: mpsc::Sender<ToOwner>,
}

impl Stream {
    fn status_json(&self, user: &str) -> String {
        serde_json::json!({ "status": { "open": self.open, "baud": self.baud, "waiting": self.waiting, "control": may_control(self, user) } }).to_string()
    }
}

pub type Streams = Mutex<HashMap<String, Stream>>;

/// Reject cross-site WebSocket handshakes (browsers don't apply CORS to WebSockets).
pub fn origin_ok(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true; // non-browser client
    };
    let origin_host = origin.split_once("://").map(|(_, h)| h).unwrap_or("");
    ["x-forwarded-host", "host"].iter().any(|h| {
        headers
            .get(*h)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').next().unwrap_or("").trim() == origin_host)
    })
}

fn clean_label(s: Option<String>) -> String {
    let l: String = s
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
    let l = l.trim().to_string();
    if l.is_empty() {
        "Serial port".into()
    } else {
        l
    }
}

// ---------- list ----------

#[derive(Serialize)]
pub struct StreamView {
    id: String,
    owner: String,
    label: String,
    baud: u32,
    open: bool,
    waiting: bool,
    /// For your own port: who it's shared with (user -> may control).
    shared_with: HashMap<String, bool>,
    /// Whether *you* may control it.
    control: bool,
    viewers: usize,
    mine: bool,
}

pub async fn list(u: CurrentUser, State(st): St) -> Json<Vec<StreamView>> {
    let streams = st.streams.lock().unwrap();
    let mut out: Vec<_> = streams
        .iter()
        .filter(|(_, s)| may_view(s, &u.username))
        .map(|(id, s)| {
            let mine = s.owner == u.username;
            StreamView {
                id: id.clone(),
                owner: s.owner.clone(),
                label: s.label.clone(),
                baud: s.baud,
                open: s.open,
                waiting: s.waiting,
                shared_with: if mine {
                    s.allowed.clone()
                } else {
                    HashMap::new()
                },
                control: may_control(s, &u.username),
                viewers: s.viewers,
                mine,
            }
        })
        .collect();
    out.sort_by(|a, b| (&a.owner, &a.label).cmp(&(&b.owner, &b.label)));
    Json(out)
}

// ---------- publisher (port owner) ----------

#[derive(Deserialize)]
pub struct PubQuery {
    label: Option<String>,
}

#[derive(Deserialize)]
struct OwnerMsg {
    /// Replaces the whole sharing list.
    share: Option<HashMap<String, bool>>,
    status: Option<StatusMsg>,
}

#[derive(Deserialize)]
struct StatusMsg {
    open: bool,
    baud: u32,
    #[serde(default)]
    waiting: bool,
}

pub async fn publish(
    u: CurrentUser,
    State(st): St,
    headers: HeaderMap,
    Extension(c): Extension<status::ClientIp>,
    Query(q): Query<PubQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(1024 * 1024).max_frame_size(1024 * 1024).on_upgrade(move |sock| run_publisher(st, u.username, c, q, sock))
}

fn port_detail(s: &Stream) -> String {
    let state = if s.open {
        format!("open @ {}", s.baud)
    } else if s.waiting {
        "unplugged, waiting".into()
    } else {
        "closed".into()
    };
    let mut d = format!("{} · {state}", s.label);
    if !s.allowed.is_empty() {
        let mut who: Vec<_> = s.allowed.keys().cloned().collect();
        who.sort();
        d += &format!(" · shared with {}", who.join(", "));
    }
    d
}

async fn run_publisher(
    st: Arc<AppState>,
    owner: String,
    c: status::ClientIp,
    q: PubQuery,
    mut sock: WebSocket,
) {
    let id = random_hex(6);
    let label = clean_label(q.label);
    let conn = status::Monitor::open_conn(
        &st,
        status::Conn {
            kind: "serial port",
            user: owner.clone(),
            ip: c.ip,
            via: c.via,
            detail: format!("{label} · closed"),
            since: now_secs(),
        },
    );
    let (tx, _) = broadcast::channel(512);
    let (to_owner, mut from_viewers) = mpsc::channel(256);
    st.streams.lock().unwrap().insert(
        id.clone(),
        Stream {
            owner,
            label,
            baud: 0,
            open: false,
            waiting: false,
            allowed: HashMap::new(),
            viewers: 0,
            buf: VecDeque::with_capacity(BUF_CAP),
            tx,
            to_owner,
        },
    );

    let hello = serde_json::json!({ "id": id }).to_string();
    if sock.send(Message::Text(hello.into())).await.is_ok() {
        let mut ping = ping_timer();
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    if sock.send(Message::Ping(Bytes::new())).await.is_err() {
                        break;
                    }
                }
                msg = sock.recv() => match msg {
                    Some(Ok(Message::Binary(data))) => {
                        let mut streams = st.streams.lock().unwrap();
                        if let Some(s) = streams.get_mut(&id) {
                            s.buf.extend(data.iter());
                            let overflow = s.buf.len().saturating_sub(BUF_CAP);
                            s.buf.drain(..overflow);
                            let _ = s.tx.send(Ev::Data(data));
                        }
                    }
                    Some(Ok(Message::Text(t))) => {
                        let Ok(m) = serde_json::from_str::<OwnerMsg>(t.as_str()) else { continue };
                        // Only real, other users can be on the list.
                        let share = match m.share {
                            Some(mut map) => {
                                let users = st.users.read().await;
                                map.retain(|name, _| users.iter().any(|u| &u.username == name));
                                Some(map)
                            }
                            None => None,
                        };
                        let mut streams = st.streams.lock().unwrap();
                        let Some(s) = streams.get_mut(&id) else { continue };
                        if let Some(mut map) = share {
                            map.remove(&s.owner);
                            s.allowed = map;
                            let _ = s.tx.send(Ev::Perm);
                        }
                        if let Some(stat) = m.status {
                            s.open = stat.open;
                            s.baud = stat.baud;
                            s.waiting = stat.waiting;
                            let _ = s.tx.send(Ev::Status);
                        }
                        conn.set_detail(port_detail(s));
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                },
                Some(m) = from_viewers.recv() => {
                    let msg = match m {
                        ToOwner::Input(b) => Message::Binary(b),
                        ToOwner::Cmd(c) => Message::Text(c.into()),
                    };
                    if sock.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
    }

    if let Some(s) = st.streams.lock().unwrap().remove(&id) {
        let _ = s.tx.send(Ev::Closed);
    }
}

// ---------- viewer ----------

fn may_view(s: &Stream, user: &str) -> bool {
    s.owner == user || s.allowed.contains_key(user)
}

fn may_control(s: &Stream, user: &str) -> bool {
    s.owner == user || s.allowed.get(user) == Some(&true)
}

pub async fn view(
    u: CurrentUser,
    State(st): St,
    headers: HeaderMap,
    Extension(c): Extension<status::ClientIp>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if !origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let allowed = st
        .streams
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|s| may_view(s, &u.username));
    if !allowed {
        return AppError(StatusCode::NOT_FOUND, "no such shared port".into()).into_response();
    }
    ws.max_message_size(1024 * 1024).max_frame_size(1024 * 1024).on_upgrade(move |sock| run_viewer(st, u.username, c, id, sock))
}

async fn send_end(sock: &mut WebSocket, why: &str) {
    let msg = serde_json::json!({ "end": why }).to_string();
    let _ = sock.send(Message::Text(msg.into())).await;
    let _ = sock.send(Message::Close(None)).await;
}

#[derive(Deserialize)]
struct ViewerCmd {
    cmd: String,
    baud: Option<u32>,
}

async fn run_viewer(
    st: Arc<AppState>,
    me: String,
    c: status::ClientIp,
    id: String,
    mut sock: WebSocket,
) {
    // Snapshot + subscribe under one lock so no bytes fall in between.
    let joined = {
        let mut streams = st.streams.lock().unwrap();
        match streams.get_mut(&id) {
            Some(s) if may_view(s, &me) => {
                s.viewers += 1;
                let info = serde_json::json!({ "owner": s.owner, "label": s.label }).to_string();
                let backlog = Bytes::from(s.buf.iter().copied().collect::<Vec<u8>>());
                Some((info, s.status_json(&me), backlog, s.tx.subscribe()))
            }
            _ => None,
        }
    };
    let Some((info, status, backlog, mut rx)) = joined else {
        return send_end(&mut sock, "port is not shared with you").await;
    };
    let detail = {
        let streams = st.streams.lock().unwrap();
        streams.get(&id).map(|s| {
            format!(
                "{}'s {}{}",
                s.owner,
                s.label,
                if may_control(s, &me) {
                    " (can control)"
                } else {
                    ""
                }
            )
        })
    };
    let _conn = status::Monitor::open_conn(
        &st,
        status::Conn {
            kind: "watching port",
            user: me.clone(),
            ip: c.ip,
            via: c.via,
            detail: detail.unwrap_or_default(),
            since: now_secs(),
        },
    );

    let mut ok = sock.send(Message::Text(info.into())).await.is_ok()
        && sock.send(Message::Text(status.into())).await.is_ok()
        && (backlog.is_empty() || sock.send(Message::Binary(backlog)).await.is_ok());

    let mut ping = ping_timer();
    while ok {
        tokio::select! {
            _ = ping.tick() => ok = sock.send(Message::Ping(Bytes::new())).await.is_ok(),
            ev = rx.recv() => match ev {
                Ok(Ev::Data(b)) => ok = sock.send(Message::Binary(b)).await.is_ok(),
                Ok(Ev::Perm) | Ok(Ev::Status) => {
                    let status = {
                        let streams = st.streams.lock().unwrap();
                        streams.get(&id).filter(|s| may_view(s, &me)).map(|s| s.status_json(&me))
                    };
                    match status {
                        Some(j) => ok = sock.send(Message::Text(j.into())).await.is_ok(),
                        None => {
                            send_end(&mut sock, "owner stopped sharing with you").await;
                            ok = false;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Ok(Ev::Closed) | Err(broadcast::error::RecvError::Closed) => {
                    send_end(&mut sock, "owner detached the port").await;
                    ok = false;
                }
            },
            m = sock.recv() => match m {
                Some(Ok(Message::Binary(b))) => forward(&st, &id, &me, ToOwner::Input(b)),
                Some(Ok(Message::Text(t))) => {
                    if let Ok(c) = serde_json::from_str::<ViewerCmd>(t.as_str()) {
                        let cmd = match (c.cmd.as_str(), c.baud) {
                            ("open", _) => Some(serde_json::json!({ "cmd": "open" })),
                            ("close", _) => Some(serde_json::json!({ "cmd": "close" })),
                            ("baud", Some(b)) if BAUDS.contains(&b) => Some(serde_json::json!({ "cmd": "baud", "baud": b })),
                            _ => None,
                        };
                        if let Some(cmd) = cmd {
                            forward(&st, &id, &me, ToOwner::Cmd(cmd.to_string()));
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => ok = false,
                _ => {}
            },
        }
    }

    if let Some(s) = st.streams.lock().unwrap().get_mut(&id) {
        s.viewers = s.viewers.saturating_sub(1);
    }
}

/// Pass a viewer's keystrokes/command to the owner's browser, if they're allowed to control.
fn forward(st: &AppState, id: &str, me: &str, m: ToOwner) {
    let streams = st.streams.lock().unwrap();
    if let Some(s) = streams.get(id).filter(|s| may_control(s, me)) {
        let _ = s.to_owner.try_send(m);
    }
}
