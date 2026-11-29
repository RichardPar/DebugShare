//! Per-user file spaces with folders, and sharing items with other users.
//!
//! Every location is addressed as (`root`, relative path):
//! - `root = "me"` (or empty): the logged-in user's own home folder
//! - `root = <share id>`: a file or folder someone shared with the logged-in user

use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub struct ShareRec {
    pub id: String,
    pub owner: String,
    /// Path inside the owner's home folder.
    pub path: String,
    pub dir: bool,
    /// The user it is shared with.
    pub user: String,
    /// May add/delete files inside a shared folder.
    pub write: bool,
    #[serde(default)]
    pub created: u64,
}

impl AppState {
    pub fn home(&self, user: &str) -> PathBuf {
        self.home_dir.join(user)
    }
}

/// "a//b/" -> "a/b"
pub fn norm(rel: &str) -> String {
    rel.split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Join a relative path onto `base`, rejecting anything that could escape it.
pub fn join_safe(base: &FsPath, rel: &str) -> R<PathBuf> {
    let mut p = base.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if sanitize(seg).as_deref() != Some(seg) {
            return Err(AppError::bad("invalid path"));
        }
        p.push(seg);
    }
    Ok(p)
}

fn join_rel(a: &str, b: &str) -> String {
    norm(&format!("{a}/{b}"))
}

fn not_found() -> AppError {
    AppError(StatusCode::NOT_FOUND, "not found".into())
}

fn read_only() -> AppError {
    AppError(StatusCode::FORBIDDEN, "this share is read-only".into())
}

struct Loc {
    owner: String,
    /// Absolute path of the root (home folder or shared item).
    base: PathBuf,
    /// Path of the root inside the owner's home ("" for a home).
    prefix: String,
    write: bool,
    file_share: bool,
}

async fn locate(st: &AppState, user: &str, root: &str) -> R<Loc> {
    if root.is_empty() || root == "me" {
        return Ok(Loc {
            owner: user.to_string(),
            base: st.home(user),
            prefix: String::new(),
            write: true,
            file_share: false,
        });
    }
    let s = st
        .shares
        .read()
        .await
        .iter()
        .find(|s| s.id == root && s.user == user)
        .cloned()
        .ok_or_else(not_found)?;
    Ok(Loc {
        base: join_safe(&st.home(&s.owner), &s.path)?,
        owner: s.owner,
        prefix: s.path,
        write: s.write && s.dir,
        file_share: !s.dir,
    })
}

// ---------- listing ----------

#[derive(Deserialize)]
pub struct LocQuery {
    #[serde(default)]
    root: String,
    #[serde(default)]
    dir: String,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    dir: bool,
    size: u64,
    modified: u64,
    /// Only filled in for your own files: who you shared this item with.
    shared_with: Vec<String>,
}

pub async fn list(
    u: CurrentUser,
    State(st): St,
    Query(q): Query<LocQuery>,
) -> R<Json<serde_json::Value>> {
    let loc = locate(&st, &u.username, &q.root).await?;
    if loc.file_share {
        return Err(AppError::bad("not a folder"));
    }
    let rel = norm(&q.dir);
    let dir = join_safe(&loc.base, &rel)?;
    let mut rd = tokio::fs::read_dir(&dir).await.map_err(|_| not_found())?;

    let shares = st.shares.read().await;
    let mut entries = Vec::new();
    while let Some(e) = rd.next_entry().await? {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let Ok(md) = tokio::fs::metadata(e.path()).await else {
            continue;
        };
        let owner_path = join_rel(&join_rel(&loc.prefix, &rel), &name);
        let shared_with = if loc.owner == u.username {
            shares
                .iter()
                .filter(|s| s.owner == u.username && s.path == owner_path)
                .map(|s| {
                    if s.write {
                        format!("{} (edit)", s.user)
                    } else {
                        s.user.clone()
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        entries.push(Entry {
            name,
            dir: md.is_dir(),
            size: if md.is_dir() { 0 } else { md.len() },
            modified: md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0),
            shared_with,
        });
    }
    entries.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(Json(
        serde_json::json!({ "owner": loc.owner, "write": loc.write, "entries": entries }),
    ))
}

// ---------- upload / mkdir / delete ----------

/// Resolve an upload destination folder, failing unless the user may write there.
/// Whose space a location belongs to (who pays for the storage).
pub async fn owner_of(st: &AppState, user: &str, root: &str) -> R<String> {
    Ok(locate(st, user, root).await?.owner)
}

pub async fn check_writable(st: &AppState, user: &str, root: &str, dir: &str) -> R<PathBuf> {
    let loc = locate(st, user, root).await?;
    if loc.file_share || !loc.write {
        return Err(read_only());
    }
    join_safe(&loc.base, &norm(dir))
}

pub async fn upload(
    u: CurrentUser,
    State(st): St,
    Query(q): Query<LocQuery>,
    headers: HeaderMap,
    mut mp: Multipart,
) -> R<Json<Vec<String>>> {
    let loc = locate(&st, &u.username, &q.root).await?;
    if loc.file_share || !loc.write {
        return Err(read_only());
    }
    // Quota: refuse early if the request is clearly too big, and stop mid-stream otherwise.
    let reserved = uploads::reserved(&st, &loc.owner, None);
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .unwrap_or(0);
    quota::check(&st, &loc.owner, &u.username, declared, reserved).await?;
    let mut room = quota::remaining(&st, &loc.owner, reserved).await;
    let dest = join_safe(&loc.base, &norm(&q.dir))?;
    tokio::fs::create_dir_all(&dest).await?;

    let mut saved = Vec::new();
    while let Some(mut field) = mp.next_field().await? {
        let Some(name) = field.file_name().and_then(sanitize) else {
            continue;
        };
        let tmp = st.tmp_dir.join(random_hex(12));
        let mut f = tokio::fs::File::create(&tmp).await?;
        let mut written = 0u64;
        let res: R<()> = async {
            while let Some(chunk) = field.chunk().await? {
                written += chunk.len() as u64;
                if room.is_some_and(|r| written > r) {
                    return Err(quota::check(&st, &loc.owner, &u.username, written, reserved)
                        .await
                        .err()
                        .unwrap_or_else(|| AppError(StatusCode::PAYLOAD_TOO_LARGE, "storage quota exceeded".into())));
                }
                f.write_all(&chunk).await?;
            }
            f.flush().await?;
            Ok(())
        }
        .await;
        drop(f);
        if let Err(e) = res {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
        let dest = dest.clone();
        let final_name = tokio::task::spawn_blocking(move || place_file(&dest, &tmp, &name))
            .await
            .unwrap()?;
        quota::adjust(&st, &loc.owner, written as i64);
        room = room.map(|r| r.saturating_sub(written));
        saved.push(final_name);
    }
    if saved.is_empty() {
        return Err(AppError::bad("no files in upload"));
    }
    Ok(Json(saved))
}

#[derive(Deserialize)]
pub struct MkdirBody {
    #[serde(default)]
    root: String,
    path: String,
}

pub async fn mkdir(u: CurrentUser, State(st): St, Json(b): Json<MkdirBody>) -> R<StatusCode> {
    let loc = locate(&st, &u.username, &b.root).await?;
    if loc.file_share || !loc.write {
        return Err(read_only());
    }
    let rel = norm(&b.path);
    if rel.is_empty() {
        return Err(AppError::bad("folder name required"));
    }
    let p = join_safe(&loc.base, &rel)?;
    if tokio::fs::metadata(&p).await.is_ok() {
        return Err(AppError(StatusCode::CONFLICT, "already exists".into()));
    }
    tokio::fs::create_dir_all(&p).await?;
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    root: String,
    path: String,
}

pub async fn delete(u: CurrentUser, State(st): St, Query(q): Query<PathQuery>) -> R<StatusCode> {
    let loc = locate(&st, &u.username, &q.root).await?;
    if loc.file_share || !loc.write {
        return Err(read_only());
    }
    let rel = norm(&q.path);
    if rel.is_empty() {
        return Err(AppError::bad("can't delete this folder"));
    }
    let p = join_safe(&loc.base, &rel)?;
    let md = tokio::fs::metadata(&p).await.map_err(|_| not_found())?;
    let freed = quota::size_of(p.clone()).await;
    if md.is_dir() {
        tokio::fs::remove_dir_all(&p).await?;
    } else {
        tokio::fs::remove_file(&p).await?;
    }
    quota::adjust(&st, &loc.owner, -(freed as i64));
    forget_path(&st, &loc.owner, &join_rel(&loc.prefix, &rel)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- download ----------

pub async fn download_root(u: CurrentUser, State(st): St, Path(root): Path<String>) -> R<Response> {
    serve(&st, &u.username, &root, "").await
}

pub async fn download(
    u: CurrentUser,
    State(st): St,
    Path((root, path)): Path<(String, String)>,
) -> R<Response> {
    serve(&st, &u.username, &root, &path).await
}

async fn serve(st: &AppState, user: &str, root: &str, path: &str) -> R<Response> {
    let loc = locate(st, user, root).await?;
    let rel = norm(path);
    let p = if loc.file_share {
        if !rel.is_empty() {
            return Err(not_found());
        }
        loc.base
    } else {
        join_safe(&loc.base, &rel)?
    };
    let file = tokio::fs::File::open(&p).await.map_err(|_| not_found())?;
    let md = file.metadata().await?;
    if !md.is_file() {
        return Err(not_found());
    }
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, md.len().to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{}", percent_encode(&name)),
            ),
        ],
        Body::from_stream(ReaderStream::with_capacity(file, 256 * 1024)),
    )
        .into_response())
}

// ---------- sharing ----------

/// Other users you can share with.
pub async fn people(u: CurrentUser, State(st): St) -> Json<Vec<String>> {
    let users = st.users.read().await;
    Json(
        users
            .iter()
            .map(|x| x.username.clone())
            .filter(|n| *n != u.username)
            .collect(),
    )
}

pub async fn shared_with_me(u: CurrentUser, State(st): St) -> Json<Vec<serde_json::Value>> {
    let shares = st.shares.read().await;
    let mut out: Vec<_> = shares
        .iter()
        .filter(|s| s.user == u.username)
        .filter(|s| join_safe(&st.home(&s.owner), &s.path).is_ok_and(|p| p.exists()))
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "owner": s.owner,
                "name": s.path.rsplit('/').next().unwrap_or(&s.path),
                "path": s.path,
                "dir": s.dir,
                "write": s.write,
            })
        })
        .collect();
    out.sort_by_key(|v| {
        (
            v["owner"].as_str().unwrap_or("").to_string(),
            v["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    Json(out)
}

pub async fn my_shares(u: CurrentUser, State(st): St) -> Json<Vec<ShareRec>> {
    let shares = st.shares.read().await;
    Json(
        shares
            .iter()
            .filter(|s| s.owner == u.username)
            .cloned()
            .collect(),
    )
}

#[derive(Deserialize)]
pub struct NewShare {
    path: String,
    user: String,
    #[serde(default)]
    write: bool,
}

/// Share one of your own items with a user (or update the access level if already shared).
pub async fn create_share(
    u: CurrentUser,
    State(st): St,
    Json(b): Json<NewShare>,
) -> R<Json<ShareRec>> {
    let rel = norm(&b.path);
    if rel.is_empty() {
        return Err(AppError::bad("pick a file or folder to share"));
    }
    let p = join_safe(&st.home(&u.username), &rel)?;
    let md = tokio::fs::metadata(&p).await.map_err(|_| not_found())?;
    if b.user == u.username || !st.users.read().await.iter().any(|x| x.username == b.user) {
        return Err(AppError::bad("no such user"));
    }
    let mut shares = st.shares.write().await;
    let rec = match shares
        .iter_mut()
        .find(|s| s.owner == u.username && s.path == rel && s.user == b.user)
    {
        Some(s) => {
            s.write = b.write && s.dir;
            s.clone()
        }
        None => {
            let rec = ShareRec {
                id: random_hex(8),
                owner: u.username.clone(),
                path: rel,
                dir: md.is_dir(),
                user: b.user,
                write: b.write && md.is_dir(),
                created: now_secs(),
            };
            shares.push(rec.clone());
            rec
        }
    };
    save_json(&st.shares_path, &*shares).await?;
    Ok(Json(rec))
}

/// The owner (or an admin) can revoke a share; the recipient can also remove it from their list.
pub async fn delete_share(u: CurrentUser, State(st): St, Path(id): Path<String>) -> R<StatusCode> {
    let mut shares = st.shares.write().await;
    let i = shares
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(not_found)?;
    let s = &shares[i];
    if s.owner != u.username && s.user != u.username && !u.admin {
        return Err(AppError(StatusCode::FORBIDDEN, "not your share".into()));
    }
    shares.remove(i);
    save_json(&st.shares_path, &*shares).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Drop shares of a deleted item (and anything inside it).
async fn forget_path(st: &AppState, owner: &str, path: &str) -> std::io::Result<()> {
    let mut shares = st.shares.write().await;
    let before = shares.len();
    let prefix = format!("{path}/");
    shares.retain(|s| !(s.owner == owner && (s.path == path || s.path.starts_with(&prefix))));
    if shares.len() != before {
        save_json(&st.shares_path, &*shares).await?;
    }
    Ok(())
}

pub async fn forget_user(st: &AppState, user: &str) -> std::io::Result<()> {
    let mut shares = st.shares.write().await;
    let before = shares.len();
    shares.retain(|s| s.owner != user && s.user != user);
    if shares.len() != before {
        save_json(&st.shares_path, &*shares).await?;
    }
    Ok(())
}
