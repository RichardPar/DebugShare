//! A shared GIF library (our own little GIPHY, no outside service).
//!
//! Anyone logged in can browse, search and send GIFs; anyone can add them (upload, save one
//! from a chat, or record one in the browser). Items are animated images (GIF/WebP, also
//! PNG/JPEG stickers) or short silent clips (MP4/WebM) that chat shows looping like a GIF.
//!
//! Files live in `<data>/gifs/<id>.<ext>`, the index in `gifs.json`. Each item is limited to
//! [`MAX_ITEM`] and the whole library to `DEBUGSHARE_GIF_LIBRARY` (default 2G); library items
//! don't count against anyone's personal quota.

use axum::body::Bytes;

use super::*;

pub const MAX_ITEM: usize = 8 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Gif {
    pub id: String,
    /// lower-case words people search for
    pub tags: Vec<String>,
    pub owner: String,
    pub file: String,
    /// "image" (GIF/WebP/PNG/JPEG) or "video" (MP4/WebM clip shown looping & muted)
    pub kind: String,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub w: u32,
    #[serde(default)]
    pub h: u32,
    pub created: u64,
    #[serde(default)]
    pub uses: u64,
}

pub struct Library {
    dir: PathBuf,
    index: PathBuf,
    pub items: RwLock<Vec<Gif>>,
}

impl Library {
    pub fn load(data_dir: &FsPath) -> Library {
        let dir = data_dir.join("gifs");
        std::fs::create_dir_all(&dir).expect("cannot create gifs folder");
        let index = data_dir.join("gifs.json");
        let items = match std::fs::read(&index) {
            Ok(b) => serde_json::from_slice(&b).expect("gifs.json is corrupt"),
            Err(_) => Vec::new(),
        };
        Library { dir, index, items: RwLock::new(items) }
    }
    async fn save(&self, items: &[Gif]) -> std::io::Result<()> {
        save_json(&self.index, items).await
    }
    pub fn path(&self, g: &Gif) -> PathBuf {
        self.dir.join(&g.file)
    }
}

fn library_cap() -> u64 {
    std::env::var("DEBUGSHARE_GIF_LIBRARY")
        .ok()
        .and_then(|s| quota::parse_size(&s).ok().flatten())
        .unwrap_or(2 << 30)
}

fn clean_tags(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s
        .split(|c: char| c == ',' || c == '#' || c.is_whitespace())
        .map(|t| t.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect::<String>().to_lowercase())
        .filter(|t| !t.is_empty() && t.len() <= 30)
        .collect();
    v.dedup();
    v.truncate(12);
    v
}

/// Add bytes to the library (shared by upload and "save from chat").
async fn add(st: &AppState, owner: &str, data: &[u8], tags: &str, w: u32, h: u32) -> R<Gif> {
    if data.len() > MAX_ITEM {
        return Err(AppError(StatusCode::PAYLOAD_TOO_LARGE, format!("GIFs can be at most {}", quota::fmt_size(MAX_ITEM as u64))));
    }
    let (kind, mime) = messenger::sniff_bytes(data);
    let ext = match mime {
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "video/mp4" | "video/quicktime" => "mp4",
        "video/webm" => "webm",
        _ => return Err(AppError::bad("that isn't a GIF, image or short video (GIF, WebP, PNG, JPEG, MP4, WebM)")),
    };
    if !matches!(kind, "image" | "video") {
        return Err(AppError::bad("unsupported file type"));
    }
    let tags = clean_tags(tags);
    if tags.is_empty() {
        return Err(AppError::bad("give it at least one tag, so people can find it"));
    }
    let lib = &st.gifs;
    let mut items = lib.items.write().await;
    let total: u64 = items.iter().map(|g| g.size).sum();
    if total + data.len() as u64 > library_cap() {
        return Err(AppError(StatusCode::INSUFFICIENT_STORAGE, "the GIF library is full – ask an admin to tidy it up".into()));
    }
    let id = random_hex(8);
    let g = Gif {
        file: format!("{id}.{ext}"),
        id,
        tags,
        owner: owner.into(),
        kind: kind.into(),
        mime: if mime == "video/quicktime" { "video/mp4".into() } else { mime.into() },
        size: data.len() as u64,
        w: w.min(4096),
        h: h.min(4096),
        created: now_secs(),
        uses: 0,
    };
    tokio::fs::write(lib.path(&g), data).await?;
    items.push(g.clone());
    lib.save(&items).await?;
    Ok(g)
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    q: String,
    /// popular | recent | mine
    #[serde(default)]
    sort: String,
    /// a category: only GIFs carrying exactly this tag (unlike `q`, which matches tag prefixes)
    #[serde(default)]
    cat: String,
}

pub async fn list(u: CurrentUser, State(st): St, Query(q): Query<ListQuery>) -> Json<serde_json::Value> {
    let words = clean_tags(&q.q);
    let cat = q.cat.trim().to_lowercase();
    let items = st.gifs.items.read().await;
    let mut v: Vec<&Gif> = items
        .iter()
        .filter(|g| q.sort != "mine" || g.owner == u.username)
        .filter(|g| words.iter().all(|w| g.tags.iter().any(|t| t.starts_with(w.as_str()))))
        .filter(|g| cat.is_empty() || g.tags.iter().any(|t| *t == cat))
        .collect();
    match q.sort.as_str() {
        "recent" | "mine" => v.sort_by(|a, b| b.created.cmp(&a.created)),
        _ => v.sort_by(|a, b| b.uses.cmp(&a.uses).then(b.created.cmp(&a.created))),
    }
    v.truncate(1000);
    let total: u64 = items.iter().map(|g| g.size).sum();
    Json(serde_json::json!({ "items": v, "count": items.len(), "bytes": total, "cap": library_cap() }))
}

#[derive(Deserialize)]
pub struct AddQuery {
    #[serde(default)]
    tags: String,
    #[serde(default)]
    w: u32,
    #[serde(default)]
    h: u32,
}

/// `POST /api/gifs?tags=…&w=&h=` with the file as the raw body.
pub async fn upload(u: CurrentUser, State(st): St, Query(q): Query<AddQuery>, body: Bytes) -> R<Json<Gif>> {
    Ok(Json(add(&st, &u.username, &body, &q.tags, q.w, q.h).await?))
}

#[derive(Deserialize)]
pub struct FromChat {
    conv: String,
    msg: u64,
    tags: String,
}

/// Save a picture/video someone sent in a chat into the library.
pub async fn from_chat(u: CurrentUser, State(st): St, Json(b): Json<FromChat>) -> R<Json<Gif>> {
    let path = messenger::attachment_path(&st, &u.username, &b.conv, b.msg).await?;
    let md = tokio::fs::metadata(&path).await.map_err(|_| AppError(StatusCode::GONE, "that file was deleted".into()))?;
    if md.len() > MAX_ITEM as u64 {
        return Err(AppError(StatusCode::PAYLOAD_TOO_LARGE, format!("too big for a GIF (max {})", quota::fmt_size(MAX_ITEM as u64))));
    }
    let data = tokio::fs::read(&path).await?;
    Ok(Json(add(&st, &u.username, &data, &b.tags, 0, 0).await?))
}

#[derive(Deserialize)]
pub struct EditTags {
    tags: String,
}

/// Change tags (whoever added it, or an admin).
pub async fn retag(u: CurrentUser, State(st): St, Path(id): Path<String>, Json(b): Json<EditTags>) -> R<StatusCode> {
    let tags = clean_tags(&b.tags);
    if tags.is_empty() {
        return Err(AppError::bad("give it at least one tag"));
    }
    let mut items = st.gifs.items.write().await;
    let g = items.iter_mut().find(|g| g.id == id).ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such GIF".into()))?;
    if g.owner != u.username && !u.admin {
        return Err(AppError(StatusCode::FORBIDDEN, "only whoever added it (or an admin) can change it".into()));
    }
    g.tags = tags;
    st.gifs.save(&items).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove(u: CurrentUser, State(st): St, Path(id): Path<String>) -> R<StatusCode> {
    let mut items = st.gifs.items.write().await;
    let i = items.iter().position(|g| g.id == id).ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such GIF".into()))?;
    if items[i].owner != u.username && !u.admin {
        return Err(AppError(StatusCode::FORBIDDEN, "only whoever added it (or an admin) can delete it".into()));
    }
    let g = items.remove(i);
    st.gifs.save(&items).await?;
    let _ = tokio::fs::remove_file(st.gifs.path(&g)).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The file itself (any logged-in user: it's a shared library). Never changes, so cache hard.
pub async fn file(_u: CurrentUser, State(st): St, Path(id): Path<String>) -> R<Response> {
    let g = st
        .gifs
        .items
        .read()
        .await
        .iter()
        .find(|g| g.id == id)
        .cloned()
        .ok_or_else(|| AppError(StatusCode::GONE, "this GIF was removed from the library".into()))?;
    let data = tokio::fs::read(st.gifs.path(&g)).await.map_err(|_| AppError(StatusCode::GONE, "file missing".into()))?;
    Ok((
        [
            (header::CONTENT_TYPE, g.mime.clone()),
            (header::CACHE_CONTROL, "private, max-age=31536000, immutable".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'; sandbox".into(),
            ),
        ],
        data,
    )
        .into_response())
}

/// Look up an item for sending (and count the use).
pub async fn take(st: &AppState, id: &str) -> Option<Gif> {
    let mut items = st.gifs.items.write().await;
    let g = items.iter_mut().find(|g| g.id == id)?;
    g.uses += 1;
    let out = g.clone();
    let _ = st.gifs.save(&items).await;
    Some(out)
}

pub async fn forget_user(st: &AppState, user: &str) {
    // Library items stay (others may use them) but lose their owner.
    let mut items = st.gifs.items.write().await;
    for g in items.iter_mut().filter(|g| g.owner == user) {
        g.owner = String::new();
    }
    let _ = st.gifs.save(&items).await;
}
