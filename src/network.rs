use super::*;
use axum::body::Bytes;
use axum::{
    extract::ws::{Message, WebSocket},
    http::HeaderMap,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    tungstenite::{client::IntoClientRequest, Message as Wire},
    Connector,
};

const HOST: &str = "twinsync.invalid";
pub async fn tls(app: &App) -> Result<axum_server::tls_rustls::RustlsConfig> {
    let cert = app.data.join("identity.der");
    let key = app.data.join("key.der");
    if !cert.exists() && !key.exists() {
        let mut names = vec![HOST.to_owned()];
        if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
            if !name.trim().is_empty() {
                names.push(name.trim().to_owned());
            }
        }
        if let Ok(extra) = std::env::var("TWINSYNC_TLS_NAMES") {
            names.extend(
                extra
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        let pair = rcgen::generate_simple_self_signed(names)?;
        std::fs::write(&key, pair.signing_key.serialize_der())?;
        std::fs::write(&cert, pair.cert.der())?;
    }
    Ok(axum_server::tls_rustls::RustlsConfig::from_der(
        vec![std::fs::read(cert)?],
        std::fs::read(key)?,
    )
    .await?)
}
pub fn certificate(app: &App) -> Result<String> {
    Ok(B64.encode(std::fs::read(app.data.join("identity.der"))?))
}
fn setup_address(input: &str) -> Result<String> {
    let input = input.trim();
    let secure = match input.split_once("://") {
        Some((scheme, authority)) if scheme.eq_ignore_ascii_case("http") => {
            format!("https://{authority}")
        }
        _ => input.to_owned(),
    };
    address(&secure)?;
    Ok(secure)
}

pub fn address(s: &str) -> Result<(String, u16)> {
    let url = reqwest::Url::parse(s)?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Enter an HTTPS origin including port"
    );
    Ok((
        url.host_str()
            .context("Missing host")?
            .trim_matches(['[', ']'])
            .to_string(),
        url.port_or_known_default().context("Missing port")?,
    ))
}
async fn endpoint(p: &Peer) -> Result<std::net::SocketAddr> {
    let (host, port) = address(&p.address)?;
    let mut addresses = tokio::net::lookup_host((host.as_str(), port)).await?;
    addresses.find(|a| a.is_ipv4()).context("No IPv4 address")
}
async fn client(app: &App, p: &Peer) -> Result<reqwest::Client> {
    let id = format!("{}:{}", p.address, p.cert);
    if let Some((key, c)) = &*app.client.lock().unwrap() {
        if key == &id {
            return Ok(c.clone());
        }
    }
    let addr = endpoint(p).await?;
    let c = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_der(&B64.decode(&p.cert)?)?)
        .resolve(HOST, addr)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .build()?;
    *app.client.lock().unwrap() = Some((id, c.clone()));
    Ok(c)
}
pub const IO_TIMING: &str = "x-twinsync-io-us";

pub const BATCH_CHUNKS: usize = 4;

#[derive(Debug)]
pub struct BatchInterrupted;
impl std::fmt::Display for BatchInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Upload batch interrupted; retrying from durable checkpoint")
    }
}
impl std::error::Error for BatchInterrupted {}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Batch {
    pub batch: String,
    pub first: u64,
    pub count: usize,
}

struct Pending {
    root: String,
    batch: Batch,
    parts: Vec<Bytes>,
    updated: std::time::Instant,
}

#[derive(Default)]
pub struct Uploads(std::collections::HashMap<String, Pending>);

impl Uploads {
    pub fn discard_root(&mut self, root: &str) {
        self.0.retain(|_, pending| pending.root != root);
    }

    pub fn reset(&mut self, id: &str) {
        self.0.remove(id);
    }

    // Only the request completing the group writes the ordered prefix to disk.
    pub fn receive(
        &mut self,
        root: &str,
        id: &str,
        batch: Batch,
        offset: u64,
        data: Bytes,
    ) -> Result<Option<Vec<Bytes>>> {
        uuid::Uuid::parse_str(id)?;
        uuid::Uuid::parse_str(&batch.batch)?;
        let delta = offset
            .checked_sub(batch.first)
            .context("Invalid batch offset")?;
        let index = delta / engine::CHUNK as u64;
        ensure!(
            (2..=BATCH_CHUNKS).contains(&batch.count)
                && delta.is_multiple_of(engine::CHUNK as u64)
                && index < batch.count as u64
                && !data.is_empty()
                && data.len() <= engine::CHUNK
                && (index + 1 == batch.count as u64 || data.len() == engine::CHUNK),
            "Invalid batch chunk"
        );
        self.0
            .retain(|_, p| p.updated.elapsed() < Duration::from_secs(600));
        ensure!(
            self.0.len() < 10 || self.0.contains_key(id),
            BatchInterrupted
        );
        let pending = self.0.entry(id.to_owned()).or_insert_with(|| Pending {
            root: root.to_owned(),
            parts: vec![Bytes::new(); batch.count],
            batch: batch.clone(),
            updated: std::time::Instant::now(),
        });
        ensure!(
            pending.root == root && pending.batch == batch,
            BatchInterrupted
        );
        let part = &mut pending.parts[index as usize];
        ensure!(part.is_empty(), "Duplicate batch chunk");
        *part = data;
        pending.updated = std::time::Instant::now();
        if pending.parts.iter().any(Bytes::is_empty) {
            return Ok(None);
        }
        Ok(self.0.remove(id).map(|p| p.parts))
    }
}

pub struct ChunkResponse {
    pub data: Bytes,
    pub io: Option<(Duration, Duration)>,
    pub durable: bool,
}

pub async fn chunk(
    app: &App,
    root: &str,
    id: &str,
    offset: u64,
    entry: Option<&Entry>,
    bytes: Option<Bytes>,
    batch: Option<&Batch>,
) -> Result<ChunkResponse> {
    let c = app.config()?;
    let p = c.peer.as_ref().context("Not paired")?;
    let port = address(&p.address)?.1;
    let mut req = client(app, p)
        .await?
        .post(format!("https://{HOST}:{port}/chunk"))
        .bearer_auth(&p.key)
        .query(&[("root", root), ("id", id)])
        .query(&[("offset", offset), ("epoch", c.epoch)]);
    if let Some(data) = bytes {
        if let Some(batch) = batch {
            req = req.query(batch);
        }
        req = req.body(data)
    } else {
        req = req.json(entry.context("No file requested")?)
    }
    let r = req.send().await?;
    ensure!(
        r.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE,
        BatchInterrupted
    );
    ensure!(r.status() != reqwest::StatusCode::CONFLICT, FolderPaused);
    ensure!(
        r.status().is_success(),
        "Chunk rejected: {}",
        r.text().await?
    );
    // Older peers omit timing. Diagnostics must never invalidate a chunk.
    let timing = r.headers().get(IO_TIMING).and_then(|value| {
        let (io, flush) = value.to_str().ok()?.split_once(',')?;
        let io = Duration::from_micros(io.parse().ok()?);
        let flush = Duration::from_micros(flush.parse().ok()?);
        Some((io.checked_sub(flush)?, flush))
    });
    let durable = r.status() == reqwest::StatusCode::OK;
    Ok(ChunkResponse {
        data: r.bytes().await?,
        io: timing,
        durable,
    })
}
pub fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}
pub fn auth(app: &App, h: &HeaderMap) -> Result<Config> {
    let c = app.config()?;
    let p = c.peer.as_ref().context("Not paired")?;
    ensure!(bearer(h) == Some(&p.key), "Invalid peer credential");
    Ok(c)
}
pub async fn post(app: &App, p: &Peer, path: &str, v: &Value) -> Result<Value> {
    let port = address(&p.address)?.1;
    let r = client(app, p)
        .await?
        .post(format!("https://{HOST}:{port}/{path}"))
        .bearer_auth(&p.key)
        .json(v)
        .send()
        .await?;
    ensure!(r.status() != reqwest::StatusCode::CONFLICT, FolderPaused);
    let ok = r.status().is_success();
    let val = r.json::<Value>().await?;
    ensure!(ok, "Peer: {}", val["error"]);
    Ok(val)
}
pub async fn rpc(app: &App, mut v: Value) -> Result<Value> {
    let c = app.config()?;
    v["epoch"] = json!(c.epoch);
    post(app, c.peer.as_ref().context("Not paired")?, "peer", &v).await
}
pub fn setup(app: &App, c: &mut Config, v: &Value) -> Result<Value> {
    ensure!(c.peer.is_none(), "Already paired");
    c.name = text(v, "name")?.trim().to_string();
    ensure!(!c.name.is_empty() && c.name.len() <= 100, "Invalid name");
    c.address = setup_address(text(v, "address")?)?;
    c.port = address(&c.address)?.1;
    ensure!(
        c.port >= 1024 && v["port"].as_u64() == Some(c.port as u64),
        "Port must match address and be >=1024"
    );
    let secret = uid();
    put(
        &app.db()?,
        "invite",
        &json!([secret, now() + 600]).to_string(),
    )?;
    app.save(c)?;
    Ok(json!({"token":format!("{}.{}",certificate(app)?,secret)}))
}
pub async fn pair(app: &App, c: &mut Config, v: &Value) -> Result<Value> {
    ensure!(
        c.peer.is_none() && !c.name.is_empty(),
        "Complete setup on both devices first"
    );
    let (cert, secret) = text(v, "token")?.split_once('.').context("Invalid token")?;
    ensure!(cert != certificate(app)?, "Cannot pair with self");
    let mut p = Peer {
        name: String::new(),
        address: setup_address(text(v, "address")?)?,
        cert: cert.into(),
        key: secret.into(),
    };
    let leader = if v["coordinator"].as_bool().context("Select coordinator")? {
        0
    } else {
        1
    };
    let me = Peer {
        name: c.name.clone(),
        address: c.address.clone(),
        cert: certificate(app)?,
        key: uid(),
    };
    let r = post(app, &p, "pair", &json!({"peer":me,"leader":leader})).await?;
    p.name = text(&r, "name")?.into();
    p.key = me.key;
    c.peer = Some(p);
    c.side = 0;
    c.leader = leader;
    c.epoch = 1;
    app.save(c)?;
    Ok(json!({}))
}
pub async fn accept(app: &App, h: &HeaderMap, v: Value) -> Result<Value> {
    let _guard = app.gate.write().await;
    let mut c = app.config()?;
    let db = app.db()?;
    let invite: Value = serde_json::from_str(&get(&db, "invite")?.context("No invite")?)?;
    ensure!(
        c.peer.is_none()
            && bearer(h).is_some()
            && bearer(h) == invite[0].as_str()
            && invite[1].as_i64().unwrap_or(0) > now(),
        "Invalid or expired invite"
    );
    let p: Peer = serde_json::from_value(v["peer"].clone())?;
    address(&p.address)?;
    c.peer = Some(p);
    c.side = 1;
    c.leader = if v["leader"] == 1 { 1 } else { 0 };
    c.epoch = 1;
    app.save(&c)?;
    db.execute("DELETE FROM settings WHERE key='invite'", [])?;
    Ok(json!({"name":c.name}))
}
pub async fn socket(
    p: &Peer,
    path: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    let addr = endpoint(p).await?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(B64.decode(&p.cert)?.into())?;
    let cfg = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::CryptoProvider::get_default()
            .context("TLS provider unavailable")?
            .clone(),
    )
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut req = format!("wss://{HOST}:{}{}", addr.port(), path).into_client_request()?;
    req.headers_mut()
        .insert("authorization", format!("Bearer {}", p.key).parse()?);
    Ok(tokio_tungstenite::client_async_tls_with_config(
        req,
        tokio::net::TcpStream::connect(addr).await?,
        None,
        Some(Connector::Rustls(Arc::new(cfg))),
    )
    .await?
    .0)
}
fn online(app: &App, value: bool) {
    app.online
        .store(value, std::sync::atomic::Ordering::Release);
    app.signal("online");
}
#[derive(Serialize, Deserialize)]
enum ScanEvent {
    Watch(std::collections::BTreeSet<String>),
    Counts(std::collections::HashMap<String, progress::Count>),
}

pub async fn incoming(app: App, mut ws: WebSocket) -> Result<()> {
    let c = app.config()?;
    ensure!(c.leader == c.side, "Not coordinator");
    let mut events = app.events.subscribe();
    let mut ready = false;
    let mut watched = app.counts.lock().unwrap().watched();
    if !watched.is_empty() {
        ws.send(Message::Text(
            json!(ScanEvent::Watch(watched.clone())).to_string().into(),
        ))
        .await?;
    }
    loop {
        tokio::select! {
            msg=ws.recv()=>match msg{
                Some(Ok(Message::Text(t))) if t=="dirty"=>{if !ready{online(&app,true);ready=true;}app.signal("pull")},
                Some(Ok(Message::Text(t)))=>{
                    if let Ok(ScanEvent::Counts(counts))=serde_json::from_str(&t){
                        for (id,count) in counts{
                            if watched.contains(&id){progress::update(&app,&id,1-c.side,count)}
                        }
                    }
                },
                None|Some(Err(_))|Some(Ok(Message::Close(_)))=>break,
                _=>{}
            },
            event=events.recv()=>match event.as_deref(){
                Ok("config"|"reconnect")|Err(_)=>break,
                Ok("watch-counts")=>{
                    watched=app.counts.lock().unwrap().watched();
                    if ws.send(Message::Text(json!(ScanEvent::Watch(watched.clone())).to_string().into())).await.is_err(){break}
                }
                _=>{}
            },
            _=tokio::time::sleep(Duration::from_secs(25))=>if ws.send(Message::Ping(vec![].into())).await.is_err(){break}
        }
    }
    if ready {
        online(&app, false)
    }
    Ok(())
}
async fn follow(app: &App, p: &Peer) -> Result<()> {
    let mut events = app.events.subscribe();
    let mut ws = socket(p, "/control").await?;
    let shared = rpc(app, json!({"op":"settings"})).await?;
    {
        let _g = app.gate.write().await;
        let mut c = app.config()?;
        if c.side == c.leader {
            return Ok(());
        }
        if serde_json::to_value(&c.roots)? != shared["roots"] || json!(c.ignore) != shared["ignore"]
        {
            c.roots = serde_json::from_value(shared["roots"].clone())?;
            c.ignore = serde_json::from_value(shared["ignore"].clone())?;
            app.save(&c)?;
            events = app.events.subscribe();
        }
    }
    // Reconcile events missed while this service was stopped or disconnected.
    for root in &app.config()?.roots {
        app.db()?.execute(
            "INSERT OR REPLACE INTO dirty(root,path) VALUES(?,'/')",
            [&root.id],
        )?;
    }
    online(app, true);
    ws.send(Wire::Text("dirty".into())).await?;
    let side = app.config()?.side;
    let mut watched = std::collections::BTreeSet::new();
    loop {
        tokio::select! {
            msg=ws.next()=>match msg {
                None|Some(Ok(Wire::Close(_)))=>break,
                Some(Err(e))=>return Err(e.into()),
                Some(Ok(Wire::Text(text)))=>{
                    if let Ok(ScanEvent::Watch(ids))=serde_json::from_str(&text){watched=ids}else{continue}
                }
                _=>continue
            },
            event=events.recv()=>match event.as_deref(){
                Ok("dirty")|Err(_)=>{ws.send(Wire::Text("dirty".into())).await?;continue},
                Ok("config")=>break,
                Ok(topic) if topic.strip_prefix("count:").is_some_and(|id|watched.contains(id))=>{},
                _=>continue
            },
            _=tokio::time::sleep(Duration::from_secs(20))=>ws.send(Wire::Ping(vec![].into())).await?
        }
        let counts = progress::local_counts(app, side, &watched);
        if !counts.is_empty() {
            ws.send(Wire::Text(
                json!(ScanEvent::Counts(counts)).to_string().into(),
            ))
            .await?;
        }
    }
    Ok(())
}
pub fn start(app: App) {
    tokio::spawn(async move {
        let mut events = app.events.subscribe();
        loop {
            let c = app.config().unwrap();
            if let Some(p) = c.peer.filter(|_| c.side != c.leader) {
                if let Err(e) = follow(&app, &p).await {
                    warn!("Coordinator connection: {e:#}")
                }
                *app.client.lock().unwrap() = None;
                online(&app, false);
                tokio::time::sleep(Duration::from_secs(3)).await;
            } else {
                let _ = events.recv().await;
            }
        }
    });
}
