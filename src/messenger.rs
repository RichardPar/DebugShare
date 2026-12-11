//! Messenger: friends, conversations (groups of up to 32, and direct chats), chat, and audio/video calls.
//!
//! * Friendships (`friends.json`): a request is pending until the other person accepts.
//! * Conversations: every pair of friends has a direct one (`d-<a>+<b>`, `+` can't be in a
//!   username). Groups (`groups.json`, `g-<hex>`) have a name and any number of members; a
//!   member can add their own friends.
//! * History: one append-only JSON-lines file per conversation, `chat/<conv>.jsonl`.
//!   Read markers: `chat/reads.json`.
//! * Calls go through this server (the users' machines can't reach each other directly,
//!   only this site via the tunnel). Each browser encodes its own camera/mic (WebCodecs:
//!   VP8/H.264 + Opus) and sends it over a per-call media WebSocket (`/ws/call/{id}`); the
//!   server forwards each frame to the other participants without decoding it. See
//!   [`media_socket`]. Call control (ring / join / leave) goes over the messenger socket.
//!   The server only relays
//!   call setup over each page's WebSocket (`/ws/messenger`). One call per conversation;
//!   members can join or leave while it runs.
//!
//!   client -> server
//!     {"t":"chat","conv","text"}  {"t":"typing","conv"}
//!     {"t":"call","conv","video"}  start, or join the call already running there
//!     {"t":"join","id"}  {"t":"decline","id"}  {"t":"leave","id"}
//!   server -> client
//!     {"t":"chat","msg"} {"t":"typing","conv","from"} {"t":"read","conv","by","id"}
//!     {"t":"presence","user","online","status"} {"t":"my_status","status"} {"t":"friends"} {"t":"convs"}
//!     {"t":"ring","id","conv","from","title","video"} {"t":"unring","id"}
//!     {"t":"joined","id","conv","video","me":<peer>,"peers":[{peer,user}]}
//!     {"t":"peer_joined","id","peer","user"} {"t":"peer_left","id","peer"}
//!     {"t":"ended","id","reason"}
//!     {"t":"call_state","conv","call":{id,video,users}|null} {"t":"error","error"}
//!   A <peer> is a connection id: one person can have several tabs open.

use std::{
    collections::{BTreeSet, HashSet},
    sync::atomic::{AtomicU64, Ordering},
};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use tokio::sync::mpsc;

use super::*;

const MAX_TEXT: usize = 4000;
const RING_SECS: u64 = 45;
const HISTORY_PAGE: usize = 100;
const MAX_GROUP: usize = 32;

#[derive(Clone, Serialize, Deserialize)]
pub struct Friendship {
    /// who asked
    from: String,
    to: String,
    accepted: bool,
    created: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    id: String,
    name: String,
    members: Vec<String>,
    created_by: String,
    created: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CallLog {
    video: bool,
    /// call length; None = nobody answered
    secs: Option<u64>,
    #[serde(default)]
    people: Vec<String>,
    reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Msg {
    id: u64,
    conv: String,
    from: String,
    #[serde(default)]
    text: String,
    time: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    call: Option<CallLog>,
    /// system line, e.g. "added bob"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event: Option<String>,
    /// a file (photo, video, …) sent in the chat
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<Attachment>,
    /// a nudge ("nudge") or an animated wink ("wink:hearts", …)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx: Option<String>,
    /// a GIF from the shared library
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gif: Option<GifRef>,
    /// a GIF from KLIPY (shown straight from KLIPY's media servers)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    klipy: Option<KlipyRef>,
    /// the sender deleted it: everything but who/when is gone
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
}

/// A KLIPY GIF in a chat: their media URL (checked to be one of their media hosts) and slug.
#[derive(Clone, Serialize, Deserialize)]
pub struct KlipyRef {
    slug: String,
    url: String,
    /// "image" (GIF/WebP) or "video" (MP4/WebM, shown looping and muted)
    kind: String,
    #[serde(default)]
    w: u32,
    #[serde(default)]
    h: u32,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GifRef {
    id: String,
    kind: String,
    #[serde(default)]
    w: u32,
    #[serde(default)]
    h: u32,
}

/// Effects people can send, and how often (ms) one person may send them per conversation.
const FX: &[&str] = &[
    "nudge", "wink:hearts", "wink:confetti", "wink:laugh", "wink:fire", "wink:clap", "wink:party",
];
const FX_GAP_MS: u64 = 5000;

/// A file sent in a chat. It lives in the sender's own space (counted in their quota,
/// visible in their files); members of the conversation can open it through
/// `/api/chat/{conv}/file/{msg id}`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Attachment {
    owner: String,
    /// relative to the owner's home
    path: String,
    name: String,
    size: u64,
    /// "image" | "video" | "audio" | "file"
    kind: String,
    mime: String,
}

struct Conn {
    user: String,
    ip: String,
    via: &'static str,
    tx: mpsc::UnboundedSender<Message>,
}

struct Call {
    conv: String,
    video: bool,
    started_by: String,
    /// when a second person joined
    connected: Option<u64>,
    /// connection id -> user
    peers: HashMap<u64, String>,
    ringing: HashSet<String>,
    everyone: BTreeSet<String>,
    _status: Option<status::ConnGuard>,
    /// peer -> (generation, media socket sender). A peer may replace its media socket
    /// at any time (the browser rotates it before Cloudflare's per-connection limit).
    media: HashMap<u64, (u64, mpsc::Sender<Message>)>,
    /// receiver -> senders it gets directly (browser to browser), so the server skips them
    direct: HashMap<u64, HashSet<u64>>,
    /// bytes relayed, for the Status page
    relayed: u64,
}

/// What someone chose to show others. Friends see it while they're connected, and
/// "offline" otherwise. `Offline` here means "appear offline".
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Online,
    Busy,
    Away,
    Offline,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Online => "online",
            Status::Busy => "busy",
            Status::Away => "away",
            Status::Offline => "offline",
        }
    }
}

pub struct Hub {
    friends_path: PathBuf,
    status_path: PathBuf,
    /// user -> chosen status (absent = online); kept across restarts
    statuses: Mutex<HashMap<String, Status>>,
    groups_path: PathBuf,
    chat_dir: PathBuf,
    reads_path: PathBuf,
    friends: RwLock<Vec<Friendship>>,
    groups: RwLock<Vec<Group>>,
    /// user -> conv -> id of the last message read
    reads: Mutex<HashMap<String, HashMap<String, u64>>>,
    unread: Mutex<HashMap<(String, String), u32>>,
    last: Mutex<HashMap<String, Msg>>,
    /// message id -> (conversation, attachment)
    files: Mutex<HashMap<u64, (String, Attachment)>>,
    /// (user, conversation) -> when they last sent a nudge/wink (ms)
    fx_last: Mutex<HashMap<(String, String), u64>>,
    conns: Mutex<HashMap<u64, Conn>>,
    calls: Mutex<HashMap<String, Call>>,
    next_msg: AtomicU64,
    next_conn: AtomicU64,
    append_lock: tokio::sync::Mutex<()>,
}

fn pair(a: &str, b: &str) -> String {
    if a < b {
        format!("{a}+{b}")
    } else {
        format!("{b}+{a}")
    }
}

fn dm_id(a: &str, b: &str) -> String {
    format!("d-{}", pair(a, b))
}

/// The two people of a direct conversation id (validated, so safe as a file name).
fn dm_users(conv: &str) -> Option<(String, String)> {
    let (a, b) = conv.strip_prefix("d-")?.split_once('+')?;
    (valid_username(a) && valid_username(b) && a < b).then(|| (a.to_string(), b.to_string()))
}

fn valid_group_id(conv: &str) -> bool {
    conv.strip_prefix("g-")
        .is_some_and(|h| !h.is_empty() && h.len() <= 32 && h.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_msgs(path: &FsPath) -> Vec<Msg> {
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn clean_name(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect::<String>()
        .trim()
        .to_string()
}

impl Hub {
    pub fn load(data_dir: &FsPath) -> Hub {
        let chat_dir = data_dir.join("chat");
        std::fs::create_dir_all(&chat_dir).expect("cannot create chat folder");
        let friends_path = data_dir.join("friends.json");
        let groups_path = data_dir.join("groups.json");
        let reads_path = chat_dir.join("reads.json");
        let status_path = data_dir.join("presence.json");
        let statuses: HashMap<String, Status> = std::fs::read(&status_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let friends: Vec<Friendship> = match std::fs::read(&friends_path) {
            Ok(b) => serde_json::from_slice(&b).expect("friends.json is corrupt"),
            Err(_) => Vec::new(),
        };
        let groups: Vec<Group> = match std::fs::read(&groups_path) {
            Ok(b) => serde_json::from_slice(&b).expect("groups.json is corrupt"),
            Err(_) => Vec::new(),
        };
        let reads: HashMap<String, HashMap<String, u64>> = std::fs::read(&reads_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        let mut last = HashMap::new();
        let mut files = HashMap::new();
        let mut unread: HashMap<(String, String), u32> = HashMap::new();
        let mut max_id = 0;
        for entry in std::fs::read_dir(&chat_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some(conv) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else {
                continue;
            };
            let members: Vec<String> = match dm_users(&conv) {
                Some((a, b)) => vec![a, b],
                None => groups
                    .iter()
                    .find(|g| g.id == conv)
                    .map(|g| g.members.clone())
                    .unwrap_or_default(),
            };
            let msgs = read_msgs(&path);
            for m in &msgs {
                max_id = max_id.max(m.id);
                if let Some(f) = &m.file {
                    files.insert(m.id, (conv.clone(), f.clone()));
                }
                for u in members.iter().filter(|u| **u != m.from) {
                    let seen = reads
                        .get(u)
                        .and_then(|r| r.get(&conv))
                        .copied()
                        .unwrap_or(0);
                    if m.id > seen && m.event.is_none() {
                        *unread.entry((u.clone(), conv.clone())).or_default() += 1;
                    }
                }
            }
            if let Some(m) = msgs.last() {
                last.insert(conv, m.clone());
            }
        }

        Hub {
            friends_path,
            status_path,
            statuses: Mutex::new(statuses),
            groups_path,
            chat_dir,
            reads_path,
            friends: RwLock::new(friends),
            groups: RwLock::new(groups),
            reads: Mutex::new(reads),
            unread: Mutex::new(unread),
            last: Mutex::new(last),
            files: Mutex::new(files),
            fx_last: Mutex::new(HashMap::new()),
            conns: Mutex::new(HashMap::new()),
            calls: Mutex::new(HashMap::new()),
            next_msg: AtomicU64::new(max_id + 1),
            next_conn: AtomicU64::new(1),
            append_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn new_msg_id(&self) -> u64 {
        let now = now_ms();
        let mut cur = self.next_msg.load(Ordering::Relaxed);
        loop {
            let id = cur.max(now);
            match self
                .next_msg
                .compare_exchange(cur, id + 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return id,
                Err(c) => cur = c,
            }
        }
    }

    async fn are_friends(&self, a: &str, b: &str) -> bool {
        self.friends
            .read()
            .await
            .iter()
            .any(|f| f.accepted && ((f.from == a && f.to == b) || (f.from == b && f.to == a)))
    }

    async fn friends_of(&self, user: &str) -> Vec<String> {
        self.friends
            .read()
            .await
            .iter()
            .filter(|f| f.accepted)
            .filter_map(|f| {
                if f.from == user {
                    Some(f.to.clone())
                } else if f.to == user {
                    Some(f.from.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Members of a conversation, if `me` may use it.
    async fn members(&self, me: &str, conv: &str) -> Option<Vec<String>> {
        if let Some((a, b)) = dm_users(conv) {
            let other = if a == me {
                &b
            } else if b == me {
                &a
            } else {
                return None;
            };
            return self.are_friends(me, other).await.then(|| vec![a, b]);
        }
        if !valid_group_id(conv) {
            return None;
        }
        self.groups
            .read()
            .await
            .iter()
            .find(|g| g.id == conv && g.members.iter().any(|m| m == me))
            .map(|g| g.members.clone())
    }

    /// Conversation title as `me` sees it.
    async fn title(&self, me: &str, conv: &str) -> String {
        if let Some((a, b)) = dm_users(conv) {
            return if a == me { b } else { a };
        }
        self.groups
            .read()
            .await
            .iter()
            .find(|g| g.id == conv)
            .map(|g| g.name.clone())
            .unwrap_or_default()
    }

    /// Has a page open (whatever status they show).
    fn connected(&self, user: &str) -> bool {
        self.conns.lock().unwrap().values().any(|c| c.user == user)
    }

    fn chosen_status(&self, user: &str) -> Status {
        self.statuses.lock().unwrap().get(user).copied().unwrap_or_default()
    }

    /// What others see: the chosen status while connected, otherwise offline.
    fn presence(&self, user: &str) -> Status {
        if self.connected(user) { self.chosen_status(user) } else { Status::Offline }
    }

    /// Shown as online (or busy/away) to others, so they can be messaged live and rung.
    fn online(&self, user: &str) -> bool {
        self.presence(user) != Status::Offline
    }

    fn presence_json(&self, user: &str) -> serde_json::Value {
        let p = self.presence(user);
        serde_json::json!({ "t": "presence", "user": user, "online": p != Status::Offline, "status": p.as_str() })
    }

    async fn set_status(&self, user: &str, status: Status) {
        let before = self.presence(user);
        let snapshot = {
            let mut m = self.statuses.lock().unwrap();
            if status == Status::Online { m.remove(user); } else { m.insert(user.to_string(), status); }
            m.clone()
        };
        if let Err(e) = save_json(&self.status_path, &snapshot).await {
            eprintln!("cannot save presence.json: {e}");
        }
        // every open page of mine shows the new choice
        self.send_user(user, &serde_json::json!({ "t": "my_status", "status": status.as_str() }));
        if self.presence(user) != before {
            let friends = self.friends_of(user).await;
            self.send_users(&friends, &self.presence_json(user));
        }
    }

    fn send_user(&self, user: &str, v: &serde_json::Value) {
        let text = v.to_string();
        for c in self
            .conns
            .lock()
            .unwrap()
            .values()
            .filter(|c| c.user == user)
        {
            let _ = c.tx.send(Message::Text(text.clone().into()));
        }
    }

    fn send_users(&self, users: &[String], v: &serde_json::Value) {
        for u in users {
            self.send_user(u, v);
        }
    }

    fn send_conn(&self, id: u64, v: &serde_json::Value) {
        if let Some(c) = self.conns.lock().unwrap().get(&id) {
            let _ = c.tx.send(Message::Text(v.to_string().into()));
        }
    }

    async fn save_friends(&self, friends: &[Friendship]) -> std::io::Result<()> {
        save_json(&self.friends_path, friends).await
    }

    async fn save_groups(&self, groups: &[Group]) -> std::io::Result<()> {
        save_json(&self.groups_path, groups).await
    }

    async fn save_reads(&self) -> std::io::Result<()> {
        let snapshot = self.reads.lock().unwrap().clone();
        save_json(&self.reads_path, &snapshot).await
    }

    fn chat_file(&self, conv: &str) -> PathBuf {
        self.chat_dir.join(format!("{conv}.jsonl"))
    }

    /// Store a message and deliver it to every member's open pages.
    async fn post(&self, m: Msg, members: &[String]) -> std::io::Result<()> {
        let line = serde_json::to_string(&m).unwrap() + "\n";
        {
            let _g = self.append_lock.lock().await;
            let mut f = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.chat_file(&m.conv))
                .await?;
            f.write_all(line.as_bytes()).await?;
        }
        if m.event.is_none() {
            let mut unread = self.unread.lock().unwrap();
            for u in members.iter().filter(|u| **u != m.from) {
                *unread.entry((u.clone(), m.conv.clone())).or_default() += 1;
            }
        }
        self.last.lock().unwrap().insert(m.conv.clone(), m.clone());
        if let Some(f) = &m.file {
            self.files.lock().unwrap().insert(m.id, (m.conv.clone(), f.clone()));
        }
        self.send_users(members, &serde_json::json!({ "t": "chat", "msg": m }));
        Ok(())
    }

    async fn post_event(&self, conv: &str, from: &str, event: String, members: &[String]) {
        let m = Msg {
            id: self.new_msg_id(),
            conv: conv.into(),
            from: from.into(),
            text: String::new(),
            time: now_secs(),
            call: None,
            event: Some(event),
            file: None,
            fx: None,
            gif: None,
            klipy: None,
            deleted: false,
        };
        if let Err(e) = self.post(m, members).await {
            eprintln!("chat write failed: {e}");
        }
    }

    /// The sender deletes one of their messages: the stored line becomes a tombstone (only
    /// id, conversation, sender and time are kept), the chat file is rewritten atomically, and
    /// every member's open pages are told. An attachment stops being reachable through the
    /// chat; the file itself stays in the sender's own space.
    async fn delete_msg(&self, conv: &str, id: u64, by: &str, members: &[String]) -> R<()> {
        let path = self.chat_file(conv);
        let tomb = {
            let _g = self.append_lock.lock().await;
            let p = path.clone();
            let mut msgs = tokio::task::spawn_blocking(move || read_msgs(&p)).await.unwrap_or_default();
            let m = msgs
                .iter_mut()
                .find(|m| m.id == id)
                .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such message".into()))?;
            if m.from != by || m.event.is_some() || m.call.is_some() {
                return Err(AppError(StatusCode::FORBIDDEN, "you can only delete your own messages".into()));
            }
            if m.deleted {
                return Ok(());
            }
            m.text.clear();
            m.file = None;
            m.gif = None;
            m.klipy = None;
            m.fx = None;
            m.deleted = true;
            let tomb = m.clone();
            let mut out = String::new();
            for m in &msgs {
                out.push_str(&serde_json::to_string(m).unwrap());
                out.push('\n');
            }
            let tmp = path.with_extension("jsonl.tmp");
            tokio::fs::write(&tmp, out).await?;
            tokio::fs::rename(&tmp, &path).await?;
            tomb
        };
        self.files.lock().unwrap().remove(&id);
        {
            let mut last = self.last.lock().unwrap();
            if last.get(conv).is_some_and(|l| l.id == id) {
                last.insert(conv.to_string(), tomb.clone());
            }
        }
        self.send_users(members, &serde_json::json!({ "t": "chat_update", "msg": tomb }));
        Ok(())
    }

    fn call_view(id: &str, k: &Call) -> serde_json::Value {
        let users: BTreeSet<&String> = k.peers.values().collect();
        serde_json::json!({ "id": id, "video": k.video, "users": users, "started_by": k.started_by })
    }

    fn call_in(&self, conv: &str) -> Option<(String, serde_json::Value)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .find(|(_, k)| k.conv == conv)
            .map(|(id, k)| (id.clone(), Self::call_view(id, k)))
    }

    async fn broadcast_call_state(&self, conv: &str) {
        let call = self.call_in(conv).map(|(_, v)| v);
        let members = self.members_any(conv).await;
        self.send_users(
            &members,
            &serde_json::json!({ "t": "call_state", "conv": conv, "call": call }),
        );
    }

    /// Members regardless of who asks (for broadcasts).
    async fn members_any(&self, conv: &str) -> Vec<String> {
        match dm_users(conv) {
            Some((a, b)) => vec![a, b],
            None => self
                .groups
                .read()
                .await
                .iter()
                .find(|g| g.id == conv)
                .map(|g| g.members.clone())
                .unwrap_or_default(),
        }
    }

    fn user_in_call(&self, user: &str) -> bool {
        self.calls
            .lock()
            .unwrap()
            .values()
            .any(|k| k.peers.values().any(|u| u == user))
    }
}

/// Remove everything belonging to a deleted user.
pub async fn forget_user(st: &AppState, user: &str) -> std::io::Result<()> {
    let hub = &st.messenger;
    let others = {
        let mut friends = hub.friends.write().await;
        let others: Vec<String> = friends
            .iter()
            .filter_map(|f| {
                if f.from == user {
                    Some(f.to.clone())
                } else if f.to == user {
                    Some(f.from.clone())
                } else {
                    None
                }
            })
            .collect();
        friends.retain(|f| f.from != user && f.to != user);
        hub.save_friends(&friends).await?;
        others
    };
    for o in &others {
        let conv = dm_id(user, o);
        let _ = tokio::fs::remove_file(hub.chat_file(&conv)).await;
        hub.last.lock().unwrap().remove(&conv);
        hub.send_user(o, &serde_json::json!({ "t": "friends" }));
    }
    let mut touched = Vec::new();
    {
        let mut groups = hub.groups.write().await;
        for g in groups.iter_mut() {
            if g.members.iter().any(|m| m == user) {
                g.members.retain(|m| m != user);
                touched.push(g.clone());
            }
        }
        groups.retain(|g| !g.members.is_empty());
        hub.save_groups(&groups).await?;
    }
    for g in touched {
        if g.members.is_empty() {
            let _ = tokio::fs::remove_file(hub.chat_file(&g.id)).await;
        } else {
            hub.post_event(
                &g.id,
                user,
                "was removed (account deleted)".into(),
                &g.members,
            )
            .await;
            hub.send_users(&g.members, &serde_json::json!({ "t": "convs" }));
        }
    }
    {
        let mut reads = hub.reads.lock().unwrap();
        reads.remove(user);
    }
    hub.unread.lock().unwrap().retain(|(u, _), _| u != user);
    hub.save_reads().await
}

// ---------- REST: friends ----------

pub async fn list_friends(u: CurrentUser, State(st): St) -> Json<serde_json::Value> {
    let hub = &st.messenger;
    let me = &u.username;
    let (mut friends, mut incoming, mut outgoing) = (Vec::new(), Vec::new(), Vec::new());
    for f in hub.friends.read().await.iter() {
        let other = if &f.from == me {
            &f.to
        } else if &f.to == me {
            &f.from
        } else {
            continue;
        };
        let item = serde_json::json!({ "user": other, "time": f.created, "online": f.accepted && hub.online(other),
                                     "status": if f.accepted { hub.presence(other).as_str() } else { "offline" } });
        if f.accepted {
            friends.push(item)
        } else if &f.to == me {
            incoming.push(item)
        } else {
            outgoing.push(item)
        }
    }
    friends.sort_by(|a, b| a["user"].as_str().cmp(&b["user"].as_str()));
    Json(serde_json::json!({ "friends": friends, "incoming": incoming, "outgoing": outgoing }))
}

#[derive(Deserialize)]
pub struct WhoBody {
    user: String,
}

pub async fn request(
    u: CurrentUser,
    State(st): St,
    Json(b): Json<WhoBody>,
) -> R<Json<serde_json::Value>> {
    let hub = &st.messenger;
    let me = u.username;
    let wanted = b.user.trim().to_string();
    let them = st
        .users
        .read()
        .await
        .iter()
        .find(|x| x.username.eq_ignore_ascii_case(&wanted))
        .map(|x| x.username.clone())
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no user with that name".into()))?;
    if them == me {
        return Err(AppError::bad("you can't add yourself"));
    }
    let mut friends = hub.friends.write().await;
    let status = match friends
        .iter_mut()
        .find(|f| (f.from == me && f.to == them) || (f.from == them && f.to == me))
    {
        Some(f) if f.accepted => {
            return Err(AppError(
                StatusCode::CONFLICT,
                format!("you are already friends with {them}"),
            ));
        }
        Some(f) if f.from == me => {
            return Err(AppError(
                StatusCode::CONFLICT,
                format!("you already asked {them}"),
            ));
        }
        Some(f) => {
            f.accepted = true; // they had already asked us
            "accepted"
        }
        None => {
            friends.push(Friendship {
                from: me.clone(),
                to: them.clone(),
                accepted: false,
                created: now_secs(),
            });
            "requested"
        }
    };
    hub.save_friends(&friends).await?;
    drop(friends);
    hub.send_users(&[me, them.clone()], &serde_json::json!({ "t": "friends" }));
    Ok(Json(serde_json::json!({ "status": status, "user": them })))
}

pub async fn accept(u: CurrentUser, State(st): St, Json(b): Json<WhoBody>) -> R<StatusCode> {
    let hub = &st.messenger;
    let mut friends = hub.friends.write().await;
    let f = friends
        .iter_mut()
        .find(|f| !f.accepted && f.from == b.user && f.to == u.username)
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such friend request".into()))?;
    f.accepted = true;
    hub.save_friends(&friends).await?;
    drop(friends);
    hub.send_users(
        &[u.username, b.user],
        &serde_json::json!({ "t": "friends" }),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Decline an incoming request, cancel an outgoing one, or unfriend.
pub async fn remove(u: CurrentUser, State(st): St, Path(user): Path<String>) -> R<StatusCode> {
    let hub = &st.messenger;
    let me = &u.username;
    let mut friends = hub.friends.write().await;
    let before = friends.len();
    friends.retain(|f| !((&f.from == me && f.to == user) || (f.from == user && &f.to == me)));
    if friends.len() == before {
        return Err(AppError(
            StatusCode::NOT_FOUND,
            "not a friend or request".into(),
        ));
    }
    hub.save_friends(&friends).await?;
    drop(friends);
    hub.send_users(&[me.clone(), user], &serde_json::json!({ "t": "friends" }));
    Ok(StatusCode::NO_CONTENT)
}

// ---------- REST: conversations ----------

pub async fn list_convs(u: CurrentUser, State(st): St) -> Json<Vec<serde_json::Value>> {
    let hub = &st.messenger;
    let me = &u.username;
    let mut convs: Vec<(String, String, bool, Vec<String>, Option<String>)> = Vec::new();
    for f in hub.friends_of(me).await {
        convs.push((dm_id(me, &f), f.clone(), true, vec![me.clone(), f], None));
    }
    for g in hub
        .groups
        .read()
        .await
        .iter()
        .filter(|g| g.members.iter().any(|m| m == me))
    {
        convs.push((
            g.id.clone(),
            g.name.clone(),
            false,
            g.members.clone(),
            Some(g.created_by.clone()),
        ));
    }
    let mut out: Vec<serde_json::Value> = convs
        .into_iter()
        .map(|(id, title, dm, members, created_by)| {
            let last = hub.last.lock().unwrap().get(&id).cloned();
            let unread = hub.unread.lock().unwrap().get(&(me.clone(), id.clone())).copied().unwrap_or(0);
            let call = hub.call_in(&id).map(|(_, v)| v);
            let members: Vec<_> = members.iter().map(|m| serde_json::json!({ "user": m, "online": hub.online(m), "status": hub.presence(m).as_str() })).collect();
            serde_json::json!({ "id": id, "title": title, "dm": dm, "members": members, "created_by": created_by,
                                "last": last, "unread": unread, "call": call })
        })
        .collect();
    out.sort_by(|a, b| {
        let (ka, kb) = (
            a["last"]["id"].as_u64().unwrap_or(0),
            b["last"]["id"].as_u64().unwrap_or(0),
        );
        kb.cmp(&ka)
            .then_with(|| a["title"].as_str().cmp(&b["title"].as_str()))
    });
    Json(out)
}

#[derive(Deserialize)]
pub struct NewGroup {
    #[serde(default)]
    name: String,
    members: Vec<String>,
}

pub async fn create_group(
    u: CurrentUser,
    State(st): St,
    Json(b): Json<NewGroup>,
) -> R<Json<serde_json::Value>> {
    let hub = &st.messenger;
    let me = u.username;
    let friends = hub.friends_of(&me).await;
    let mut members = vec![me.clone()];
    for m in b.members {
        if !friends.contains(&m) {
            return Err(AppError::bad(format!("{m} is not your friend")));
        }
        if !members.contains(&m) {
            members.push(m);
        }
    }
    if members.len() < 2 {
        return Err(AppError::bad("pick at least one friend"));
    }
    if members.len() > MAX_GROUP {
        return Err(AppError::bad(format!(
            "a group can have at most {MAX_GROUP} people"
        )));
    }
    let mut name = clean_name(&b.name);
    if name.is_empty() {
        name = members.join(", ").chars().take(60).collect();
    }
    let g = Group {
        id: format!("g-{}", random_hex(8)),
        name: name.clone(),
        members: members.clone(),
        created_by: me.clone(),
        created: now_secs(),
    };
    {
        let mut groups = hub.groups.write().await;
        groups.push(g.clone());
        hub.save_groups(&groups).await?;
    }
    hub.post_event(&g.id, &me, format!("created the group “{name}”"), &members)
        .await;
    hub.send_users(&members, &serde_json::json!({ "t": "convs" }));
    Ok(Json(serde_json::json!({ "id": g.id })))
}

#[derive(Deserialize)]
pub struct EditGroup {
    name: Option<String>,
    #[serde(default)]
    add: Vec<String>,
    remove: Option<String>,
}

/// Rename, add your friends, or (creator only) remove someone.
pub async fn edit_group(
    u: CurrentUser,
    State(st): St,
    Path(id): Path<String>,
    Json(b): Json<EditGroup>,
) -> R<StatusCode> {
    let hub = &st.messenger;
    let me = u.username;
    let friends = hub.friends_of(&me).await;
    let mut events = Vec::new();
    let (before, after) = {
        let mut groups = hub.groups.write().await;
        let g = groups
            .iter_mut()
            .find(|g| g.id == id && g.members.contains(&me))
            .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such group".into()))?;
        let before = g.members.clone();
        if let Some(n) = b.name {
            let n = clean_name(&n);
            if !n.is_empty() && n != g.name {
                g.name = n.clone();
                events.push(format!("renamed the group to “{n}”"));
            }
        }
        for a in b.add {
            if g.members.contains(&a) {
                continue;
            }
            if !friends.contains(&a) {
                return Err(AppError::bad(format!(
                    "you can only add your own friends ({a} isn't)"
                )));
            }
            if g.members.len() >= MAX_GROUP {
                return Err(AppError::bad(format!(
                    "a group can have at most {MAX_GROUP} people"
                )));
            }
            g.members.push(a.clone());
            events.push(format!("added {a}"));
        }
        if let Some(r) = b.remove {
            if g.created_by != me {
                return Err(AppError(
                    StatusCode::FORBIDDEN,
                    "only the person who created the group can remove people".into(),
                ));
            }
            if r != me && g.members.contains(&r) {
                g.members.retain(|m| *m != r);
                events.push(format!("removed {r}"));
            }
        }
        let after = g.members.clone();
        hub.save_groups(&groups).await?;
        (before, after)
    };
    let everyone: Vec<String> = before
        .iter()
        .chain(after.iter())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for e in events {
        hub.post_event(&id, &me, e, &everyone).await;
    }
    hub.send_users(&everyone, &serde_json::json!({ "t": "convs" }));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn leave_group(u: CurrentUser, State(st): St, Path(id): Path<String>) -> R<StatusCode> {
    let hub = &st.messenger;
    let me = u.username;
    let remaining = {
        let mut groups = hub.groups.write().await;
        let g = groups
            .iter_mut()
            .find(|g| g.id == id && g.members.contains(&me))
            .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such group".into()))?;
        g.members.retain(|m| *m != me);
        let remaining = g.members.clone();
        groups.retain(|g| !g.members.is_empty());
        hub.save_groups(&groups).await?;
        remaining
    };
    if remaining.is_empty() {
        let _ = tokio::fs::remove_file(hub.chat_file(&id)).await;
        hub.last.lock().unwrap().remove(&id);
    } else {
        hub.post_event(&id, &me, "left the group".into(), &remaining)
            .await;
        hub.send_users(&remaining, &serde_json::json!({ "t": "convs" }));
    }
    hub.unread.lock().unwrap().remove(&(me.clone(), id));
    hub.send_user(&me, &serde_json::json!({ "t": "convs" }));
    Ok(StatusCode::NO_CONTENT)
}

// ---------- REST: chat history ----------

#[derive(Deserialize)]
pub struct HistoryQuery {
    before: Option<u64>,
}

pub async fn history(
    u: CurrentUser,
    State(st): St,
    Path(conv): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> R<Json<serde_json::Value>> {
    let hub = &st.messenger;
    let members = hub
        .members(&u.username, &conv)
        .await
        .ok_or_else(|| AppError(StatusCode::FORBIDDEN, "not your conversation".into()))?;
    let path = hub.chat_file(&conv);
    let msgs = tokio::task::spawn_blocking(move || read_msgs(&path))
        .await
        .unwrap_or_default();
    let before = q.before.unwrap_or(u64::MAX);
    let older: Vec<&Msg> = msgs.iter().filter(|m| m.id < before).collect();
    let start = older.len().saturating_sub(HISTORY_PAGE);
    // how far each other member has read
    let reads = hub.reads.lock().unwrap();
    let read_by: HashMap<&String, u64> = members
        .iter()
        .filter(|m| **m != u.username)
        .map(|m| {
            (
                m,
                reads
                    .get(m)
                    .and_then(|r| r.get(&conv))
                    .copied()
                    .unwrap_or(0),
            )
        })
        .collect();
    Ok(Json(
        serde_json::json!({ "messages": &older[start..], "more": start > 0, "read_by": read_by }),
    ))
}

pub async fn mark_read(u: CurrentUser, State(st): St, Path(conv): Path<String>) -> R<StatusCode> {
    let hub = &st.messenger;
    let members = hub
        .members(&u.username, &conv)
        .await
        .ok_or_else(|| AppError(StatusCode::FORBIDDEN, "not your conversation".into()))?;
    let last_id = hub
        .last
        .lock()
        .unwrap()
        .get(&conv)
        .map(|m| m.id)
        .unwrap_or(0);
    let changed = {
        let mut reads = hub.reads.lock().unwrap();
        let r = reads.entry(u.username.clone()).or_default();
        let changed = r.get(&conv).copied().unwrap_or(0) < last_id;
        r.insert(conv.clone(), last_id);
        changed
    };
    hub.unread
        .lock()
        .unwrap()
        .remove(&(u.username.clone(), conv.clone()));
    if changed {
        hub.save_reads().await?;
        let others: Vec<String> = members.into_iter().filter(|m| *m != u.username).collect();
        hub.send_users(
            &others,
            &serde_json::json!({ "t": "read", "conv": conv, "by": u.username, "id": last_id }),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/chat/{conv}/msg/{id}`: delete one of your own messages for everyone.
pub async fn delete_message(
    u: CurrentUser,
    State(st): St,
    Path((conv, id)): Path<(String, u64)>,
) -> R<StatusCode> {
    let hub = &st.messenger;
    let members = hub
        .members(&u.username, &conv)
        .await
        .ok_or_else(|| AppError(StatusCode::FORBIDDEN, "not your conversation".into()))?;
    hub.delete_msg(&conv, id, &u.username, &members).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- WebSocket ----------

pub async fn socket(
    u: CurrentUser,
    State(st): St,
    headers: HeaderMap,
    Extension(c): Extension<status::ClientIp>,
    ws: WebSocketUpgrade,
) -> Response {
    if !serial::origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Only small things travel here (chat text, call set-up); media goes browser to browser.
    ws.max_message_size(256 * 1024)
        .max_frame_size(256 * 1024)
        .on_upgrade(move |sock| run_socket(st, u.username, c, sock))
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum In {
    Chat { conv: String, text: String },
    /// a nudge or wink
    Fx { conv: String, fx: String },
    /// a GIF from the shared library
    Gif { conv: String, id: String },
    /// a GIF from KLIPY
    Klipy {
        conv: String,
        slug: String,
        url: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        w: u32,
        #[serde(default)]
        h: u32,
    },
    /// a file already uploaded to the sender's space (path relative to their home)
    File {
        conv: String,
        path: String,
        #[serde(default)]
        text: String,
    },
    Typing { conv: String },
    Call { conv: String, video: bool },
    Join { id: String },
    Decline { id: String },
    Leave { id: String },
    /// choose what others see: online, busy, away or offline ("appear offline")
    Status { status: Status },
}

async fn run_socket(st: Arc<AppState>, me: String, c: status::ClientIp, mut sock: WebSocket) {
    let hub = &st.messenger;
    let conn_id = hub.next_conn.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    let first = {
        let mut conns = hub.conns.lock().unwrap();
        let first = !conns.values().any(|x| x.user == me);
        conns.insert(
            conn_id,
            Conn {
                user: me.clone(),
                ip: c.ip,
                via: c.via,
                tx,
            },
        );
        first
    };
    hub.send_conn(conn_id, &serde_json::json!({ "t": "my_status", "status": hub.chosen_status(&me).as_str() }));
    if first && hub.online(&me) {
        let friends = hub.friends_of(&me).await;
        hub.send_users(&friends, &hub.presence_json(&me));
    }
    // A call may already be ringing for us.
    let ringing: Vec<(String, String, String, bool)> = hub
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, k)| k.ringing.contains(&me))
        .map(|(id, k)| (id.clone(), k.conv.clone(), k.started_by.clone(), k.video))
        .collect();
    for (id, conv, from, video) in ringing {
        let title = hub.title(&me, &conv).await;
        hub.send_conn(conn_id, &serde_json::json!({ "t": "ring", "id": id, "conv": conv, "from": from, "title": title, "video": video }));
    }

    let mut ping = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if sock.send(Message::Ping(Default::default())).await.is_err() { break; }
            }
            out = rx.recv() => match out {
                Some(m) => if sock.send(m).await.is_err() { break; },
                None => break,
            },
            msg = sock.recv() => match msg {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<In>(t.as_str()) {
                    Ok(m) => handle(&st, &me, conn_id, m).await,
                    Err(_) => err(hub, conn_id, "bad message"),
                },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
        }
    }

    let in_calls: Vec<String> = hub
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, k)| k.peers.contains_key(&conn_id))
        .map(|(id, _)| id.clone())
        .collect();
    for id in in_calls {
        leave_call(&st, &id, conn_id).await;
    }
    let last = {
        let mut conns = hub.conns.lock().unwrap();
        conns.remove(&conn_id);
        !conns.values().any(|x| x.user == me)
    };
    if last && hub.chosen_status(&me) != Status::Offline {
        let friends = hub.friends_of(&me).await;
        hub.send_users(&friends, &hub.presence_json(&me));
    }
}

fn err(hub: &Hub, conn: u64, msg: &str) {
    hub.send_conn(conn, &serde_json::json!({ "t": "error", "error": msg }));
}

async fn handle(st: &Arc<AppState>, me: &str, conn_id: u64, m: In) {
    let hub = &st.messenger;
    match m {
        In::Chat { conv, text } => {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                .take(MAX_TEXT)
                .collect();
            let text = text.trim().to_string();
            if text.is_empty() {
                return;
            }
            let Some(members) = hub.members(me, &conv).await else {
                return err(hub, conn_id, "you're not in that conversation");
            };
            let msg = Msg {
                id: hub.new_msg_id(),
                conv,
                from: me.into(),
                text,
                time: now_secs(),
                call: None,
                event: None,
                file: None,
                fx: None,
                gif: None,
                klipy: None,
                deleted: false,
            };
            if let Err(e) = hub.post(msg, &members).await {
                eprintln!("chat write failed: {e}");
                err(hub, conn_id, "could not save the message");
            }
        }
        In::File { conv, path, text } => {
            let Some(members) = hub.members(me, &conv).await else {
                return err(hub, conn_id, "you're not in that conversation");
            };
            let rel = files::norm(&path);
            let Ok(full) = files::join_safe(&st.home(me), &rel) else {
                return err(hub, conn_id, "bad file path");
            };
            let md = match tokio::fs::metadata(&full).await {
                Ok(m) if m.is_file() => m,
                _ => return err(hub, conn_id, "that file isn't there"),
            };
            let (kind, mime) = sniff(&full).await;
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n').take(MAX_TEXT).collect();
            let msg = Msg {
                id: hub.new_msg_id(),
                conv,
                from: me.into(),
                text: text.trim().to_string(),
                time: now_secs(),
                call: None,
                event: None,
                file: Some(Attachment { owner: me.into(), path: rel, name, size: md.len(), kind: kind.into(), mime: mime.into() }),
                fx: None,
                gif: None,
                klipy: None,
                deleted: false,
            };
            if let Err(e) = hub.post(msg, &members).await {
                eprintln!("chat write failed: {e}");
                err(hub, conn_id, "could not save the message");
            }
        }
        In::Fx { conv, fx } => {
            if !FX.contains(&fx.as_str()) {
                return err(hub, conn_id, "unknown effect");
            }
            let Some(members) = hub.members(me, &conv).await else {
                return err(hub, conn_id, "you're not in that conversation");
            };
            {
                let now = now_ms();
                let mut last = hub.fx_last.lock().unwrap();
                let k = (me.to_string(), conv.clone());
                if last.get(&k).is_some_and(|t| now.saturating_sub(*t) < FX_GAP_MS) {
                    drop(last);
                    return err(hub, conn_id, "easy – wait a few seconds before the next one");
                }
                if last.len() > 10_000 {
                    last.clear();
                }
                last.insert(k, now);
            }
            let msg = Msg {
                id: hub.new_msg_id(),
                conv,
                from: me.into(),
                text: String::new(),
                time: now_secs(),
                call: None,
                event: None,
                file: None,
                fx: Some(fx),
                gif: None,
                klipy: None,
                deleted: false,
            };
            if let Err(e) = hub.post(msg, &members).await {
                eprintln!("chat write failed: {e}");
            }
        }
        In::Gif { conv, id } => {
            let Some(members) = hub.members(me, &conv).await else {
                return err(hub, conn_id, "you're not in that conversation");
            };
            let Some(g) = gifs::take(st, &id).await else {
                return err(hub, conn_id, "that GIF isn't in the library any more");
            };
            let msg = Msg {
                id: hub.new_msg_id(),
                conv,
                from: me.into(),
                text: String::new(),
                time: now_secs(),
                call: None,
                event: None,
                file: None,
                fx: None,
                gif: Some(GifRef { id: g.id, kind: g.kind, w: g.w, h: g.h }),
                klipy: None,
                deleted: false,
            };
            if let Err(e) = hub.post(msg, &members).await {
                eprintln!("chat write failed: {e}");
            }
        }
        In::Klipy { conv, slug, url, kind, w, h } => {
            let Some(members) = hub.members(me, &conv).await else {
                return err(hub, conn_id, "you're not in that conversation");
            };
            if !st.settings.klipy_on().await {
                return err(hub, conn_id, "KLIPY GIFs are switched off");
            }
            let slug_ok = (1..=150).contains(&slug.len())
                && slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
            if !slug_ok || !settings::klipy_media_url(&url) {
                return err(hub, conn_id, "that isn't a KLIPY GIF");
            }
            let msg = Msg {
                id: hub.new_msg_id(),
                conv,
                from: me.into(),
                text: String::new(),
                time: now_secs(),
                call: None,
                event: None,
                file: None,
                fx: None,
                gif: None,
                klipy: Some(KlipyRef {
                    slug,
                    url,
                    kind: if kind == "video" { "video".into() } else { "image".into() },
                    w: w.min(4096),
                    h: h.min(4096),
                }),
                deleted: false,
            };
            if let Err(e) = hub.post(msg, &members).await {
                eprintln!("chat write failed: {e}");
            }
        }
        In::Typing { conv } => {
            if let Some(members) = hub.members(me, &conv).await {
                let others: Vec<String> = members.into_iter().filter(|m| m != me).collect();
                hub.send_users(
                    &others,
                    &serde_json::json!({ "t": "typing", "conv": conv, "from": me }),
                );
            }
        }
        In::Call { conv, video } => start_call(st, me, conn_id, conv, video).await,
        In::Join { id } => join_call(st, me, conn_id, &id).await,
        In::Decline { id } => {
            let (dm_end, nobody_left) = {
                let mut calls = hub.calls.lock().unwrap();
                let Some(k) = calls.get_mut(&id) else { return };
                if !k.ringing.remove(me) {
                    return;
                }
                (
                    dm_users(&k.conv).is_some() && k.connected.is_none(),
                    k.ringing.is_empty() && k.peers.len() <= 1 && k.connected.is_none(),
                )
            };
            hub.send_user(me, &serde_json::json!({ "t": "unring", "id": id }));
            if dm_end || nobody_left {
                end_call(st, &id, "declined").await;
            }
        }
        In::Leave { id } => leave_call(st, &id, conn_id).await,
        In::Status { status } => hub.set_status(me, status).await,
    }
}

async fn start_call(st: &Arc<AppState>, me: &str, conn_id: u64, conv: String, video: bool) {
    let hub = &st.messenger;
    let Some(members) = hub.members(me, &conv).await else {
        return err(hub, conn_id, "you're not in that conversation");
    };
    if let Some((id, _)) = hub.call_in(&conv) {
        return join_call(st, me, conn_id, &id).await; // already running: just join it
    }
    if hub.user_in_call(me) {
        return err(hub, conn_id, "you're already in a call");
    }
    let invite: HashSet<String> = members
        .iter()
        .filter(|m| *m != me && hub.online(m) && !hub.user_in_call(m))
        .cloned()
        .collect();
    if invite.is_empty() {
        let others: Vec<&String> = members.iter().filter(|m| *m != me).collect();
        let why = if others.len() == 1 {
            if hub.online(others[0]) {
                format!("{} is busy in another call", others[0])
            } else {
                format!("{} is offline", others[0])
            }
        } else {
            "nobody else in this group is online (or they're all in other calls)".into()
        };
        return hub.send_conn(
            conn_id,
            &serde_json::json!({ "t": "ended", "id": "", "reason": why }),
        );
    }
    let id = random_hex(8);
    hub.calls.lock().unwrap().insert(
        id.clone(),
        Call {
            conv: conv.clone(),
            video,
            started_by: me.into(),
            connected: None,
            peers: HashMap::from([(conn_id, me.to_string())]),
            ringing: invite.clone(),
            everyone: BTreeSet::from([me.to_string()]),
            _status: None,
            media: HashMap::new(),
            direct: HashMap::new(),
            relayed: 0,
        },
    );
    hub.send_conn(conn_id, &serde_json::json!({ "t": "joined", "id": id, "conv": conv, "video": video, "me": conn_id, "peers": [] }));
    for u in &invite {
        let title = hub.title(u, &conv).await;
        hub.send_user(u, &serde_json::json!({ "t": "ring", "id": id, "conv": conv, "from": me, "title": title, "video": video }));
    }
    hub.broadcast_call_state(&conv).await;

    let st2 = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(RING_SECS)).await;
        let hub = &st2.messenger;
        let (stop, lonely) = {
            let mut calls = hub.calls.lock().unwrap();
            let Some(k) = calls.get_mut(&id) else { return };
            let stop: Vec<String> = k.ringing.drain().collect();
            (stop, k.connected.is_none())
        };
        for u in stop {
            hub.send_user(&u, &serde_json::json!({ "t": "unring", "id": id }));
        }
        if lonely {
            end_call(&st2, &id, "no answer").await;
        }
    });
}

async fn join_call(st: &Arc<AppState>, me: &str, conn_id: u64, id: &str) {
    let hub = &st.messenger;
    let conv = match hub.calls.lock().unwrap().get(id) {
        Some(k) => k.conv.clone(),
        None => {
            return hub.send_conn(
                conn_id,
                &serde_json::json!({ "t": "ended", "id": id, "reason": "that call has ended" }),
            );
        }
    };
    if hub.members(me, &conv).await.is_none() {
        return err(hub, conn_id, "you're not in that conversation");
    }
    if hub.user_in_call(me) {
        return err(
            hub,
            conn_id,
            "you're already in a call (maybe in another tab)",
        );
    }
    let (video, peers, first_connect, label, ip, via) = {
        let mut calls = hub.calls.lock().unwrap();
        let Some(k) = calls.get_mut(id) else { return };
        let peers: Vec<(u64, String)> = k.peers.iter().map(|(c, u)| (*c, u.clone())).collect();
        k.peers.insert(conn_id, me.into());
        k.ringing.remove(me);
        k.everyone.insert(me.into());
        let first_connect = k.connected.is_none();
        if first_connect {
            k.connected = Some(now_secs());
        }
        let conns = hub.conns.lock().unwrap();
        let (ip, via) = conns
            .get(&conn_id)
            .map(|c| (c.ip.clone(), c.via))
            .unwrap_or_default();
        let users: BTreeSet<&String> = k.peers.values().collect();
        let label = format!(
            "{} · {}",
            users.into_iter().cloned().collect::<Vec<_>>().join(", "),
            if k.video { "video" } else { "audio" }
        );
        (k.video, peers, first_connect, label, ip, via)
    };
    hub.send_user(me, &serde_json::json!({ "t": "unring", "id": id }));
    let list: Vec<_> = peers
        .iter()
        .map(|(c, u)| serde_json::json!({ "peer": c, "user": u }))
        .collect();
    hub.send_conn(conn_id, &serde_json::json!({ "t": "joined", "id": id, "conv": conv, "video": video, "me": conn_id, "peers": list }));
    for (c, _) in &peers {
        hub.send_conn(
            *c,
            &serde_json::json!({ "t": "peer_joined", "id": id, "peer": conn_id, "user": me }),
        );
    }
    // Admin Status page: list the call while it's connected.
    {
        let mut calls = hub.calls.lock().unwrap();
        if let Some(k) = calls.get_mut(id) {
            match &k._status {
                Some(g) => g.set_detail(label),
                None if first_connect => {
                    k._status = Some(status::Monitor::open_conn(
                        st,
                        status::Conn {
                            kind: "call",
                            user: k.started_by.clone(),
                            ip,
                            via,
                            detail: label,
                            since: now_secs(),
                        },
                    ));
                }
                None => {}
            }
        }
    }
    hub.broadcast_call_state(&conv).await;
}

async fn leave_call(st: &Arc<AppState>, id: &str, conn_id: u64) {
    let hub = &st.messenger;
    let (conv, others, end) = {
        let mut calls = hub.calls.lock().unwrap();
        let Some(k) = calls.get_mut(id) else { return };
        if k.peers.remove(&conn_id).is_none() {
            return;
        }
        k.media.remove(&conn_id); // ends that peer's media socket
        k.direct.remove(&conn_id);
        let others: Vec<u64> = k.peers.keys().copied().collect();
        // A 1:1 call ends when either side leaves; a group call when the last person does.
        let end = others.is_empty() || (dm_users(&k.conv).is_some() && k.connected.is_some());
        if let Some(g) = &k._status {
            let users: BTreeSet<&String> = k.peers.values().collect();
            g.set_detail(format!(
                "{} · {}",
                users.into_iter().cloned().collect::<Vec<_>>().join(", "),
                if k.video { "video" } else { "audio" }
            ));
        }
        (k.conv.clone(), others, end)
    };
    hub.send_conn(
        conn_id,
        &serde_json::json!({ "t": "ended", "id": id, "reason": "you left" }),
    );
    if end {
        return end_call(st, id, "hung up").await;
    }
    for c in others {
        hub.send_conn(
            c,
            &serde_json::json!({ "t": "peer_left", "id": id, "peer": conn_id }),
        );
    }
    hub.broadcast_call_state(&conv).await;
}

/// Finish a call for everyone and leave an entry in the conversation.
async fn end_call(st: &Arc<AppState>, id: &str, reason: &str) {
    let hub = &st.messenger;
    let Some(k) = hub.calls.lock().unwrap().remove(id) else {
        return;
    };
    let ev = serde_json::json!({ "t": "ended", "id": id, "reason": reason });
    for c in k.peers.keys() {
        hub.send_conn(*c, &ev);
    }
    for u in &k.ringing {
        hub.send_user(u, &serde_json::json!({ "t": "unring", "id": id }));
    }
    let members = hub.members_any(&k.conv).await;
    hub.send_users(
        &members,
        &serde_json::json!({ "t": "call_state", "conv": k.conv, "call": null }),
    );
    let log = Msg {
        id: hub.new_msg_id(),
        conv: k.conv.clone(),
        from: k.started_by.clone(),
        text: String::new(),
        time: now_secs(),
        call: Some(CallLog {
            video: k.video,
            secs: k.connected.map(|s| now_secs().saturating_sub(s)),
            people: k.everyone.into_iter().collect(),
            reason: reason.into(),
        }),
        event: None,
        file: None,
        fx: None,
        gif: None,
        klipy: None,
        deleted: false,
    };
    if let Err(e) = hub.post(log, &members).await {
        eprintln!("chat write failed: {e}");
    }
}

// ---------- media relay ----------

/// Frames bigger than this are refused (a 720p screen-share keyframe is ~100-200 KB).
const MAX_MEDIA_MSG: usize = 1024 * 1024;
static MEDIA_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Deserialize)]
pub struct MediaQuery {
    peer: u64,
}

/// `/ws/call/{id}?peer=<my peer id>`: the media path of one call participant.
///
///   client -> server  binary: [kind u8][flags u8][seq u16][ts u32][payload]  (kind 1 audio, 2 video)
///                     text:   small JSON for the other peers ({"t":"state"|"vcfg"|"keyreq"|"hello"|"rtc", "to"?}),
///                             or {"t":"direct","peer","on"} for the server (see below)
///   server -> client  binary: [sender peer u32] + the frame as sent
///                     text:   the JSON with "from": <sender peer> added
///
/// Browsers first try a direct WebRTC data channel to each other ("rtc" messages carry the
/// offer/answer/ICE). Once a receiver gets a sender's frames directly it sends "direct" and
/// the server stops relaying that sender to it; if the direct link fails, it switches back.
///
/// Frames for a peer whose link is backed up are dropped (the receiver asks for a new
/// keyframe when it notices a gap), so one slow viewer doesn't stall the others.
pub async fn media_socket(
    u: CurrentUser,
    State(st): St,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<MediaQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if !serial::origin_ok(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ok = st
        .messenger
        .calls
        .lock()
        .unwrap()
        .get(&id)
        .is_some_and(|k| k.peers.get(&q.peer) == Some(&u.username));
    if !ok {
        return AppError(StatusCode::NOT_FOUND, "not in that call".into()).into_response();
    }
    ws.max_message_size(MAX_MEDIA_MSG)
        .max_frame_size(MAX_MEDIA_MSG)
        .on_upgrade(move |sock| run_media(st, id, q.peer, sock))
}

async fn run_media(st: Arc<AppState>, id: String, peer: u64, mut sock: WebSocket) {
    let hub = &st.messenger;
    let generation = MEDIA_GEN.fetch_add(1, Ordering::Relaxed);
    let (tx, mut rx) = mpsc::channel::<Message>(400);
    {
        let mut calls = hub.calls.lock().unwrap();
        let Some(k) = calls.get_mut(&id).filter(|k| k.peers.contains_key(&peer)) else {
            return;
        };
        k.media.insert(peer, (generation, tx)); // replaces (and so closes) an older socket
    }
    let mut ping = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(20),
        Duration::from_secs(20),
    );
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if sock.send(Message::Ping(Default::default())).await.is_err() { break; }
            }
            out = rx.recv() => match out {
                Some(m) => if sock.send(m).await.is_err() { break; },
                None => break, // replaced by a newer socket, or left the call
            },
            msg = sock.recv() => match msg {
                Some(Ok(Message::Binary(b))) => {
                    if b.len() < 8 { continue; }
                    let mut out = Vec::with_capacity(b.len() + 4);
                    out.extend_from_slice(&(peer as u32).to_be_bytes());
                    out.extend_from_slice(&b);
                    let out = axum::body::Bytes::from(out);
                    let mut calls = hub.calls.lock().unwrap();
                    let Some(k) = calls.get_mut(&id) else { break };
                    for (p, (_, t)) in k.media.iter() {
                        let direct = k.direct.get(p).is_some_and(|d| d.contains(&peer));
                        if *p != peer && !direct && t.try_send(Message::Binary(out.clone())).is_ok() {
                            k.relayed += out.len() as u64;
                        }
                    }
                }
                Some(Ok(Message::Text(t))) => {
                    if t.len() > 64 * 1024 { continue; }
                    let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_str::<serde_json::Value>(t.as_str()) else { continue };
                    // {"t":"direct","peer":X,"on":bool}: "I now get X's media straight from X" (or not
                    // any more). For the server only.
                    if obj.get("t").and_then(|v| v.as_str()) == Some("direct") {
                        let (Some(x), Some(on)) = (obj.get("peer").and_then(|v| v.as_u64()), obj.get("on").and_then(|v| v.as_bool())) else { continue };
                        let mut calls = hub.calls.lock().unwrap();
                        let Some(k) = calls.get_mut(&id) else { break };
                        let set = k.direct.entry(peer).or_default();
                        if on { set.insert(x); } else { set.remove(&x); }
                        continue;
                    }
                    let to = obj.remove("to").and_then(|v| v.as_u64());
                    obj.insert("from".into(), peer.into());
                    let text = serde_json::Value::Object(obj).to_string();
                    let calls = hub.calls.lock().unwrap();
                    let Some(k) = calls.get(&id) else { break };
                    for (p, (_, tx)) in k.media.iter() {
                        if *p != peer && to.is_none_or(|to| to == *p) {
                            let _ = tx.try_send(Message::Text(text.clone().into()));
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
        }
    }
    let mut calls = hub.calls.lock().unwrap();
    if let Some(k) = calls.get_mut(&id) {
        if k.media.get(&peer).is_some_and(|(g, _)| *g == generation) {
            k.media.remove(&peer);
        }
    }
}

/// STUN servers browsers use to find a direct route to each other. Override with
/// DEBUGSHARE_ICE (a JSON array of RTCIceServer); `[]` means LAN-only direct links.
pub async fn ice(_u: CurrentUser) -> Json<serde_json::Value> {
    let v = std::env::var("DEBUGSHARE_ICE")
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|v| v.is_array())
        .unwrap_or_else(|| serde_json::json!([{ "urls": "stun:stun.cloudflare.com:3478" }]));
    Json(v)
}

// ---------- chat attachments ----------

/// Where an attachment's file is, if `user` may see it.
pub async fn attachment_path(st: &AppState, user: &str, conv: &str, id: u64) -> R<PathBuf> {
    let hub = &st.messenger;
    if hub.members(user, conv).await.is_none() {
        return Err(AppError(StatusCode::FORBIDDEN, "not your conversation".into()));
    }
    let att = hub
        .files
        .lock()
        .unwrap()
        .get(&id)
        .filter(|(c, _)| c == conv)
        .map(|(_, a)| a.clone())
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such attachment".into()))?;
    files::join_safe(&st.home(&att.owner), &att.path)
}

/// What a file really is, from its first bytes (never from its name). Only these types are
/// ever shown inline; everything else (including SVG/HTML) is download-only.
async fn sniff(p: &FsPath) -> (&'static str, &'static str) {
    use tokio::io::AsyncReadExt;
    let mut b = [0u8; 16];
    let n = match tokio::fs::File::open(p).await {
        Ok(mut f) => f.read(&mut b).await.unwrap_or(0),
        Err(_) => 0,
    };
    sniff_bytes(&b[..n])
}

/// See [`sniff`]: decides from the first bytes only.
pub fn sniff_bytes(b: &[u8]) -> (&'static str, &'static str) {
    let b = &b[..b.len().min(16)];
    let at = |i: usize, s: &[u8]| b.len() >= i + s.len() && &b[i..i + s.len()] == s;
    if at(0, b"\x89PNG\r\n\x1a\n") {
        ("image", "image/png")
    } else if at(0, b"\xff\xd8\xff") {
        ("image", "image/jpeg")
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        ("image", "image/gif")
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        ("image", "image/webp")
    } else if at(0, b"RIFF") && at(8, b"WAVE") {
        ("audio", "audio/wav")
    } else if at(4, b"ftyp") {
        if at(8, b"qt  ") {
            ("video", "video/quicktime")
        } else if at(8, b"M4A ") {
            ("audio", "audio/mp4")
        } else if at(8, b"heic") || at(8, b"heix") || at(8, b"mif1") || at(8, b"avif") {
            ("file", "application/octet-stream") // HEIC/AVIF stills: download (browser support varies)
        } else {
            ("video", "video/mp4")
        }
    } else if at(0, b"\x1a\x45\xdf\xa3") {
        ("video", "video/webm")
    } else if at(0, b"OggS") {
        ("audio", "audio/ogg")
    } else if at(0, b"ID3") || at(0, b"\xff\xfb") || at(0, b"\xff\xf3") || at(0, b"\xff\xf2") {
        ("audio", "audio/mpeg")
    } else {
        ("file", "application/octet-stream")
    }
}

#[derive(Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    download: bool,
}

/// `GET /api/chat/{conv}/file/{id}`: an attachment, for conversation members only.
/// Images/video/audio are served inline (with byte ranges, so videos can seek) under a
/// sandboxing CSP; anything else is a download.
pub async fn attachment(
    u: CurrentUser,
    State(st): St,
    Path((conv, id)): Path<(String, u64)>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> R<Response> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let hub = &st.messenger;
    if hub.members(&u.username, &conv).await.is_none() {
        return Err(AppError(StatusCode::FORBIDDEN, "not your conversation".into()));
    }
    let att = hub
        .files
        .lock()
        .unwrap()
        .get(&id)
        .filter(|(c, _)| *c == conv)
        .map(|(_, a)| a.clone())
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such attachment".into()))?;
    let gone = || AppError(StatusCode::GONE, "the sender has deleted this file".into());
    let path = files::join_safe(&st.home(&att.owner), &att.path).map_err(|_| gone())?;
    let mut file = tokio::fs::File::open(&path).await.map_err(|_| gone())?;
    let len = file.metadata().await?.len();

    let inline = !q.download && att.kind != "file";
    let ctype = if inline { att.mime.as_str() } else { "application/octet-stream" };
    let disp = format!(
        "{}; filename*=UTF-8''{}",
        if inline { "inline" } else { "attachment" },
        percent_encode(&att.name)
    );
    // Range: bytes=a-b | a- | -n (one range only)
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|r| {
        let (a, b) = r.strip_prefix("bytes=")?.split(',').next()?.trim().split_once('-')?;
        let (start, end) = match (a.parse::<u64>().ok(), b.parse::<u64>().ok()) {
            (Some(a), Some(b)) => (a, b.min(len.saturating_sub(1))),
            (Some(a), None) => (a, len.saturating_sub(1)),
            (None, Some(n)) => (len.saturating_sub(n), len.saturating_sub(1)),
            _ => return None,
        };
        (start <= end && start < len).then_some((start, end))
    });
    let mut res = match range {
        Some((start, end)) => {
            file.seek(std::io::SeekFrom::Start(start)).await?;
            let n = end - start + 1;
            let mut r = Body::from_stream(ReaderStream::with_capacity(file.take(n), 256 * 1024)).into_response();
            *r.status_mut() = StatusCode::PARTIAL_CONTENT;
            r.headers_mut().insert(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}").parse().unwrap());
            r.headers_mut().insert(header::CONTENT_LENGTH, n.into());
            r
        }
        None if headers.contains_key(header::RANGE) => {
            let mut r = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            r.headers_mut().insert(header::CONTENT_RANGE, format!("bytes */{len}").parse().unwrap());
            return Ok(r);
        }
        None => {
            let mut r = Body::from_stream(ReaderStream::with_capacity(file, 256 * 1024)).into_response();
            r.headers_mut().insert(header::CONTENT_LENGTH, len.into());
            r
        }
    };
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, ctype.parse().unwrap());
    h.insert(header::CONTENT_DISPOSITION, disp.parse().unwrap_or(header::HeaderValue::from_static("attachment")));
    h.insert(header::ACCEPT_RANGES, header::HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=86400"));
    // Even if opened directly, the file can't run scripts or load anything.
    h.insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static("default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'; sandbox"));
    Ok(res)
}
