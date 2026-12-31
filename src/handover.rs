use super::*;

// Only the old coordinator drives recovery. Its durable freeze precedes the
// first page and is never rolled back, even if the commit reply is lost.
const TABLES: &[(&str, &str, &str)] = &[
    ("pairs", "root,path,parent,a,b,base", "1"),
    (
        "jobs",
        "seq,id,root,kind,path,body,status,bytes,error,again",
        "1",
    ),
    ("history", "root,kind,done", "1"),
    ("marks", "root,path,side,digest", "1"),
    (
        "settings",
        "key,value",
        "key GLOB 'dir:*' OR key GLOB 'next:*'",
    ),
    ("completed_files", "root,path", "1"),
];
const PAGE_ROWS: usize = 1000;
const PAGE_BYTES: usize = 512 * 1024;

fn digest_page(hash: &mut blake3::Hasher, body: &str) {
    hash.update(&(body.len() as u64).to_le_bytes());
    hash.update(body.as_bytes());
}

// Keyset pagination lets us release the SQLite reader before each network wait.
// The gate (or the persisted freeze after restart) keeps these rows stable.
fn page(db: &Connection, table: usize, cursor: &mut Option<i64>) -> Result<Option<String>> {
    let (name, columns, filter) = TABLES[table];
    let mut stmt = db.prepare(&format!(
        "SELECT rowid,json_array({columns}) FROM {name}
         WHERE ({filter}) AND rowid>=? ORDER BY rowid LIMIT {PAGE_ROWS}"
    ))?;
    let Some(first) = cursor.map_or(Some(i64::MIN), |n| n.checked_add(1)) else {
        return Ok(None);
    };
    let mut rows = stmt.query([first])?;
    let mut body = format!("{{\"table\":{table},\"rows\":[");
    let mut empty = true;
    while let Some(row) = rows.next()? {
        let value: String = row.get(1)?;
        if !empty {
            if body.len() + value.len() > PAGE_BYTES {
                break;
            }
            body.push(',');
        }
        body.push_str(&value);
        *cursor = Some(row.get(0)?);
        empty = false;
    }
    body.push_str("]}");
    Ok((!empty).then_some(body))
}

async fn send(app: &App, c: &Config, mut payload: Value) -> Result<Value> {
    payload["op"] = json!("handover");
    payload["side"] = json!(c.side);
    payload["epoch"] = json!(c.epoch);
    network::post(
        app,
        c.peer.as_ref().context("Not paired")?,
        "peer",
        &payload,
    )
    .await
}

async fn send_page(app: &App, c: &Config, n: u64, body: &str) -> Result<()> {
    let ack = send(app, c, json!({"phase":"page","n":n,"body":body})).await?;
    ensure!(ack["next"] == n + 1, "Unexpected page acknowledgment");
    Ok(())
}

async fn transfer(app: &App, mut c: Config) -> Result<Value> {
    let next = c.epoch.checked_add(1).context("Epoch exhausted")?;
    let status = send(app, &c, json!({"phase":"status"})).await?;
    if status["committed"] == next {
        ensure!(c.frozen, "Unexpected handover receipt");
    } else {
        let resume = status["next"].as_u64().context("Invalid handover status")?;
        if !c.frozen {
            ensure!(resume == 0, "Unexpected staged handover");
            c.frozen = true;
            app.save(&c)?;
        }
        let mut hash = blake3::Hasher::new();
        let header = json!({"roots":c.roots,"ignore":c.ignore}).to_string();
        digest_page(&mut hash, &header);
        if resume == 0 {
            send_page(app, &c, 0, &header).await?;
        }
        let mut n = 1u64;
        for (table, &(name, _, _)) in TABLES.iter().enumerate() {
            if name == "completed_files" && status["fileCounts"] != true {
                continue;
            }
            let mut cursor = None;
            loop {
                let Some(part) = page(&app.db()?, table, &mut cursor)? else {
                    break;
                };
                digest_page(&mut hash, &part);
                if n >= resume {
                    send_page(app, &c, n, &part).await?;
                }
                n += 1;
            }
        }
        let digest = hash.finalize().to_hex().to_string();
        let ack = send(app, &c, json!({"phase":"commit","count":n,"digest":digest})).await?;
        ensure!(ack["committed"] == next, "Missing handover receipt");
    }
    c.leader = 1 - c.side;
    c.epoch = next;
    c.frozen = false;
    app.save(&c)?;
    Ok(json!({"epoch":next,"leader":c.leader}))
}

pub async fn initiate(app: &App) -> Result<Value> {
    let c = app.config()?;
    ensure!(
        get(&app.db()?, PENDING_IGNORE)?.is_none(),
        "Wait for saved ignore patterns to apply before transferring control"
    );
    ensure!(
        c.active() && c.side < 2 && app.connected(),
        "Online coordinator required"
    );
    transfer(app, c).await
}

fn install_page(db: &Connection, data: &Value) -> Result<()> {
    let index = data["table"].as_u64().context("Missing table")?;
    let &(name, columns, _) = TABLES
        .get(usize::try_from(index)?)
        .context("Unknown table")?;
    let rows = data["rows"].as_array().context("Missing rows")?;
    ensure!(
        !rows.is_empty() && rows.len() <= PAGE_ROWS,
        "Invalid page length"
    );
    let fields = columns.split(',').count();
    let args = vec!["?"; fields].join(",");
    let mut insert = db.prepare(&format!("INSERT INTO {name}({columns}) VALUES({args})"))?;
    for item in rows {
        let row = item.as_array().context("Invalid row")?;
        ensure!(row.len() == fields, "Invalid column count");
        if name == "settings" {
            let key = row[0].as_str().context("Invalid setting")?;
            ensure!(
                key.starts_with("dir:") || key.starts_with("next:"),
                "Local setting"
            );
        }
        let values = row
            .iter()
            .map(|v| -> Result<rusqlite::types::Value> {
                Ok(match v {
                    Value::Null => rusqlite::types::Value::Null,
                    Value::String(s) => s.clone().into(),
                    _ => v.as_i64().context("Invalid column value")?.into(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        insert.execute(rusqlite::params_from_iter(values))?;
    }
    Ok(())
}

fn commit(app: &App, db: &mut Connection, mut c: Config, v: &Value) -> Result<Value> {
    let count = v["count"].as_u64().context("Missing page count")?;
    let tx = db.transaction()?;
    for (name, _, filter) in TABLES {
        tx.execute(&format!("DELETE FROM {name} WHERE {filter}"), [])?;
    }
    let mut hash = blake3::Hasher::new();
    let mut n = 0u64;
    {
        let mut stmt = tx.prepare("SELECT n,body FROM handover ORDER BY n")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            ensure!(row.get::<_, u64>(0)? == n, "Missing handover page");
            let body: String = row.get(1)?;
            digest_page(&mut hash, &body);
            let data: Value = serde_json::from_str(&body)?;
            if n == 0 {
                c.roots = serde_json::from_value(data["roots"].clone())?;
                c.ignore = serde_json::from_value(data["ignore"].clone())?;
            } else {
                install_page(&tx, &data)?;
            }
            n += 1;
        }
    }
    ensure!(
        n > 0 && n == count && text(v, "digest")? == hash.finalize().to_hex().as_str(),
        "Incomplete or corrupt handover"
    );
    c.epoch = c.epoch.checked_add(1).context("Epoch exhausted")?;
    c.leader = c.side;
    c.frozen = false;
    tx.execute("DELETE FROM handover", [])?;
    put(&tx, "config", &serde_json::to_string(&c)?)?;
    tx.commit()?;
    let epoch = c.epoch;
    *app.config.lock().unwrap() = c;
    app.signal("config");
    Ok(json!({"committed":epoch}))
}

pub async fn receive(app: &App, v: Value) -> Result<Value> {
    // Installing a large snapshot can take seconds. Keep the gate inside
    // the worker so disconnecting the HTTP client cannot release it early.
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = app.gate.blocking_write();
        receive_locked(&app, v)
    })
    .await?
}

fn receive_locked(app: &App, v: Value) -> Result<Value> {
    let mut c = app.config()?;
    let epoch = v["epoch"].as_u64().context("Missing epoch")?;
    let phase = text(&v, "phase")?;
    ensure!(
        c.peer.is_some() && c.side < 2 && v["side"] == 1 - c.side,
        "Invalid sender"
    );
    // A lost commit reply may be queried but never re-applied.
    if phase == "status" && c.active() && epoch.checked_add(1) == Some(c.epoch) && epoch > 0 {
        return Ok(json!({"committed":c.epoch}));
    }
    ensure!(
        epoch == c.epoch && epoch > 0 && c.leader == 1 - c.side,
        "Stale handover"
    );
    let mut db = app.db()?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS handover(n INTEGER PRIMARY KEY,body TEXT NOT NULL)",
    )?;
    let next: u64 = db.query_row("SELECT coalesce(max(n)+1,0) FROM handover", [], |r| {
        r.get(0)
    })?;
    match phase {
        "status" => Ok(json!({"next":next,"fileCounts":true})),
        "page" => {
            ensure!(v["n"] == next, "Out-of-order handover page");
            let body = text(&v, "body")?;
            if !c.frozen {
                ensure!(next == 0, "Invalid staging state");
                c.frozen = true;
                app.save(&c)?;
            }
            db.execute("INSERT INTO handover VALUES(?,?)", (next, body))?;
            Ok(json!({"next":next+1}))
        }
        "commit" if c.frozen => commit(app, &mut db, c, &v),
        _ => anyhow::bail!("Invalid handover phase"),
    }
}

pub fn start(app: App) {
    tokio::spawn(async move {
        let mut events = app.events.subscribe();
        loop {
            let c = app.config().unwrap();
            if c.frozen && c.side == c.leader {
                let result = {
                    let _guard = app.gate.write().await;
                    let current = app.config().unwrap();
                    if !current.frozen || current.side != current.leader {
                        continue;
                    }
                    transfer(&app, current).await
                };
                if let Err(e) = result {
                    warn!("Handover paused: {e:#}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            } else {
                while let Ok(event) = events.recv().await {
                    if event == "config" {
                        break;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follower(dir: &Path) -> Result<App> {
        let app = App::open(dir.to_owned())?;
        let mut c = app.config()?;
        c.name = "receiver".into();
        c.side = 1;
        c.epoch = 3;
        c.peer = Some(Peer {
            name: "sender".into(),
            address: "https://sender:8743".into(),
            cert: "local pin".into(),
            key: "local credential".into(),
        });
        app.save(&c)?;
        Ok(app)
    }

    #[tokio::test]
    async fn staged_transfer_resumes_and_installs_only_verified_authority() -> Result<()> {
        let dir = tempfile::tempdir_in(".")?;
        let app = follower(dir.path())?;
        app.db()?.execute_batch(
            "
                                INSERT INTO pairs(root,path) VALUES('old','stale');
                                INSERT INTO dirty(root,path) VALUES('r','local');
                                INSERT INTO receipts VALUES('local','ok');
                                INSERT INTO settings VALUES('dir:old','3'),('private','local');",
        )?;
        let header =
            json!({"roots":[{"id":"r","paths":["/left","/right"],"hours":24}],"ignore":["*.bak"]})
                .to_string();
        let mut hash = blake3::Hasher::new();
        digest_page(&mut hash, &header);
        let packet = json!({"side":0,"epoch":3,"phase":"page","n":0,"body":header});
        receive(&app, packet.clone()).await?;
        drop(app);
        let app = App::open(dir.path().to_owned())?;
        assert!(app.config()?.frozen);
        assert!(receive(&app, packet).await.is_err());
        let status = json!({"side":0,"epoch":3,"phase":"status"});
        assert_eq!(receive(&app, status.clone()).await?["next"], 1);
        let source_dir = tempfile::tempdir_in(".")?;
        let source = App::open(source_dir.path().to_owned())?.db()?;
        source.execute_batch("
                                WITH RECURSIVE paths(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM paths WHERE x<1001)
                                INSERT INTO pairs SELECT 'r',x,'',json_object('dir',0,'path','left'),json_object('dir',0,'path','right'),NULL FROM paths;
                                INSERT INTO jobs VALUES(91,'id','r','conflicts','p','{}','manual',7,'error',0);
                                INSERT INTO history VALUES('r','files',9);
                                INSERT INTO completed_files(root,path) VALUES('r','1');
                                INSERT INTO marks VALUES('r','p',0,'digest');
                                INSERT INTO settings VALUES('dir:r','2'),('next:r','100'),('private','source');")?;
        let mut n = 1;
        for table in 0..TABLES.len() {
            let mut cursor = None;
            while let Some(body) = page(&source, table, &mut cursor)? {
                digest_page(&mut hash, &body);
                receive(
                    &app,
                    json!({"side":0,"epoch":3,"phase":"page","n":n,"body":body}),
                )
                .await?;
                n += 1;
            }
        }
        assert_eq!(n, 8);
        let mut finish = json!({"side":0,"epoch":3,"phase":"commit","count":n,"digest":"wrong"});
        assert!(receive(&app, finish.clone()).await.is_err());
        assert!(app.config()?.frozen);
        let db = app.db()?;
        assert!(db
            .prepare("SELECT 1 FROM pairs WHERE root='old'")?
            .exists([])?);
        finish["digest"] = json!(hash.finalize().to_hex().to_string());
        assert_eq!(receive(&app, finish.clone()).await?["committed"], 4);
        assert!(receive(&app, finish).await.is_err());
        assert_eq!(receive(&app, status).await?["committed"], 4);
        let c = App::open(dir.path().to_owned())?.config()?;
        assert!(c.active());
        assert_eq!(c.name, "receiver");
        assert_eq!(c.side, 1);
        assert_eq!(c.roots[0].paths[1], Path::new("/right"));
        assert_eq!(c.ignore, ["*.bak"]);
        assert_eq!(file_counts(&db, "r")?, (1, 0));
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM pairs WHERE json_extract(a,'$.path')='left' AND json_extract(b,'$.path')='right' AND base IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1001
        );
        for sql in [
            "SELECT 1 FROM jobs WHERE seq=91 AND bytes=7 AND status='manual'",
            "SELECT 1 FROM history WHERE done=9",
            "SELECT 1 FROM marks WHERE side=0 AND digest='digest'",
            "SELECT 1 FROM dirty WHERE path='local'",
            "SELECT 1 FROM receipts WHERE id='local'",
        ] {
            assert!(db.prepare(sql)?.exists([])?);
        }
        assert_eq!(get(&db, "private")?.as_deref(), Some("local"));
        assert_eq!(get(&db, "dir:old")?, None);
        assert_eq!(get(&db, "dir:r")?.as_deref(), Some("2"));
        assert_eq!(get(&db, "next:r")?.as_deref(), Some("100"));
        Ok(())
    }

    #[tokio::test]
    async fn rejects_stale_out_of_order_and_wrong_side_without_freezing() -> Result<()> {
        let dir = tempfile::tempdir_in(".")?;
        let app = follower(dir.path())?;
        for (side, epoch, n) in [(0, 2, 0), (0, 4, 0), (1, 3, 0), (0, 3, 1)] {
            assert!(receive(
                &app,
                json!({"phase":"page","side":side,"epoch":epoch,"n":n,"body":"{}"})
            )
            .await
            .is_err());
        }
        assert!(!app.config()?.frozen);
        Ok(())
    }
}
