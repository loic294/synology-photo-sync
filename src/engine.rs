use super::*;
use futures_util::{stream, StreamExt};
use network::rpc;
use notify::{RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use tokio::sync::{Semaphore, SemaphorePermit};

pub const CHUNK: usize = 4 * 1024 * 1024;
const PARALLELISM: usize = 5;
fn path_for<'a>(c: &'a Config, v: &Value) -> Result<&'a Path> {
    let p = &c.root(text(v, "root")?)?.paths[c.side];
    ensure!(
        p.is_dir() && p.canonicalize()? == *p,
        "Root unavailable or changed"
    );
    Ok(p)
}
pub fn local(app: &App, c: &Config, v: &Value) -> Result<Value> {
    let op = text(v, "op")?;
    let mut db = app.db()?;
    match op {
        "dirty" => {
            let mut q = db.prepare("SELECT seq,root,path FROM dirty WHERE root NOT IN (SELECT id FROM paused_roots) ORDER BY seq LIMIT 1000")?;
            let rows = q
                .query_map([], |r| {
                    Ok(json!([
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?
                    ]))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(Value::Array(rows));
        }
        "ack" => {
            if let Some(ids) = v["ids"].as_array() {
                ensure!(ids.len() <= 1000, "Too many acknowledgments");
                db.execute(
                    "DELETE FROM dirty WHERE seq IN (SELECT value FROM json_each(?))",
                    [v["ids"].to_string()],
                )?;
            } else {
                db.execute(
                    "DELETE FROM dirty WHERE seq<=? AND root NOT IN (SELECT id FROM paused_roots)",
                    [v["seq"].as_i64().context("Missing seq")?],
                )?;
            }
            return Ok(Value::Null);
        }
        "page" => {
            let raw: String = db.query_row(
                "SELECT body FROM pages WHERE id=? AND n=?",
                (text(v, "id")?, v["n"].as_i64()),
                |r| r.get(0),
            )?;
            return Ok(serde_json::from_str(&raw)?);
        }
        "release" => {
            db.execute("DELETE FROM pages WHERE id=?", [text(v, "id")?])?;
            return Ok(Value::Null);
        }
        "browse" => return api::browse(app, text(v, "path")?),
        _ => {}
    }
    let root = path_for(c, v)?;
    let id = text(v, "root")?;
    if !matches!(op, "trash" | "restore" | "purge") {
        app.checkpoint(id)?;
    }
    if op == "absent" {
        files::absent(root, text(v, "path")?)?;
        return Ok(Value::Null);
    }
    if op == "verify_move" {
        files::verify_move(
            root,
            &serde_json::from_value(v["old"].clone())?,
            text(v, "to")?,
        )?;
        return Ok(Value::Null);
    }
    if op == "scan" || op == "folders" {
        let job = v["job"].as_str().unwrap_or("untracked");
        let started = std::time::Instant::now();
        let mut last_log = started;
        let top_level = v["path"] == "";
        if top_level {
            info!(root = id, job, op, "Root scan started");
        }
        let mut counter = v["job"]
            .as_str()
            .map(|job| progress::Counter::new(app, job, c.side));
        let mut files = 0;
        let mut report = |done, total| {
            files = done;
            if last_log.elapsed() >= Duration::from_secs(30) {
                info!(root = id, job, op, done, ?total, "Scan in progress");
                last_log = std::time::Instant::now();
            }
            if let Some(counter) = &mut counter {
                counter.report(done, total)
            }
        };
        let mut entries = if op == "folders" {
            index::folders_until_pause(root, &c.ignore, &|| app.checkpoint(id), &mut report)?
                .into_iter()
                .map(Value::String)
                .collect::<Vec<_>>()
        } else {
            index::scan_until_pause(
                &mut db,
                id,
                root,
                text(v, "path")?,
                &c.ignore,
                v["verify"] == true,
                &mut |done, total| {
                    app.checkpoint(id)?;
                    report(done, Some(total));
                    Ok(())
                },
            )?
            .iter()
            .map(|e| json!(e))
            .collect()
        };
        entries.sort_unstable_by(|a, b| {
            a["path"]
                .as_str()
                .or(a.as_str())
                .cmp(&b["path"].as_str().or(b.as_str()))
        });
        let mut hash = blake3::Hasher::new();
        for entry in &entries {
            app.checkpoint(id)?;
            hash.update(&serde_json::to_vec(entry)?);
        }
        let digest = hash.finalize().to_hex().to_string();
        if top_level || started.elapsed() >= Duration::from_secs(30) {
            info!(
                root = id,
                job,
                op,
                files,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Scan completed"
            );
        }
        if v["digest"] == digest {
            return Ok(json!({"same":true,"files":files}));
        }
        let key = uid();
        let tx = db.transaction()?;
        for (n, page) in entries.chunks(1000).enumerate() {
            tx.execute(
                "INSERT INTO pages VALUES(?,?,?,?)",
                params![key, n, serde_json::to_string(page)?, now()],
            )?;
        }
        tx.commit()?;
        return Ok(
            json!({"id":key,"count":entries.len().div_ceil(1000),"digest":digest,"files":files}),
        );
    }
    if op == "trash" {
        return Ok(Value::Array(files::trash(root)?));
    }
    let job = text(v, "id")?;
    uuid::Uuid::parse_str(job)?;
    match op {
        "resume" => {
            let offset = if db
                .prepare("SELECT 1 FROM receipts WHERE id=?")?
                .exists([job])?
            {
                v["size"].clone()
            } else {
                json!(files::resume(root, job, v["checkpoint"].as_u64())?)
            };
            if v["batch"] == true {
                app.uploads.lock().unwrap().reset(job);
                return Ok(json!({"offset":offset, "batch":network::BATCH_CHUNKS}));
            }
            return Ok(offset);
        }
        "restore" => {
            files::restore(root, job)?;
            return Ok(Value::Null);
        }
        "purge" => {
            files::purge(root, job)?;
            return Ok(Value::Null);
        }
        _ => {}
    }
    if let Some(raw) = db
        .query_row("SELECT result FROM receipts WHERE id=?", [job], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        return Ok(serde_json::from_str(&raw)?);
    }
    let old: Option<Entry> = serde_json::from_value(v["old"].clone())?;
    let result = match op {
        "commit" => {
            let entry: Entry = serde_json::from_value(v["entry"].clone())?;
            let hash = files::commit(root, job, &entry, old.as_ref()).with_context(|| {
                if old.is_some() {
                    "Replace destination file"
                } else {
                    "Install new destination"
                }
            })?;
            ensure!(entry.hash == hash, "Destination hash mismatch");
            index::remember(&db, id, root, &entry).context("Record installed file metadata")?;
            json!(hash)
        }
        "delete" => {
            files::delete(root, job, old.as_ref().context("Missing original")?)?;
            json!("deleted")
        }
        "move" => {
            let original = old.as_ref().context("Missing original")?;
            files::rename(root, original, text(v, "to")?)?;
            json!(original.hash)
        }
        _ => anyhow::bail!("Invalid operation"),
    };
    db.execute(
        "INSERT OR REPLACE INTO receipts VALUES(?,?)",
        (job, result.to_string()),
    )
    .context("Save operation receipt")?;
    if old.is_some() && matches!(op, "commit" | "delete") {
        if let Err(e) = files::recycle(root, job) {
            warn!(job, "DSM bin unavailable, check private recovery: {e:#}")
        }
    }
    Ok(result)
}
pub async fn call(app: &App, side: usize, v: Value) -> Result<Value> {
    let c = app.config()?;
    if side != c.side {
        return rpc(app, v).await;
    }
    let a = app.clone();
    tokio::task::spawn_blocking(move || local(&a, &c, &v)).await?
}
async fn manifest(
    app: &App,
    j: &Job,
    side: usize,
    folders: bool,
) -> Result<Option<(String, Vec<Value>)>> {
    let key = if folders { "/" } else { &j.path };
    let digest: Option<String> = app
        .db()?
        .query_row(
            "SELECT digest FROM marks WHERE root=? AND path=? AND side=?",
            params![j.root, key, side],
            |r| r.get(0),
        )
        .optional()?;
    let meta=call(app,side,json!({"op":if folders{"folders"}else{"scan"},"job":j.id,"root":j.root,"path":j.path,"verify":j.body,"digest":digest})).await?;
    if let Some(done) = meta["files"].as_u64() {
        progress::update(
            app,
            &j.id,
            side,
            progress::Count {
                done,
                total: Some(done),
            },
        );
    }
    if meta["same"] == true {
        return Ok(None);
    }
    let mut entries = vec![];
    for n in 0..meta["count"].as_u64().context("Missing count")? {
        app.checkpoint(&j.root)?;
        let page = call(app, side, json!({"op":"page","id":meta["id"],"n":n})).await?;
        entries.extend(page.as_array().context("Invalid manifest")?.iter().cloned());
    }
    call(app, side, json!({"op":"release","id":meta["id"]})).await?;
    Ok(Some((text(&meta, "digest")?.to_string(), entries)))
}
async fn discover(app: &App, j: &Job) -> Result<()> {
    let (a, b) = tokio::try_join!(manifest(app, j, 0, true), manifest(app, j, 1, true))?;
    app.checkpoint(&j.root)?;
    let mut dirs = BTreeMap::<String, u8>::new();
    let mut db = app.db()?;
    let tx = db.transaction()?;
    for (side, m) in [a, b].into_iter().enumerate() {
        let key = format!("dir:list:{}:{side}", j.root);
        let names = if let Some((digest, names)) = m {
            put(&tx, &key, &serde_json::to_string(&names)?)?;
            tx.execute(
                "INSERT OR REPLACE INTO marks VALUES(?,'/',?,?)",
                params![j.root, side, digest],
            )?;
            names
        } else {
            serde_json::from_str(&get(&tx, &key)?.context("Missing directory cache")?)?
        };
        for p in names {
            *dirs
                .entry(p.as_str().context("Invalid directory")?.to_owned())
                .or_default() |= 1 << side;
        }
    }
    ensure!(dirs.get("") == Some(&3), "Both root folders must exist");
    // Missing directories are explicit empty manifests, never inferred from a scan failure.
    let mut q = tx.prepare("SELECT DISTINCT parent FROM pairs WHERE root=?")?;
    for p in q.query_map([&j.root], |r| r.get::<_, String>(0))? {
        dirs.entry(p?).or_default();
    }
    drop(q);
    for (path, mask) in dirs {
        put(&tx, &format!("dir:{}:{path}", j.root), &mask.to_string())?;
        if mask != 3
            && !tx
                .prepare("SELECT 1 FROM pairs WHERE root=? AND path=? AND base IS NOT NULL")?
                .exists((&j.root, &path))?
        {
            // A new subtree cannot transfer children until its parent has been acknowledged.
            continue;
        }
        enqueue(&tx, &j.root, "files", &path, &j.body)?;
    }
    tx.commit()?;
    Ok(())
}
async fn scan(app: &App, j: &Job) -> Result<()> {
    let generation = format!("dir:generation:{}:{}", j.root, j.path);
    let before = get(&app.db()?, &generation)?;
    let mask: u8 = get(&app.db()?, &format!("dir:{}:{}", j.root, j.path))?
        .context("Directory not discovered")?
        .parse()?;
    let fetch = |side: usize| async move {
        if mask & (1 << side) == 0 {
            progress::update(
                app,
                &j.id,
                side,
                progress::Count {
                    done: 0,
                    total: Some(0),
                },
            );
            Ok(Some(("absent".to_string(), vec![])))
        } else {
            manifest(app, j, side, false).await
        }
    };
    let (a, b) = tokio::try_join!(fetch(0), fetch(1))?;
    app.checkpoint(&j.root)?;
    let mut db = app.db()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if get(&tx, &generation)? != before
        || get(&tx, &format!("dir:{}:{}", j.root, j.path))?.as_deref() != Some(&mask.to_string())
    {
        enqueue(&tx, &j.root, "files", &j.path, &j.body)?;
        tx.commit()?;
        return Ok(());
    }
    if a.is_none() && b.is_none() {
        // Both manifests were confirmed unchanged. Reuse the last comparison,
        // including after a scheduled reset, without requesting either list again.
        tx.execute(
            "INSERT OR IGNORE INTO completed_files(root,path,size)
             SELECT p.root,p.path,json_extract(p.a,'$.size') FROM pairs p
             WHERE p.root=? AND p.parent=? AND p.a=p.base AND p.b IS NOT NULL
               AND json_extract(p.a,'$.dir')=0
               AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.root=p.root
                   AND j.path=p.path AND j.kind IN ('sync','conflicts'))
               AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.root=p.root
                   AND j.path=p.parent AND j.kind='check')",
            (&j.root, &j.path),
        )?;
        tx.commit()?;
        return Ok(());
    }
    for (side, m) in [a, b].into_iter().enumerate() {
        let Some((digest, entries)) = m else { continue };
        let col = if side == 0 { "a" } else { "b" };
        tx.execute(
            &format!("UPDATE pairs SET {col}=NULL WHERE root=? AND parent=?"),
            (&j.root, &j.path),
        )?;
        let mut stmt=tx.prepare(&format!("INSERT INTO pairs(root,path,parent,{col}) VALUES(?,?,?,?) ON CONFLICT(root,path) DO UPDATE SET {col}=excluded.{col}"))?;
        for e in entries {
            let p = text(&e, "path")?;
            ensure!(
                parent(p) == j.path && !p.is_empty(),
                "Invalid directory entry"
            );
            stmt.execute(params![j.root, p, j.path, e.to_string()])?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO marks VALUES(?,?,?,?)",
            params![j.root, j.path, side, digest],
        )?;
    }
    enqueue(&tx, &j.root, "check", &j.path, &Value::Null)?;
    tx.commit()?;
    Ok(())
}
fn same(a: Option<&Entry>, b: Option<&Entry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.path == b.path
                && a.dir == b.dir
                && (a.dir
                    || (a.hash == b.hash
                        && a.size == b.size
                        && a.created.zip(b.created).is_none_or(|(x, y)| x == y)))
        }
        _ => false,
    }
}
pub(crate) fn decide(
    a: Option<&Entry>,
    b: Option<&Entry>,
    base: Option<&Entry>,
) -> Option<&'static str> {
    if same(a, b) {
        return None;
    }
    if a.zip(b).is_some_and(|(a, b)| a.dir != b.dir) {
        return Some("conflict");
    }
    if same(b, base) {
        Some("a")
    } else if same(a, base) {
        Some("b")
    } else {
        Some("conflict")
    }
}
fn decode(raw: Option<String>) -> Result<Option<Entry>> {
    raw.map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(Into::into)
}
fn check(app: &App, j: &Job) -> Result<()> {
    let mut db = app.db()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let total: u64 = tx.query_row(
        "SELECT count(*) FROM pairs WHERE root=? AND parent=? AND
        (json_extract(a,'$.dir')=0 OR json_extract(b,'$.dir')=0 OR json_extract(base,'$.dir')=0)",
        (&j.root, &j.path),
        |row| row.get(0),
    )?;
    let mut counter = progress::Counter::new(app, &j.id, 0);
    progress::update(
        app,
        &j.id,
        1,
        progress::Count {
            done: 0,
            total: Some(0),
        },
    );
    let mut done = 0;
    counter.report(done, Some(total));
    let mut q = tx.prepare("SELECT path,a,b,base FROM pairs WHERE root=? AND parent=?")?;
    let mut rows = q.query((&j.root, &j.path))?;
    while let Some(r) = rows.next()? {
        app.checkpoint(&j.root)?;
        let path: String = r.get(0)?;
        let a = decode(r.get(1)?)?;
        let b = decode(r.get(2)?)?;
        let base = decode(r.get(3)?)?;
        let decision = decide(a.as_ref(), b.as_ref(), base.as_ref());
        if [&a, &b, &base]
            .into_iter()
            .any(|entry| entry.as_ref().is_some_and(|e| !e.dir))
        {
            done += 1;
            counter.report(done, Some(total));
        }
        if tx
            .prepare("SELECT 1 FROM jobs WHERE root=? AND path=? AND kind='sync'")?
            .exists((&j.root, &path))?
        {
            continue;
        }
        match decision {
            None => {
                if let Some(entry) = a.as_ref().filter(|entry| !entry.dir) {
                    tx.execute(
                        "INSERT INTO completed_files(root,path,size) VALUES(?,?,?)
                         ON CONFLICT(root,path) DO UPDATE SET size=excluded.size WHERE size!=excluded.size",
                        (&j.root, &path, entry.size),
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM completed_files WHERE root=? AND path=?",
                        (&j.root, &path),
                    )?;
                }
                tx.execute(
                    "UPDATE pairs SET base=a WHERE root=? AND path=?",
                    (&j.root, &path),
                )?;
                tx.execute(
                    "DELETE FROM jobs WHERE kind='conflicts' AND root=? AND path=?",
                    (&j.root, &path),
                )?;
            }
            Some(d) => {
                let mut body = json!({"versions":[a,b],"source":usize::from(d=="b")});
                if tx
                    .prepare("SELECT 1 FROM jobs WHERE root=? AND path=? AND kind='conflicts'")?
                    .exists((&j.root, &path))?
                {
                    tx.execute("UPDATE jobs SET id=?,body=? WHERE root=? AND path=? AND kind='conflicts' AND json_extract(body,'$.versions')!=json_extract(?,'$.versions')",params![uid(),body.to_string(),j.root,path,body.to_string()])?;
                    continue;
                }
                if d == "conflict" {
                    enqueue(&tx, &j.root, "conflicts", &path, &body)?;
                    continue;
                }
                let source = usize::from(d == "b");
                if base.as_ref().is_some_and(|e|e.dir) && body["versions"][source].is_null()
                    && tx.prepare("SELECT 1 FROM pairs WHERE root=? AND parent=? AND (a IS NOT NULL OR b IS NOT NULL)")?.exists((&j.root,&path))?{continue}
                body["action"] = json!(if body["versions"][source].is_null() {
                    "delete"
                } else {
                    "create"
                });
                enqueue(&tx, &j.root, "sync", &path, &body)?;
            }
        }
    }
    drop(rows);
    drop(q);
    tx.execute(
        "DELETE FROM pairs WHERE root=? AND parent=? AND a IS NULL AND b IS NULL",
        (&j.root, &j.path),
    )?;
    tx.commit()?;
    Ok(())
}
#[derive(Default)]
struct TransferTiming {
    push: bool,
    width: usize,
    batches: u64,
    copy: Duration,
    resume: Duration,
    read: Duration,
    http: Duration,
    write: Duration,
    flush: Duration,
    checkpoint: Duration,
    bytes: u64,
    chunks: u64,
    missing_peer_samples: u64,
}

async fn copy_bytes(
    app: &App,
    j: &Job,
    source: usize,
    entry: &Entry,
    timing: &mut TransferTiming,
) -> Result<()> {
    let c = app.config()?;
    timing.push = source == c.side;
    let root = &c.root(&j.root)?.paths[c.side];
    let resume = Instant::now();
    let response = call(
        app,
        1 - source,
        json!({"op":"resume","root":j.root,"id":j.id,"size":entry.size,"batch":true,"checkpoint":j.bytes}),
    )
    .await?;
    // A numeric response is a pre-batching receiver: preserve its ordered protocol.
    let start = response
        .as_u64()
        .or_else(|| response["offset"].as_u64())
        .context("Missing resume offset")?;
    timing.width = if response["batch"] == network::BATCH_CHUNKS {
        network::BATCH_CHUNKS
    } else {
        1
    };
    timing.resume = resume.elapsed();
    ensure!(start <= entry.size, "Invalid staged length");
    let mut db = app.db()?;
    if start != j.bytes {
        db.execute("UPDATE jobs SET bytes=? WHERE id=?", (start, &j.id))?;
    }
    let copy = Instant::now();
    let mut first = start;
    while first < entry.size {
        let batch_started = Instant::now();
        let end = entry
            .size
            .min(first.saturating_add((timing.width * CHUNK) as u64));
        let count = (end - first).div_ceil(CHUNK as u64) as usize;
        let batch = (source == c.side && count > 1).then(|| network::Batch {
            batch: uid(),
            first,
            count,
        });
        let batch = batch.as_ref();
        let mut chunks = stream::iter((first..end).step_by(CHUNK))
            .map(|offset| async move {
                app.checkpoint(&j.root)?;
                let (reply, read, http) = if source == c.side {
                    let path = root.clone();
                    let e = entry.clone();
                    let (bytes, elapsed) = tokio::task::spawn_blocking(move || {
                        let started = Instant::now();
                        let data = files::read(&path, &e, offset, CHUNK);
                        (data, started.elapsed())
                    })
                    .await?;
                    let data = bytes?;
                    app.checkpoint(&j.root)?;
                    let started = Instant::now();
                    let reply =
                        network::chunk(app, &j.root, &j.id, offset, None, Some(data.into()), batch)
                            .await?;
                    (reply, Some(elapsed), started.elapsed())
                } else {
                    let started = Instant::now();
                    let reply =
                        network::chunk(app, &j.root, &j.id, offset, Some(entry), None, None)
                            .await?;
                    ensure!(
                        reply.data.len() as u64 == (entry.size - offset).min(CHUNK as u64),
                        "Incomplete source chunk"
                    );
                    let read = reply.io.map(|(read, _)| read);
                    (reply, read, started.elapsed())
                };
                Ok::<_, anyhow::Error>((offset, reply, read, http))
            })
            .buffer_unordered(count);
        let mut parts = vec![axum::body::Bytes::new(); count];
        let mut durable = 0;
        while let Some(chunk) = chunks.next().await {
            let (offset, reply, read, http) = chunk?;
            timing.read = timing.read.saturating_add(read.unwrap_or_default());
            timing.http += http;
            if timing.push {
                durable += usize::from(reply.durable);
                if let Some((write, flush)) = reply.io {
                    timing.write = timing.write.saturating_add(write);
                    timing.flush = timing.flush.saturating_add(flush);
                }
            } else {
                parts[((offset - first) / CHUNK as u64) as usize] = reply.data;
            }
            timing.missing_peer_samples += u64::from(reply.io.is_none());
            let length = (entry.size - offset).min(CHUNK as u64);
            timing.bytes += length;
            timing.chunks += 1;
            {
                let mut progress = app.counts.lock().unwrap();
                progress.received.insert(j.id.clone(), start + timing.bytes);
                progress.record_transfer(&j.root, length, Instant::now());
            }
            app.progress(&j.root);
        }
        if timing.push {
            ensure!(durable != 0, network::BatchInterrupted);
            ensure!(durable == 1, "Duplicate durable batch receipt");
        } else {
            app.checkpoint(&j.root)?;
            let path = root.clone();
            let id = j.id.clone();
            let (write, flush) = tokio::task::spawn_blocking(move || -> Result<_> {
                let started = Instant::now();
                let flush = files::append_batch(&path, &id, first, &parts)?;
                Ok((started.elapsed() - flush, flush))
            })
            .await??;
            timing.write += write;
            timing.flush += flush;
        }
        let checkpoint = Instant::now();
        let id = j.id.clone();
        db = tokio::task::spawn_blocking(move || -> Result<_> {
            db.execute("UPDATE jobs SET bytes=? WHERE id=?", (end, id))?;
            Ok(db)
        })
        .await??;
        timing.checkpoint += checkpoint.elapsed();
        timing.batches += 1;
        app.counts
            .lock()
            .unwrap()
            .checkpoint(&j.root, batch_started, end - first, count);
        first = end;
    }
    timing.copy = copy.elapsed();
    Ok(())
}
async fn transfer(
    app: &App,
    j: &Job,
    send: SemaphorePermit<'_>,
    confirmations: &Semaphore,
) -> Result<()> {
    app.checkpoint(&j.root)?;
    let source = j.body["source"].as_u64().context("Missing source")? as usize;
    let dest = 1 - source;
    let mut versions: [Option<Entry>; 2] = serde_json::from_value(j.body["versions"].clone())?;
    let mut old = versions[dest].clone();
    if j.body["action"] == "both" {
        call(
            app,
            dest,
            json!({"op":"move","id":j.body["moveId"],"root":j.root,"old":old,"to":j.body["to"]}),
        )
        .await?;
        old = None;
    }
    let mut cmd = json!({"id":j.id,"root":j.root,"old":old});
    if j.body["action"] == "move" {
        call(
            app,
            source,
            json!({"op":"verify_move","root":j.root,"old":old,"to":j.body["to"]}),
        )
        .await?;
        cmd["op"] = json!("move");
        cmd["to"] = j.body["to"].clone();
        call(app, dest, cmd).await?;
    } else if let Some(entry) = &versions[source] {
        let started = Instant::now();
        let mut timing = TransferTiming::default();
        let mut wait = Duration::ZERO;
        let _confirmation;
        if !entry.dir {
            let copied = copy_bytes(app, j, source, entry, &mut timing).await;
            app.counts.lock().unwrap().received.remove(&j.id);
            copied?;
            let queued = Instant::now();
            // Keep the job running (and its paths reserved) until the receipt is verified.
            _confirmation = confirmations.acquire().await?;
            drop(send);
            wait = queued.elapsed();
        }
        app.checkpoint(&j.root)?;
        cmd["op"] = json!("commit");
        cmd["entry"] = json!(entry);
        let commit = Instant::now();
        let ack = call(app, dest, cmd).await;
        let commit_time = commit.elapsed();
        if !entry.dir {
            info!(
                job = j.id,
                root = j.root,
                direction = if timing.push { "push" } else { "pull" },
                bytes = timing.bytes,
                chunks = timing.chunks,
                batch_limit = timing.width,
                batches = timing.batches,
                copy_us = timing.copy.as_micros() as u64,
                copy_mbps = timing.bytes as f64 * 8.0 / timing.copy.as_micros().max(1) as f64,
                elapsed_us = started.elapsed().as_micros() as u64,
                resume_us = timing.resume.as_micros() as u64,
                read_us = timing.read.as_micros() as u64,
                http_us = timing.http.as_micros() as u64,
                write_us = timing.write.as_micros() as u64,
                flush_us = timing.flush.as_micros() as u64,
                checkpoint_us = timing.checkpoint.as_micros() as u64,
                confirm_wait_us = wait.as_micros() as u64,
                commit_us = commit_time.as_micros() as u64,
                missing_peer_samples = timing.missing_peer_samples,
                "Transfer timing"
            );
        }
        let ack = ack?;
        ensure!(ack == entry.hash, "Bad transfer receipt");
    } else {
        call(
            app,
            source,
            json!({"op":"absent","root":j.root,"path":j.path}),
        )
        .await?;
        cmd["op"] = json!("delete");
        ensure!(call(app, dest, cmd).await? == "deleted", "No trash receipt");
    }
    versions[dest] = versions[source].clone();
    let value = versions[source].as_ref().map(|e| json!(e).to_string());
    let mut db = app.db()?;
    let tx = db.transaction()?;
    if j.body["action"] == "move" {
        tx.execute(
            "DELETE FROM pairs WHERE root=? AND path=?",
            (&j.root, &j.path),
        )?;
        enqueue(&tx, &j.root, "folders", "", &json!(false))?;
    } else {
        tx.execute(
            "UPDATE pairs SET a=?1,b=?1,base=?1 WHERE root=?2 AND path=?3",
            params![value, j.root, j.path],
        )?;
    }
    put(
        &tx,
        &format!("dir:generation:{}:{}", j.root, parent(&j.path)),
        &j.id,
    )?;
    tx.execute(
        "DELETE FROM marks WHERE root=? AND path=?",
        (&j.root, parent(&j.path)),
    )?;
    if versions[source].as_ref().is_some_and(|e| e.dir) {
        put(&tx, &format!("dir:{}:{}", j.root, j.path), "3")?;
        enqueue(&tx, &j.root, "files", &j.path, &json!(false))?;
    }
    if versions[source].is_none() && !parent(&j.path).is_empty() {
        enqueue(&tx, &j.root, "check", parent(parent(&j.path)), &Value::Null)?;
    }
    // A burst of siblings needs one follow-up manifest, not a full rescan per file.
    if !tx
        .prepare(
            "SELECT 1 FROM pairs p JOIN jobs j ON j.root=p.root AND j.path=p.path
        WHERE p.root=? AND p.parent=? AND j.kind='sync' AND j.id!=?",
        )?
        .exists((&j.root, parent(&j.path), &j.id))?
    {
        enqueue(&tx, &j.root, "files", parent(&j.path), &json!(false))?;
    }
    tx.commit()?;
    Ok(())
}

pub fn resolve(app: &App, c: &Config, viewer: usize, v: &Value) -> Result<Value> {
    let ids = v["ids"].as_array().context("Missing selection")?;
    ensure!((1..=1000).contains(&ids.len()), "Select 1–1000 conflicts");
    let mut db = app.db()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for id in ids {
        let id = id.as_str().context("Invalid identifier")?;
        let (root, path, raw): (String, String, String) = tx
            .query_row(
                "SELECT root,path,body FROM jobs WHERE id=? AND kind='conflicts'",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .context("Conflict changed; refresh")?;
        app.checkpoint(&root)?;
        let mut body: Value = serde_json::from_str(&raw)?;
        let versions: [Option<Entry>; 2] = serde_json::from_value(body["versions"].clone())?;
        let mut both = false;
        let source = match text(v, "choice")? {
            "local" => viewer,
            "remote" => 1 - viewer,
            "both" if versions.iter().all(Option::is_some) => {
                both = true;
                c.leader
            }
            "both" => usize::from(versions[0].is_none()),
            _ => anyhow::bail!("Invalid conflict choice"),
        };
        body["source"] = json!(source);
        body["action"] = json!(if both {
            "both"
        } else if versions[source].is_none() {
            "delete"
        } else {
            "create"
        });
        if both {
            let name = c
                .peer
                .as_ref()
                .unwrap()
                .name
                .replace(|ch: char| !ch.is_alphanumeric(), "_");
            let p = Path::new(&path);
            let filename = format!(
                "{} ({name}-{}){}",
                p.file_stem().unwrap().to_string_lossy(),
                &id[..8],
                p.extension()
                    .map_or(String::new(), |x| format!(".{}", x.to_string_lossy()))
            );
            body["to"] = json!(p.with_file_name(filename));
            body["moveId"] = json!(uid());
        }
        enqueue(&tx, &root, "sync", &path, &body)?;
        tx.execute("DELETE FROM jobs WHERE id=?", [id])?;
    }
    tx.commit()?;
    app.signal("all");
    Ok(json!({}))
}
fn fail(app: &App, j: &Job, error: &str) -> Result<()> {
    let mut db = app.db()?;
    let tx = db.transaction()?;
    if j.kind == "sync" {
        enqueue(&tx, &j.root, "conflicts", &j.path, &j.body)?;
        tx.execute(
            "UPDATE jobs SET error=? WHERE root=? AND path=? AND kind='conflicts'",
            (error, &j.root, &j.path),
        )?;
        tx.execute("DELETE FROM jobs WHERE id=?", [&j.id])?;
    } else {
        tx.execute(
            "UPDATE jobs SET status='failed',error=? WHERE id=?",
            (error, &j.id),
        )?;
    }
    tx.commit()?;
    Ok(())
}
async fn process(
    app: &App,
    kind: &str,
    slots: &Semaphore,
    confirmations: &Semaphore,
) -> Result<bool> {
    let slot = slots.acquire().await?;
    let _guard = app.gate.read().await;
    let c = app.config()?;
    if !c.active() || !app.connected() {
        return Ok(false);
    }
    let Some(j) = claim(&mut app.db()?, kind)? else {
        return Ok(false);
    };
    let _scan =
        matches!(kind, "files" | "folders").then(|| progress::Counter::new(app, &j.id, c.side));
    app.progress(&j.root);
    let result = match kind {
        "folders" => discover(app, &j).await,
        "files" => scan(app, &j).await,
        "check" => check(app, &j),
        "sync" => transfer(app, &j, slot, confirmations).await,
        _ => unreachable!(),
    };
    match result {
        Ok(()) => {
            finish(&mut app.db()?, &j)?;
            if kind == "sync" {
                info!(root=j.root,job=j.id,action=?j.body["action"],"Transfer acknowledged");
            }
        }
        Err(e) if e.is::<FolderPaused>() => {
            app.db()?
                .execute("UPDATE jobs SET status='ready' WHERE id=?", [&j.id])?;
        }
        Err(e) => {
            warn!(root = j.root, queue = kind, id = j.id, "Job failed: {e:#}");
            if !app.connected()
                || e.is::<network::BatchInterrupted>()
                || e.downcast_ref::<reqwest::Error>().is_some()
                || e.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
                    matches!(
                        e.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    )
                })
            {
                app.db()?
                    .execute("UPDATE jobs SET status='ready' WHERE id=?", [&j.id])?;
                tokio::time::sleep(Duration::from_secs(2)).await;
            } else {
                fail(app, &j, &format!("{e:#}"))?
            }
        }
    }
    app.signal(&j.root);
    Ok(true)
}
fn record(app: &App, root: &str, paths: &BTreeSet<String>) -> Result<()> {
    let mut db = app.db()?;
    let tx = db.transaction()?;
    for path in paths {
        tx.execute(
            "INSERT OR REPLACE INTO dirty(root,path) VALUES(?,?)",
            (root, path),
        )?;
    }
    tx.commit()?;
    app.signal("dirty");
    Ok(())
}
fn watches(app: &App, c: &Config) -> Result<notify::RecommendedWatcher> {
    let roots = c.roots.clone();
    let side = c.side;
    let a = app.clone();
    let mut watch = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        if ev.as_ref().is_ok_and(|e| e.kind.is_access()) {
            return;
        }
        for root in &roots {
            let mut paths = BTreeSet::new();
            match &ev {
                Ok(e) if !e.need_rescan() => {
                    for path in &e.paths {
                        let Ok(rel) = path.strip_prefix(&root.paths[side]) else {
                            continue;
                        };
                        if rel.components().any(|s| {
                            let n = s.as_os_str().to_string_lossy();
                            n.starts_with(".twinsync") || n == "#recycle" || n == "@eaDir"
                        }) {
                            continue;
                        }
                        let rel = rel.to_string_lossy();
                        if path.is_dir()
                            || rel.is_empty()
                            || matches!(
                                e.kind,
                                notify::EventKind::Remove(
                                    notify::event::RemoveKind::Folder
                                        | notify::event::RemoveKind::Any
                                )
                            )
                        {
                            paths.insert("/".into());
                        } else {
                            paths.insert(parent(&rel).to_string());
                        }
                    }
                    if matches!(
                        e.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Name(
                            notify::event::RenameMode::Both
                        ))
                    ) && e.paths.len() == 2
                    {
                        if let (Ok(from), Ok(to)) = (
                            e.paths[0].strip_prefix(&root.paths[side]),
                            e.paths[1].strip_prefix(&root.paths[side]),
                        ) {
                            if !paths.is_empty()
                                && !e.paths[1].is_dir()
                                && ![from, to].iter().any(|p| {
                                    p.components().any(|s| {
                                        s.as_os_str().to_string_lossy().starts_with(['.', '#', '@'])
                                    })
                                })
                            {
                                paths.insert(format!("/move{}", json!([from, to])));
                            }
                        }
                    }
                }
                _ => {
                    paths.insert("/".into());
                }
            }
            if !paths.is_empty() {
                if let Err(e) = record(&a, &root.id, &paths) {
                    warn!("Watcher journal: {e:#}")
                }
            }
        }
    })?;
    for root in &c.roots {
        watch.watch(&root.paths[c.side], RecursiveMode::Recursive)?;
    }
    Ok(watch)
}
fn move_hint(db: &Connection, root: &str, side: usize, s: &str) -> Result<()> {
    let [from, to]: [String; 2] = serde_json::from_str(s)?;
    let pair = db
        .query_row(
            "SELECT a,b,base FROM pairs WHERE root=? AND path=? AND base IS NOT NULL",
            (root, &from),
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((a, b, base)) = pair {
        let versions = [decode(a)?, decode(b)?];
        let base = decode(base)?;
        if versions.iter().all(|v| same(v.as_ref(), base.as_ref()))
            && !db
                .prepare("SELECT 1 FROM pairs WHERE root=? AND path=?")?
                .exists((root, &to))?
        {
            enqueue(
                db,
                root,
                "sync",
                &from,
                &json!({"versions":versions,"source":side,"action":"move","to":to}),
            )?;
        }
    }
    Ok(())
}
async fn flush(app: &App) -> Result<()> {
    let _g = app.gate.read().await;
    let c = app.config()?;
    if !app.connected() {
        let local = app.clone();
        return tokio::task::spawn_blocking(move || {
            let mut db = local.db()?;
            let mut q = db.prepare("SELECT seq,root,path FROM dirty WHERE seq>? ORDER BY seq")?;
            let cursor = get(&db, "offline_cursor")?
                .unwrap_or_default()
                .parse::<i64>()
                .unwrap_or_default();
            let rows = q
                .query_map([cursor], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(q);
            for (seq, id, path) in rows {
                if local.paused(&id) {
                    continue;
                }
                if let Ok(root) = c.root(&id) {
                    let root = &root.paths[c.side];
                    let dirs = if path == "/" {
                        index::folders_until_pause(
                            root,
                            &c.ignore,
                            &|| local.checkpoint(&id),
                            &mut |_, _| {},
                        )?
                    } else if path.starts_with("/move") {
                        vec![]
                    } else {
                        vec![path]
                    };
                    for folder in dirs {
                        index::scan_until_pause(
                            &mut db,
                            &id,
                            root,
                            &folder,
                            &c.ignore,
                            false,
                            &mut |_, _| local.checkpoint(&id),
                        )?;
                    }
                }
                put(&db, "offline_cursor", &seq.to_string())?;
            }
            Ok(())
        })
        .await?;
    }
    if !c.active() {
        return Ok(());
    }
    for side in 0..2 {
        loop {
            let page = call(app, side, json!({"op":"dirty"})).await?;
            let rows = page.as_array().context("Invalid outbox")?;
            let Some(last) = rows.last() else { break };
            {
                let mut db = app.db()?;
                let tx = db.transaction()?;
                for row in rows {
                    let id = row[1].as_str().context("root")?;
                    let p = row[2].as_str().context("path")?;
                    if c.root(id).is_err() {
                        continue;
                    }
                    if let Some(hint) = p.strip_prefix("/move") {
                        if c.ignore.is_empty() {
                            move_hint(&tx, id, side, hint)?
                        }
                    } else if p == "/"
                        || get(&tx, &format!("dir:{id}:{p}"))?.as_deref() != Some("3")
                    {
                        enqueue(&tx, id, "folders", "", &json!(false))?
                    } else {
                        enqueue(&tx, id, "files", p, &json!(false))?
                    }
                }
                tx.commit()?;
            }
            // A paused folder can leave holes in the outbox; acknowledge only delivered rows.
            let ids: Vec<_> = rows.iter().map(|row| &row[0]).collect();
            call(app, side, json!({"op":"ack","seq":last[0],"ids":ids})).await?;
            app.signal("all");
            if rows.len() < 1000 {
                break;
            }
        }
    }
    Ok(())
}
pub(crate) fn schedule(app: &App, force: bool) -> Result<Duration> {
    let c = app.config()?;
    let mut db = app.db()?;
    let mut wait = 86400;
    db.execute("DELETE FROM pages WHERE stamp<?", [now() - 86400])?;
    if c.active() {
        for root in c.roots {
            if root.paused {
                continue;
            }
            let key = format!("next:{}", root.id);
            let mut next = get(&db, &key)?
                .unwrap_or_default()
                .parse::<i64>()
                .unwrap_or(0);
            let due = next <= now();
            if force || due {
                let tx = db.transaction()?;
                if due {
                    tx.execute("DELETE FROM completed_files WHERE root=?", [&root.id])?;
                    next = now() + root.hours as i64 * 3600;
                    put(&tx, &key, &next.to_string())?;
                }
                enqueue(&tx, &root.id, "folders", "", &json!(false))?;
                tx.commit()?;
                app.signal(&root.id);
            }
            wait = wait.min((next - now()).max(1));
        }
    }
    Ok(Duration::from_secs(wait as u64))
}
pub(crate) fn start_workers(app: &App, kind: &'static str) {
    let slots = Arc::new(Semaphore::new(PARALLELISM));
    let confirmation_slots = if kind == "sync" { PARALLELISM } else { 0 };
    let confirmations = Arc::new(Semaphore::new(confirmation_slots));
    for _ in 0..PARALLELISM + confirmation_slots {
        let a = app.clone();
        let slots = slots.clone();
        let confirmations = confirmations.clone();
        tokio::spawn(async move {
            loop {
                let notified = a.work.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                match process(&a, kind, &slots, &confirmations).await {
                    Ok(false) => notified.await,
                    Ok(true) => {}
                    Err(e) => {
                        warn!("{kind}: {e:#}");
                        tokio::time::sleep(Duration::from_secs(2)).await
                    }
                }
            }
        });
    }
}
pub fn start(app: App) {
    for kind in &QUEUES[..4] {
        start_workers(&app, kind);
    }
    let a = app.clone();
    tokio::spawn(async move {
        let mut events = a.events.subscribe();
        loop {
            let _watch =
                watches(&a, &a.config().unwrap()).map_err(|e| warn!("Watcher unavailable: {e:#}"));
            let mut force = true;
            'timer: loop {
                let guard = a.gate.read().await;
                let delay = schedule(&a, force).unwrap_or_else(|e| {
                    warn!("Schedule: {e:#}");
                    Duration::from_secs(60)
                });
                force = false;
                drop(guard);
                let timer = tokio::time::sleep(delay);
                tokio::pin!(timer);
                loop {
                    tokio::select! {
                        _=&mut timer=>break,
                        event=events.recv()=>match event.as_deref(){
                            Ok("config")|Err(_)=>break 'timer,
                            Ok("schedule")=>break,
                            _=>{}
                        }
                    }
                }
            }
        }
    });
    tokio::spawn(async move {
        let mut events = app.events.subscribe();
        loop {
            if matches!(
                events.recv().await.as_deref(),
                Ok("pull" | "dirty" | "online") | Err(_)
            ) {
                tokio::time::sleep(Duration::from_millis(400)).await;
                events = app.events.subscribe();
                if let Err(e) = flush(&app).await {
                    warn!("Outbox: {e:#}");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    app.signal("pull")
                }
            }
        }
    });
}
