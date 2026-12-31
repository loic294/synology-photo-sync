use super::*;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, DefaultBodyLimit, Query, State,
    },
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get as route, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use futures_util::StreamExt;
use network::{auth, bearer, rpc};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "ui/dist/"]
struct Assets;
fn browser_routes() -> Router<App> {
    Router::new()
        .route("/api/login", post(login))
        .route("/api/ws", route(socket))
        .route("/api/action", post(action))
        .route("/api/state", route(state))
        .route("/api/list", route(list))
        .route("/api/browse", route(dirs))
        .route("/api/preview", route(preview))
        .fallback(asset)
}

pub fn router(app: App) -> Router {
    browser_routes()
        .route("/api/logs", route(logs))
        .route("/pair", post(pair))
        .route("/peer", post(peer))
        .route("/chunk", post(chunk))
        .route("/control", route(control))
        .route("/observe", route(observe))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(app)
}
pub async fn serve_desktop(app: App, path: PathBuf) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    ensure!(path.is_absolute(), "Expected absolute UI socket path");
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.file_type().is_socket(),
            "UI socket path already occupied"
        );
        std::fs::remove_file(&path)?;
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    // DSM's nginx runs as a different user. Only the browser routes are exposed;
    // requests still require an administrator ticket or an authenticated session.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    let desktop = browser_routes()
        .route("/api/dsm-login", post(dsm_login))
        .route("/api/log-view", route(log_view));
    axum::serve(listener, desktop.with_state(app)).await?;
    Ok(())
}
async fn asset(uri: Uri) -> Response {
    let path = match uri.path() {
        "/" => "index.html",
        p => p.trim_start_matches('/'),
    };
    static_file(path)
}
fn static_file(path: &str) -> Response {
    let Some(file) = Assets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = match path.rsplit('.').next() {
        Some("css") => "text/css",
        Some("js") => "text/javascript",
        Some("svg") => "image/svg+xml",
        Some("html") => "text/html",
        _ => "application/octet-stream",
    };
    (
        [
            ("content-type", mime),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("content-security-policy", "frame-ancestors 'self'"),
        ],
        file.data.into_owned(),
    )
        .into_response()
}
fn response(r: Result<Value>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            let code = if e.is::<FolderPaused>() {
                StatusCode::CONFLICT
            } else if e.is::<network::BatchInterrupted>() {
                StatusCode::SERVICE_UNAVAILABLE
            } else if e.to_string() == "Unauthorized" {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            (code, Json(json!({"error":format!("{e:#}")}))).into_response()
        }
    }
}
fn session(app: &App, token: Option<&str>) -> Result<()> {
    ensure!(
        token
            .and_then(|k| app.sessions.lock().unwrap().get(k).copied())
            .is_some_and(|expiry| expiry > now()),
        "Unauthorized"
    );
    Ok(())
}
async fn login(State(a): State<App>, Json(v): Json<Value>) -> Response {
    response((|| {
        let ticket = text(&v, "token")?;
        ensure!(
            ticket.len() == 64 && ticket.bytes().all(|c| c.is_ascii_hexdigit()),
            "Unauthorized"
        );
        let file = a.data.join(format!("login-{ticket}"));
        let meta = file
            .symlink_metadata()
            .map_err(|_| anyhow::anyhow!("Unauthorized"))?;
        ensure!(
            meta.is_file() && meta.modified()?.elapsed()? < Duration::from_secs(60),
            "Unauthorized"
        );
        let user = std::fs::read_to_string(&file)?;
        std::fs::remove_file(file)?;
        ensure!(!user.trim().is_empty(), "Unauthorized");
        Ok(new_session(&a))
    })())
}
fn new_session(a: &App) -> Value {
    let key = uid();
    let mut sessions = a.sessions.lock().unwrap();
    sessions.retain(|_, expiry| *expiry > now());
    sessions.insert(key.clone(), now() + 28800);
    json!({"token":key})
}

async fn dsm_login(State(a): State<App>, h: HeaderMap, Json(_): Json<Value>) -> Response {
    let result: Result<Value>=async{
        let header=|name:&str|h.get(name).and_then(|v|v.to_str().ok()).unwrap_or("");
        ensure!(header("x-twinsync-login")=="1" && !header("cookie").is_empty(),"Unauthorized");
        ensure!(!header("x-syno-token").trim().is_empty(),"The DSM sign-in header was not received. Check reverse proxy headers. (DSM-15)");
        let helper=std::env::var_os("TWINSYNC_AUTH_HELPER").context("DSM authentication helper not configured")?;
        let mut command=tokio::process::Command::new(helper);
        command.env_clear().kill_on_drop(true)
            .env("REQUEST_METHOD","GET")
            .env("HTTP_COOKIE",header("cookie"))
            .env("HTTP_X_SYNO_TOKEN",header("x-syno-token"))
            .env("HTTP_HOST",header("host"))
            .env("HTTP_USER_AGENT",header("user-agent"))
            .env("REMOTE_ADDR",header("x-twinsync-client"))
            .env("SERVER_ADDR",header("x-twinsync-server"))
            .env("SERVER_PORT",header("x-twinsync-port"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if header("x-twinsync-scheme")=="https"{command.env("HTTPS","on");}
        let status=tokio::time::timeout(Duration::from_secs(10),command.status()).await.context("DSM sign-in timed out")??;
        if !status.success(){
            warn!(code=?status.code(),"DSM administrator check rejected");
            match status.code(){
                Some(10)=>anyhow::bail!("Unauthorized"),
                Some(11)=>anyhow::bail!("DSM could not validate the session. Sign in again on this hostname and retry. (DSM-11)"),
                Some(13)=>anyhow::bail!("TwinSync requires a DSM administrator account. (DSM-13)"),
                Some(16)=>anyhow::bail!("This DSM installation cannot run the session validator as the package user. (DSM-16)"),
                _=>anyhow::bail!("Unable to verify DSM administrator membership. (DSM-12)"),
            }
        }
        Ok(new_session(&a))
    }.await;
    ([("cache-control", "no-store")], response(result)).into_response()
}
#[derive(Deserialize)]
struct LogQuery {
    limit: usize,
}

async fn log_view(State(app): State<App>, h: HeaderMap, Query(query): Query<LogQuery>) -> Response {
    let result: Result<Value> = async {
        session(&app, bearer(&h))?;
        let dir = app.data.join("logs");
        let text = tokio::task::spawn_blocking(move || recent_logs(&dir, query.limit)).await??;
        Ok(json!({"text":text}))
    }
    .await;
    ([("cache-control", "no-store")], response(result)).into_response()
}

// Read backwards in blocks so a short tail never loads an entire day's log.
fn recent_logs(dir: &Path, limit: usize) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    ensure!(
        matches!(limit, 100 | 500 | 1000 | 5000),
        "Unsupported log line count"
    );
    let mut files = vec![];
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(date) = name.to_str().and_then(|n| n.strip_prefix("sync.")) else {
            continue;
        };
        if date.len() == 10
            && date.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
            && entry.file_type()?.is_file()
        {
            files.push(entry.path());
        }
    }
    files.sort_unstable();
    let mut remaining = limit;
    let mut output = Vec::new();
    for path in files.iter().rev().take(7) {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let mut end = file.metadata()?.len();
        if end == 0 {
            continue;
        }
        let mut last = true;
        while end > 0 && remaining > 0 {
            let size = end.min(64 * 1024) as usize;
            end -= size as u64;
            file.seek(SeekFrom::Start(end))?;
            let mut block = vec![0; size];
            file.read_exact(&mut block)?;
            if last && block.last() != Some(&b'\n') {
                output.push(b'\n');
            }
            for &byte in block.iter().rev() {
                if byte == b'\n' && !last {
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
                last = false;
                output.push(byte);
            }
            ensure!(
                output.len() <= 16 * 1024 * 1024,
                "Log selection exceeds 16 MiB. Select fewer lines."
            );
        }
        if remaining == 0 {
            break;
        }
        remaining -= 1;
        if remaining == 0 {
            break;
        }
    }
    output.reverse();
    Ok(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn tail_spans_rotations_and_preserves_complete_lines() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        assert!(recent_logs(root, 100)?.is_empty());
        assert!(recent_logs(root, 101).is_err());
        let lines: Vec<_> = (0..5100)
            .map(|n| format!("line {n}: {}\n", "é".repeat(38)))
            .collect();
        std::fs::write(root.join("sync.2026-01-01"), lines[..5050].concat())?;
        std::fs::write(
            root.join("sync.2026-01-02"),
            lines[5050..].concat().trim_end(),
        )?;
        std::fs::write(root.join("sync.2026-01-03"), "")?;
        std::fs::write(root.join("sync.private"), "not a log")?;
        std::os::unix::fs::symlink(root.join("sync.private"), root.join("sync.2026-01-04"))?;
        for limit in [100, 500, 1000, 5000] {
            assert_eq!(recent_logs(root, limit)?, lines[5100 - limit..].concat());
        }
        Ok(())
    }
}

async fn logs(
    State(a): State<App>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    h: HeaderMap,
    Query(q): Query<Value>,
) -> Response {
    response((|| {
        use std::io::{Read, Seek, SeekFrom};
        ensure!(
            addr.ip().is_loopback()
                && bearer(&h).is_some()
                && get(&a.db()?, "diagnostics")?.as_deref() == bearer(&h),
            "Unauthorized"
        );
        let last = std::fs::read_dir(a.data.join("logs"))?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|f| f.file_name().to_string_lossy().starts_with("sync."))
            .max_by_key(|f| f.file_name())
            .context("No logs")?;
        let mut f = std::fs::File::open(last.path())?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(262144)))?;
        let mut bytes = vec![];
        f.take(262144).read_to_end(&mut bytes)?;
        let filter = q["filter"].as_str().unwrap_or("");
        Ok(
            json!({"lines":String::from_utf8_lossy(&bytes).lines().rev().filter(|line|line.contains(filter)).take(1000).collect::<Vec<_>>()}),
        )
    })())
}
async fn pair(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    response(network::accept(&a, &h, v).await)
}
#[derive(Deserialize)]
struct Range {
    root: String,
    id: String,
    offset: u64,
    epoch: u64,
    batch: Option<String>,
    first: Option<u64>,
    count: Option<usize>,
}
async fn chunk(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Range>,
    data: axum::body::Bytes,
) -> Response {
    let result: Result<_> = async {
        let _guard = a.gate.read().await;
        let c = auth(&a, &h)?;
        ensure!(
            !c.frozen && c.leader != c.side && c.epoch == q.epoch,
            "Stale coordinator"
        );
        let root = c.root(&q.root)?.paths[c.side].clone();
        a.checkpoint(&q.root)?;
        let read = h
            .get("content-type")
            .is_some_and(|v| v == "application/json");
        let batch = if let Some(batch) = q.batch {
            ensure!(!read, "Unexpected read batch");
            let first = q.first.context("Missing batch offset")?;
            let spec = network::Batch {
                batch,
                first,
                count: q.count.context("Missing batch size")?,
            };
            let parts =
                a.uploads
                    .lock()
                    .unwrap()
                    .receive(&q.root, &q.id, spec, q.offset, data.clone())?;
            let Some(parts) = parts else {
                return Ok((StatusCode::ACCEPTED, [(network::IO_TIMING, "0,0")]).into_response());
            };
            Some((first, parts))
        } else {
            None
        };
        tokio::task::spawn_blocking(move || -> Result<_> {
            ensure!(root.canonicalize()? == root, "Root unavailable");
            let started = std::time::Instant::now();
            let (bytes, flush) = if read {
                let bytes = files::read(
                    &root,
                    &serde_json::from_slice(&data)?,
                    q.offset,
                    engine::CHUNK,
                )?;
                (bytes, Duration::ZERO)
            } else if let Some((first, parts)) = batch {
                (
                    Vec::new(),
                    files::append_batch(&root, &q.id, first, &parts)?,
                )
            } else {
                ensure!(data.len() <= engine::CHUNK, "Oversize chunk");
                (Vec::new(), files::append(&root, &q.id, q.offset, &data)?)
            };
            let timing = format!("{},{}", started.elapsed().as_micros(), flush.as_micros());
            Ok(([(network::IO_TIMING, timing)], bytes).into_response())
        })
        .await?
    }
    .await;
    match result {
        Ok(data) => data,
        Err(e) => response(Err(e)),
    }
}
async fn control(State(a): State<App>, h: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !auth(&a, &h).is_ok_and(|c| c.side == c.leader) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = network::incoming(a, socket).await {
            warn!("Control connection: {e:#}")
        }
    })
}
async fn peer(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    response(
        async {
            auth(&a, &h)?;
            let op = text(&v, "op")?;
            if op == "handover" {
                return crate::handover::receive(&a, v).await;
            }
            let _guard = a.gate.read().await;
            let c = a.config()?;
            ensure!(v["epoch"] == c.epoch && !c.frozen, "Stale coordinator");
            if matches!(op, "thumbnail" | "preview") {
                let bytes = media(&a, &c, &v).await?;
                return Ok(json!({"mime":"image/jpeg","data":B64.encode(bytes)}));
            }
            if c.active() {
                return match op {
                    "settings" => Ok(json!({"roots":c.roots,"ignore":c.ignore})),
                    "state" => snapshot(&a, 1 - c.side),
                    "list" => items(&a, 1 - c.side, serde_json::from_value(v["query"].clone())?),
                    "resolve" => engine::resolve(&a, &c, 1 - c.side, &v),
                    _ => anyhow::bail!("Coordinator-only operation"),
                };
            }
            if op == "validate" {
                return validate(&a, text(&v, "path")?);
            }
            if op == "folder-pause" {
                let _serial = a.pause_control.lock().await;
                a.set_paused(
                    text(&v, "root")?,
                    v["paused"].as_bool().context("Expected pause state")?,
                )?;
                return Ok(json!({}));
            }
            let app = a.clone();
            tokio::task::spawn_blocking(move || engine::local(&app, &c, &v)).await?
        }
        .await,
    )
}
fn volumes() -> Result<Vec<PathBuf>> {
    if let Some(base) = std::env::var_os("TWINSYNC_VOLUME") {
        return Ok(vec![PathBuf::from(base).canonicalize()?]);
    }
    Ok(std::fs::read_dir("/")?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.to_str()
                .and_then(|s| s.strip_prefix("/volume"))
                .is_some_and(|n| n.parse::<u32>().is_ok())
        })
        .collect())
}
fn folder_error(path: &Path, error: std::io::Error) -> anyhow::Error {
    let path = path.display();
    match error.kind() {
        std::io::ErrorKind::NotFound => anyhow::anyhow!(
            "Folder not found: {path}. Check the volume, spelling and capitalization, or use Browse."
        ),
        std::io::ErrorKind::PermissionDenied => anyhow::anyhow!(
            "Access denied to {path}. Grant the TwinSync system internal user Read/Write on the shared folder and check subfolder permissions."
        ),
        _ => anyhow::anyhow!("Cannot access {path}: {error}"),
    }
}

fn allowed(a: &App, path: &Path, volumes: &[PathBuf]) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "Enter an absolute NAS path such as /volume1/photo"
    );
    let volume = volumes
        .iter()
        .find(|v| path.starts_with(v))
        .context("Path must be on an existing NAS volume, such as /volume1/photo")?;
    ensure!(
        !path.starts_with(&a.data) && (path == volume || !a.data.starts_with(path)),
        "Cannot select TwinSync package data or a folder containing it"
    );
    ensure!(
        !path.components().any(|s| {
            let n = s.as_os_str().to_string_lossy();
            n == ".." || n.starts_with('@') || n.starts_with('#') || n.starts_with(".twinsync")
        }),
        "Parent references and reserved system folders are not allowed"
    );
    let real = path.canonicalize().map_err(|e| folder_error(path, e))?;
    ensure!(
        real == path,
        "Choose the actual folder, not a symbolic link: {}",
        path.display()
    );
    ensure!(
        path.metadata().map_err(|e| folder_error(path, e))?.is_dir(),
        "Not a directory: {}",
        path.display()
    );
    Ok(())
}
fn validate(a: &App, s: &str) -> Result<Value> {
    let p = Path::new(s);
    let volumes = volumes()?;
    allowed(a, p, &volumes)?;
    ensure!(
        !volumes.iter().any(|v| v == p),
        "Select a share or subdirectory"
    );
    std::fs::read_dir(p).map_err(|e| folder_error(p, e))?;
    let probe = p.join(format!(".twinsync-probe-{}", uid()));
    std::fs::create_dir(&probe).map_err(|e| folder_error(p, e))?;
    std::fs::remove_dir(probe).map_err(|e| folder_error(p, e))?;
    Ok(json!({}))
}
pub fn browse(a: &App, path: &str) -> Result<Value> {
    let mut paths = vec![];
    let volumes = volumes()?;
    let mut selectable = false;
    if path.is_empty() || path == "/" {
        paths = volumes
    } else {
        let p = Path::new(path);
        allowed(a, p, &volumes)?;
        selectable = !volumes.iter().any(|v| v == p);
        for entry in std::fs::read_dir(p).map_err(|e| folder_error(p, e))? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let child = entry.path();
            if allowed(a, &child, &volumes).is_ok() {
                paths.push(child)
            }
        }
    }
    paths.sort();
    ensure!(paths.len() <= 1000, "Too many folders; enter path directly");
    Ok(json!({"paths":paths,"selectable":selectable}))
}
async fn dirs(State(a): State<App>, h: HeaderMap, Query(v): Query<Value>) -> Response {
    response(
        async {
            session(&a, bearer(&h))?;
            ensure!(a.config()?.active(), "Coordinator only");
            if v["side"] == "remote" {
                rpc(&a, json!({"op":"browse","path":v["path"]})).await
            } else {
                browse(&a, text(&v, "path")?)
            }
        }
        .await,
    )
}
async fn action(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    response(
        async {
            session(&a, bearer(&h))?;
            let op = text(&v, "action")?;
            if matches!(op, "pause" | "resume") {
                let _guard = a
                    .gate
                    .try_read()
                    .context("Settings are changing. Retry shortly.")?;
                let _serial = a.pause_control.lock().await;
                let c = a.config()?;
                ensure!(c.active(), "Coordinator only");
                let root = text(&v, "root")?;
                c.root(root)?;
                let paused = op == "pause";
                // Stop dispatch first. On restart release the receiver before
                // waking local workers so a resumed chunk cannot race the peer.
                if paused {
                    a.set_paused(root, true)?;
                }
                if a.connected() {
                    let command = json!({"op":"folder-pause","root":root,"paused":paused});
                    let result = tokio::time::timeout(Duration::from_secs(8), rpc(&a, command))
                        .await
                        .context("Peer did not confirm the change")
                        .and_then(|r| r);
                    if let Err(e) = result {
                        a.signal("reconnect");
                        return Err(e.context(
                            "Folder remains paused. Reconnecting to synchronize the peer",
                        ));
                    }
                } else {
                    // A connection still fetching settings may have read the previous state.
                    a.signal("reconnect");
                }
                if !paused {
                    a.set_paused(root, false)?;
                }
                return Ok(json!({"paused":paused}));
            }
            if op == "ignore" {
                let rules = serde_json::from_value(v["ignore"].clone())?;
                tokio::task::spawn_blocking(move || a.queue_ignore(rules)).await??;
                return Ok(json!({"ignorePending":true}));
            }
            if op == "resolve" {
                let _guard = a.gate.read().await;
                let c = a.config()?;
                if c.active() {
                    return engine::resolve(&a, &c, c.side, &v);
                }
                return rpc(
                    &a,
                    json!({"op":"resolve","ids":v["ids"],"choice":v["choice"]}),
                )
                .await;
            }
            let _guard = a.gate.write().await;
            let mut c = a.config()?;
            if op == "setup" {
                return network::setup(&a, &mut c, &v);
            }
            if op == "pair" {
                return network::pair(&a, &mut c, &v).await;
            }
            if matches!(op, "restore" | "purge") {
                let out = engine::local(&a, &c, &json!({"op":op,"id":v["id"],"root":v["root"]}))?;
                a.signal("all");
                return Ok(out);
            }
            ensure!(c.active(), "Coordinator only");
            if op == "handover" {
                return crate::handover::initiate(&a).await;
            }
            if op == "root" {
                let local = text(&v, "local")?;
                let remote = text(&v, "remote")?;
                validate(&a, local).with_context(|| format!("Local NAS ({})", c.name))?;
                rpc(&a, json!({"op":"validate","path":remote}))
                    .await
                    .with_context(|| format!("Remote NAS ({})", c.peer.as_ref().unwrap().name))?;
                let hours = v["hours"].as_u64().context("Missing interval")?;
                ensure!((1..=87600).contains(&hours), "Invalid interval");
                let mut paths = [PathBuf::from(local), PathBuf::from(remote)];
                if c.side == 1 {
                    paths.swap(0, 1)
                }
                let mut id = uid();
                if let Some(existing) = v["id"].as_str() {
                    let r = c.root(existing)?;
                    ensure!(!r.paused, "Restart this folder before editing its mapping");
                    if r.paths == paths {
                        id = r.id.clone();
                        if hours != r.hours {
                            put(
                                &a.db()?,
                                &format!("next:{id}"),
                                &(now() + hours as i64 * 3600).to_string(),
                            )?;
                        }
                    }
                    c.roots.retain(|r| r.id != existing);
                }
                for r in &c.roots {
                    for (path, existing) in paths.iter().zip(&r.paths) {
                        ensure!(
                            !path.starts_with(existing) && !existing.starts_with(path),
                            "Overlapping mapping"
                        )
                    }
                }
                if let Some(old) = v["id"].as_str().filter(|s| *s != id) {
                    let mut db = a.db()?;
                    let tx = db.transaction()?;
                    tx.execute("DELETE FROM jobs WHERE root=?", [old])?;
                    tx.execute("DELETE FROM completed_files WHERE root=?", [old])?;
                    tx.commit()?;
                }
                c.roots.push(Root {
                    id,
                    paths,
                    hours,
                    paused: false,
                });
                a.save(&c)?;
            } else {
                let r = c.root(text(&v, "root")?)?;
                ensure!(!r.paused, "Restart this folder before changing its queues");
                let db = a.db()?;
                match op {
                    "scan" | "verify" => {
                        enqueue(&db, &r.id, "folders", "", &json!(op == "verify"))?
                    }
                    "restart" | "remove" => {
                        let q = text(&v, "queue")?;
                        ensure!(
                            QUEUES[..4].contains(&q),
                            "Use conflict resolution for manual work"
                        );
                        if op == "remove" {
                            db.execute("DELETE FROM jobs WHERE root=? AND kind=?", (&r.id, q))?;
                            db.execute("DELETE FROM marks WHERE root=?", [&r.id])?;
                        } else {
                            db.execute(
                                "UPDATE jobs SET status='ready',error='' WHERE root=? AND kind=?",
                                (&r.id, q),
                            )?;
                        }
                    }
                    _ => anyhow::bail!("Invalid action"),
                }
                a.signal(&r.id)
            }
            Ok(json!({}))
        }
        .await,
    )
}
fn snapshot(a: &App, side: usize) -> Result<Value> {
    let c = a.config()?;
    let db = a.db()?;
    let pending = get(&db, PENDING_IGNORE)?;
    let ignore: Vec<String> = match &pending {
        Some(raw) => serde_json::from_str(raw)?,
        None => c.ignore.clone(),
    };
    let mut roots = vec![];
    for r in &c.roots {
        let (x, y): (i64, i64) = db
            .query_row("SELECT a,b FROM totals WHERE root=?", [&r.id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .unwrap_or_default();
        let mut queues = vec![];
        for kind in QUEUES {
            let (pending,active,failed):(i64,i64,i64)=db.query_row("SELECT count(*),count(CASE WHEN status='running' THEN 1 END),count(CASE WHEN status='failed' THEN 1 END) FROM jobs WHERE root=? AND kind=?",(&r.id,kind),|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            let done: i64 = db
                .query_row(
                    "SELECT done FROM history WHERE root=? AND kind=?",
                    (&r.id, kind),
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            queues.push(json!({"name":kind,"total":pending+done,"done":done,"active":active,"failed":failed}));
        }
        let counts = [x, y];
        let (done, syncing) = file_counts(&db, &r.id)?;
        roots.push(json!({
            "id":r.id,"paused":r.paused,"local":r.paths[side],"remote":r.paths[1-side],
            "hours":r.hours,"files":counts[side],"remoteFiles":counts[1-side],
            "total":done+syncing,"done":done,"syncing":syncing,
            "conflicts":queues[4]["total"],"queues":queues
        }));
    }
    let peer = c.peer.as_ref().map(|p| p.name.as_str()).unwrap_or("");
    let address = if side == c.side {
        &c.address
    } else {
        &c.peer.as_ref().unwrap().address
    };
    let port = if side == c.side {
        c.port
    } else {
        network::address(address)?.1
    };
    Ok(
        json!({"name":if side==c.side{&c.name}else{peer},"peer":if side==c.side{peer}else{&c.name},"address":address,"online":a.connected(),"paired":c.peer.is_some(),"coordinator":side==c.leader,"port":port,"ignore":ignore,"ignorePending":pending.is_some(),"roots":roots}),
    )
}
#[derive(Serialize, Deserialize, Clone, Default)]
struct View {
    #[serde(default)]
    root: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    queue: String,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}
fn items(a: &App, side: usize, q: View) -> Result<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 1000);
    let root =
        if q.root.is_empty() && !matches!(q.scope.as_str(), "home" | "settings" | "conflicts") {
            q.scope
        } else {
            q.root
        };
    if q.queue == "trash" {
        let c = a.config()?;
        let mut all = vec![];
        for r in &c.roots {
            if root.is_empty() || r.id == root {
                for mut item in files::trash(&r.paths[c.side])? {
                    item["root"] = json!(r.id);
                    all.push(item)
                }
            }
        }
        return Ok(
            json!({"total":all.len(),"items":all.into_iter().skip(q.offset).take(limit).collect::<Vec<_>>()}),
        );
    }
    let mut connection = a.db()?;
    let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let received = a.counts.lock().unwrap().received.clone();
    let total: i64 = db.query_row(
        "SELECT count(*) FROM jobs WHERE kind=?1 AND (?2='' OR root=?2)",
        (&q.queue, &root),
        |r| r.get(0),
    )?;
    let mut stmt=db.prepare("SELECT id,root,path,body,bytes,status,error FROM jobs WHERE kind=?1 AND (?2='' OR root=?2) ORDER BY seq LIMIT ?3 OFFSET ?4")?;
    let mut rows = stmt.query(params![q.queue, root, limit, q.offset])?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let b: Value = serde_json::from_str(&r.get::<_, String>(3)?)?;
        let source = b["source"].as_u64().unwrap_or(0) as usize;
        let id: String = r.get(0)?;
        let count = a.counts.lock().unwrap().counts(&id);
        let bytes = r
            .get::<_, u64>(4)?
            .max(received.get(&id).copied().unwrap_or_default());
        out.push(
            json!({"id":id,"root":r.get::<_,String>(1)?,"path":r.get::<_,String>(2)?,
            "action":b["action"],"size":b["versions"][source]["size"].as_u64().unwrap_or(0),
            "sourceLocal":b["source"].as_u64().map(|s| s == side as u64),
            "bytes":bytes,"filesDone":count.done,"filesTotal":count.total,
            "status":r.get::<_,String>(5)?,"error":r.get::<_,String>(6)?,
            "local":b["versions"][side],"remote":b["versions"][1-side]}),
        )
    }
    let mut list = json!({"total":total,"items":out});
    if q.queue == "sync" && !root.is_empty() {
        let (completed, queued, staged): (u64, u64, u64) = db
            .query_row(
                "SELECT completed,queued,staged FROM sync_bytes WHERE root=?",
                [&root],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .unwrap_or_default();
        let mut active = db.prepare(
            "SELECT id,bytes FROM jobs WHERE kind='sync' AND status='running' AND root=?",
        )?;
        let mut jobs = active.query([&root])?;
        let mut buffered = 0;
        while let Some(job) = jobs.next()? {
            let id: String = job.get(0)?;
            let saved: u64 = job.get(1)?;
            if let Some(received) = received.get(&id) {
                buffered += received.saturating_sub(saved);
            }
        }
        let (rate, _) = a
            .counts
            .lock()
            .unwrap()
            .rate(&root, std::time::Instant::now());
        list["transfer"] = json!({"done":completed+staged+buffered,"total":completed+queued,"bytesPerSecond":rate});
    }
    Ok(list)
}
async fn state(State(a): State<App>, h: HeaderMap) -> Response {
    response(
        async {
            session(&a, bearer(&h))?;
            let c = a.config()?;
            if c.side != c.leader && a.connected() {
                rpc(&a, json!({"op":"state"})).await
            } else {
                snapshot(&a, c.side)
            }
        }
        .await,
    )
}
async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<View>) -> Response {
    response(
        async {
            session(&a, bearer(&h))?;
            let c = a.config()?;
            if c.side != c.leader && q.queue != "trash" {
                rpc(&a, json!({"op":"list","query":q})).await
            } else {
                items(&a, c.side, q)
            }
        }
        .await,
    )
}
async fn media(a: &App, c: &Config, v: &Value) -> Result<Vec<u8>> {
    let root = &c.root(text(v, "root")?)?.paths[c.side];
    let path = text(v, "path")?;
    allowed(a, root, &volumes()?)?;
    thumbnail::generate(root.clone(), path.into()).await
}
async fn preview(State(a): State<App>, h: HeaderMap, Query(mut v): Query<Value>) -> Response {
    let result: Result<_> = async {
        session(&a, bearer(&h))?;
        // A distinct operation prevents an older peer from returning original media.
        v["op"] = json!("thumbnail");
        let bytes = if v["side"] == "remote" {
            let r = rpc(&a, v).await?;
            ensure!(r["mime"] == "image/jpeg", "Invalid preview type");
            B64.decode(text(&r, "data")?)?
        } else {
            media(&a, &a.config()?, &v).await?
        };
        ensure!(
            bytes.len() <= thumbnail::MAX_BYTES
                && bytes.starts_with(&[0xff, 0xd8])
                && bytes.ends_with(&[0xff, 0xd9]),
            "Invalid thumbnail"
        );
        Ok((
            [
                ("content-type", "image/jpeg"),
                ("x-content-type-options", "nosniff"),
                ("cache-control", "private, no-store"),
            ],
            bytes,
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|e| response(Err(e)))
}
async fn socket(State(a): State<App>, Query(q): Query<View>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |mut s| async move {
        if let Ok(Some(Ok(Message::Text(t)))) =
            tokio::time::timeout(Duration::from_secs(5), s.recv()).await
        {
            if session(&a, Some(&t)).is_ok() {
                let _ = stream(&a, s, q, false).await;
            }
        }
    })
}
async fn observe(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<View>,
    ws: WebSocketUpgrade,
) -> Response {
    if !auth(&a, &h).is_ok_and(|c| c.active()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |s| async move {
        let _ = stream(&a, s, q, true).await;
    })
}
async fn stream(a: &App, mut s: WebSocket, q: View, remote: bool) -> Result<()> {
    let mut events = a.events.subscribe();
    let c = a.config()?;
    let side = if remote { 1 - c.side } else { c.side };
    if !remote && c.side != c.leader && a.connected() && q.queue != "trash" {
        let url = reqwest::Url::parse_with_params(
            "https://localhost/observe",
            &[
                ("scope", q.scope),
                ("queue", q.queue),
                ("offset", q.offset.to_string()),
                ("limit", q.limit.unwrap_or(50).to_string()),
            ],
        )?;
        let mut peer = network::socket(
            c.peer.as_ref().unwrap(),
            &format!("/observe?{}", url.query().unwrap()),
        )
        .await?;
        loop {
            tokio::select! {
                msg=peer.next()=>match msg{Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t)))=>s.send(Message::Text(t.to_string().into())).await?,Some(Err(e))=>return Err(e.into()),None=>break,_=>{}},
                _=s.recv()=>break
            }
        }
        return Ok(());
    }
    let mut subscription = progress::Subscription::new(a);
    loop {
        let expiry = if q.queue == "sync" {
            a.counts
                .lock()
                .unwrap()
                .rate(&q.scope, std::time::Instant::now())
                .1
        } else {
            None
        };
        let mut packet = json!({"state":snapshot(a,side)?});
        if !q.queue.is_empty() {
            packet["list"] = items(a, side, q.clone())?;
            if matches!(q.queue.as_str(), "folders" | "files" | "check") {
                subscription.set(&packet["list"]["items"]);
            }
        }
        s.send(Message::Text(packet.to_string().into())).await?;
        loop {
            tokio::select! {
                _=s.recv()=>return Ok(()),
                // Publish the falling edge of the rolling rate even when the transfer stalls.
                _=async {if let Some(t)=expiry {tokio::time::sleep_until(t.into()).await}}, if expiry.is_some()=>break,
                topic=events.recv()=>{
                    let topic=topic.unwrap_or_else(|_|"all".into());
                    if let Some(id)=topic.strip_prefix("count:"){
                        if subscription.ids.contains(id){break}
                        continue
                    }
                    if topic=="watch-counts"{continue}
                    if topic=="config"||topic=="online"{return Ok(())}
                    if topic=="all"||topic==q.scope||matches!(q.scope.as_str(),"home"|"conflicts"){break}
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(180)).await;
        while let Ok(topic) = events.try_recv() {
            if topic == "config" || topic == "online" {
                return Ok(());
            }
        }
    }
}
