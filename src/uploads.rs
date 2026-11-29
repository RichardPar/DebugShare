//! Chunked, resumable uploads.
//!
//! Large files are sent as a series of small requests so they pass proxies with a body-size
//! cap (Cloudflare: 100 MB per request) and survive flaky connections:
//!
//!   POST   /api/upload/start            {root, dir, name, size}  -> {id, chunk}
//!   PUT    /api/upload/{id}?offset=N    raw bytes                -> {received}
//!   POST   /api/upload/{id}/finish                               -> {name}
//!   DELETE /api/upload/{id}                                      (cancel)
//!
//! A PUT must start exactly at the number of bytes already received; otherwise the server
//! answers 409 with `received` so the client can carry on from there.

use axum::body::Body;
use futures_util::StreamExt;
use tokio::io::AsyncSeekExt;

use super::*;

/// Size the browser should use for each piece (keeps well under a 100 MB proxy limit).
pub const CHUNK: u64 = 32 * 1024 * 1024;
/// A single PUT may not exceed this, whatever the client claims.
const MAX_CHUNK: u64 = 96 * 1024 * 1024;
/// Unfinished uploads untouched for this long are thrown away.
const IDLE: Duration = Duration::from_secs(2 * 3600);
/// Unfinished uploads one user may have at once.
const MAX_OPEN_PER_USER: usize = 32;

pub struct UploadSess {
    user: String,
    /// whose space it goes into (who pays for the storage)
    owner: String,
    root: String,
    dir: String,
    name: String,
    size: u64,
    received: u64,
    tmp: PathBuf,
    busy: bool,
    touched: Instant,
}

pub type Uploads = Mutex<HashMap<String, UploadSess>>;

fn conflict(msg: &str, received: u64) -> Response {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({ "error": msg, "received": received })),
    )
        .into_response()
}

fn no_upload() -> AppError {
    AppError(StatusCode::NOT_FOUND, "upload not found (expired?)".into())
}

#[derive(Deserialize)]
pub struct StartBody {
    #[serde(default)]
    root: String,
    #[serde(default)]
    dir: String,
    name: String,
    size: u64,
}

pub async fn start(
    u: CurrentUser,
    State(st): St,
    Json(b): Json<StartBody>,
) -> R<Json<serde_json::Value>> {
    files::check_writable(&st, &u.username, &b.root, &b.dir).await?;
    let owner = files::owner_of(&st, &u.username, &b.root).await?;
    quota::check(&st, &owner, &u.username, b.size, reserved(&st, &owner, None)).await?;
    let name = sanitize(&b.name).ok_or_else(|| AppError::bad("invalid file name"))?;
    let open = st.uploads.lock().unwrap().values().filter(|s| s.user == u.username).count();
    if open >= MAX_OPEN_PER_USER {
        return Err(AppError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many uploads in progress – wait for some to finish".into(),
        ));
    }
    let id = random_hex(16);
    let tmp = st.tmp_dir.join(format!("chunked-{id}"));
    tokio::fs::File::create(&tmp).await?;
    st.uploads.lock().unwrap().insert(
        id.clone(),
        UploadSess {
            owner,
            user: u.username,
            root: b.root,
            dir: b.dir,
            name,
            size: b.size,
            received: 0,
            tmp,
            busy: false,
            touched: Instant::now(),
        },
    );
    Ok(Json(serde_json::json!({ "id": id, "chunk": CHUNK })))
}

#[derive(Deserialize)]
pub struct OffsetQuery {
    offset: u64,
}

pub async fn put_chunk(
    u: CurrentUser,
    State(st): St,
    Path(id): Path<String>,
    Query(q): Query<OffsetQuery>,
    body: Body,
) -> Response {
    // Claim the session (one chunk at a time per upload).
    let (tmp, received, size) = {
        let mut ups = st.uploads.lock().unwrap();
        let Some(s) = ups.get_mut(&id).filter(|s| s.user == u.username) else {
            return no_upload().into_response();
        };
        if s.busy {
            return conflict("another chunk is still being written", s.received);
        }
        if q.offset != s.received {
            return conflict("offset mismatch", s.received);
        }
        s.busy = true;
        s.touched = Instant::now();
        (s.tmp.clone(), s.received, s.size)
    };

    let res = write_chunk(&tmp, received, size, body).await;

    let mut ups = st.uploads.lock().unwrap();
    let Some(s) = ups.get_mut(&id) else {
        return no_upload().into_response(); // cancelled meanwhile
    };
    s.busy = false;
    s.touched = Instant::now();
    match res {
        Ok(n) => {
            s.received += n;
            Json(serde_json::json!({ "received": s.received })).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// Append one chunk at `offset`. On any failure the file is cut back to `offset`,
/// so the client can simply resend the same chunk.
async fn write_chunk(tmp: &FsPath, offset: u64, size: u64, body: Body) -> R<u64> {
    let mut f = tokio::fs::OpenOptions::new().write(true).open(tmp).await?;
    f.set_len(offset).await?;
    f.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut n: u64 = 0;
    let mut stream = body.into_data_stream();
    let res: R<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| AppError::bad(format!("upload interrupted: {e}")))?;
            n += chunk.len() as u64;
            if n > MAX_CHUNK || offset + n > size {
                return Err(AppError::bad("chunk too large"));
            }
            f.write_all(&chunk).await?;
        }
        f.flush().await?;
        Ok(())
    }
    .await;
    if let Err(e) = res {
        let _ = f.set_len(offset).await;
        return Err(e);
    }
    Ok(n)
}

pub async fn finish(
    u: CurrentUser,
    State(st): St,
    Path(id): Path<String>,
) -> R<Json<serde_json::Value>> {
    let sess = {
        let mut ups = st.uploads.lock().unwrap();
        let s = ups
            .get(&id)
            .filter(|s| s.user == u.username)
            .ok_or_else(no_upload)?;
        if s.busy {
            return Err(AppError(
                StatusCode::CONFLICT,
                "a chunk is still being written".into(),
            ));
        }
        if s.received != s.size {
            return Err(AppError::bad(format!(
                "incomplete: {} of {} bytes",
                s.received, s.size
            )));
        }
        ups.remove(&id).unwrap()
    };
    // Re-check: access may have been revoked while uploading.
    let dest = match files::check_writable(&st, &u.username, &sess.root, &sess.dir).await {
        Ok(d) => d,
        Err(e) => {
            let _ = tokio::fs::remove_file(&sess.tmp).await;
            return Err(e);
        }
    };
    // Re-check the quota too (other uploads may have finished meanwhile).
    if let Err(e) = quota::check(&st, &sess.owner, &u.username, sess.size, reserved(&st, &sess.owner, None)).await {
        let _ = tokio::fs::remove_file(&sess.tmp).await;
        return Err(e);
    }
    tokio::fs::create_dir_all(&dest).await?;
    let (tmp, name, owner, size) = (sess.tmp, sess.name, sess.owner, sess.size);
    let saved = tokio::task::spawn_blocking(move || {
        let r = place_file(&dest, &tmp, &name);
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r
    })
    .await
    .unwrap()?;
    quota::adjust(&st, &owner, size as i64);
    Ok(Json(serde_json::json!({ "name": saved })))
}

pub async fn cancel(u: CurrentUser, State(st): St, Path(id): Path<String>) -> StatusCode {
    let removed = {
        let mut ups = st.uploads.lock().unwrap();
        match ups.get(&id) {
            Some(s) if s.user == u.username => ups.remove(&id),
            _ => None,
        }
    };
    if let Some(s) = removed {
        let _ = tokio::fs::remove_file(&s.tmp).await;
    }
    StatusCode::NO_CONTENT
}

/// Background janitor for abandoned uploads.
pub async fn reaper(st: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    loop {
        tick.tick().await;
        let stale: Vec<PathBuf> = {
            let mut ups = st.uploads.lock().unwrap();
            let dead: Vec<String> = ups
                .iter()
                .filter(|(_, s)| !s.busy && s.touched.elapsed() > IDLE)
                .map(|(k, _)| k.clone())
                .collect();
            dead.into_iter()
                .filter_map(|k| ups.remove(&k))
                .map(|s| s.tmp)
                .collect()
        };
        for p in stale {
            let _ = tokio::fs::remove_file(p).await;
        }
    }
}

/// Unfinished uploads, for the admin status page.
pub fn summary(st: &AppState) -> Vec<serde_json::Value> {
    let ups = st.uploads.lock().unwrap();
    let mut v: Vec<_> = ups
        .values()
        .map(|s| {
            let path = if s.dir.is_empty() {
                s.name.clone()
            } else {
                format!("{}/{}", s.dir, s.name)
            };
            serde_json::json!({
                "user": s.user,
                "path": path,
                "shared": s.root != "me" && !s.root.is_empty(),
                "size": s.size,
                "received": s.received,
                "idle_secs": s.touched.elapsed().as_secs(),
            })
        })
        .collect();
    v.sort_by_key(|j| j["idle_secs"].as_u64());
    v
}

/// Bytes promised to unfinished uploads into `owner`'s space (optionally not counting one).
pub fn reserved(st: &AppState, owner: &str, except: Option<&str>) -> u64 {
    st.uploads
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, s)| s.owner == owner && except != Some(id.as_str()))
        .map(|(_, s)| s.size)
        .sum()
}
