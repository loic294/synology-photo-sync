use super::*;

fn file(hash: &str) -> Entry {
    Entry {
        path: "photo.jpg".into(),
        dir: false,
        size: 10,
        hash: hash.into(),
        created: Some(1),
        modified: Some(1),
    }
}

#[test]
fn comparison_uses_common_version_not_modification_time() {
    let base = file("initial");
    let mut a = base.clone();
    a.modified = Some(5000);
    assert_eq!(engine::decide(Some(&a), Some(&base), None), None);
    a.created = Some(2);
    assert_eq!(
        engine::decide(Some(&a), Some(&base), None),
        Some("conflict")
    );
    assert_eq!(
        engine::decide(Some(&a), Some(&base), Some(&base)),
        Some("a")
    );
    a.created = None;
    assert_eq!(engine::decide(Some(&a), Some(&base), None), None);
    let changed = file("changed");
    assert_eq!(
        engine::decide(Some(&changed), Some(&file("different")), Some(&base)),
        Some("conflict")
    );
    assert_eq!(
        engine::decide(None, Some(&changed), Some(&base)),
        Some("conflict")
    );
    assert_eq!(engine::decide(None, Some(&base), Some(&base)), Some("a"));
    assert_eq!(engine::decide(None, Some(&base), None), Some("b"));
}

#[tokio::test]
async fn sixth_file_sends_while_five_receipts_are_pending() -> Result<()> {
    use axum::{routing::post, Json, Router};
    use tokio::sync::{mpsc, Semaphore};

    install_tls_provider()?;
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let tls = network::tls(&app).await?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let mut config = app.config()?;
    config.peer = Some(Peer {
        name: "Receiver".into(),
        address: format!("https://{}", listener.local_addr()?),
        cert: network::certificate(&app)?,
        key: uid(),
    });
    config.roots.push(Root {
        id: "r".into(),
        paths: [dir.path().into(), "/other".into()],
        hours: 24,
        paused: false,
    });
    app.save(&config)?;
    app.online.store(true, std::sync::atomic::Ordering::Release);
    let receipts = Arc::new(Semaphore::new(0));
    let gate = receipts.clone();
    let (sent, mut chunks) = mpsc::unbounded_channel();
    let (waiting, mut commits) = mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/chunk",
            post(move |bytes: axum::body::Bytes| async move {
                sent.send(bytes).unwrap();
            }),
        )
        .route(
            "/peer",
            post(move |Json(cmd): Json<Value>| {
                let gate = gate.clone();
                let waiting = waiting.clone();
                async move {
                    match cmd["op"].as_str().unwrap() {
                        "resume" => Json(json!(0)),
                        "commit" => {
                            waiting.send(()).unwrap();
                            gate.acquire().await.unwrap().forget();
                            Json(cmd["entry"]["hash"].clone())
                        }
                        _ => panic!("Unexpected operation"),
                    }
                }
            }),
        );
    tokio::spawn(axum_server::from_tcp_rustls(listener, tls)?.serve(router.into_make_service()));
    let db = app.db()?;
    for n in 0..6u8 {
        let path = format!("{n}.jpg");
        std::fs::write(dir.path().join(&path), [n])?;
        let entry = Entry {
            path: path.clone(),
            modified: None,
            size: 1,
            ..file("expected")
        };
        enqueue(
            &db,
            "r",
            "sync",
            &path,
            &json!({"action":"create","source":0,"versions":[entry,null]}),
        )?;
    }
    engine::start_workers(&app, "sync");
    let limit = Duration::from_secs(4);
    for _ in 0..5 {
        tokio::time::timeout(limit, commits.recv())
            .await
            .context("Five commits did not arrive")?
            .unwrap();
    }
    let mut received = Vec::new();
    for _ in 0..6 {
        received.push(
            tokio::time::timeout(limit, chunks.recv())
                .await
                .with_context(|| {
                    format!(
                        "Only {} files sent while five receipts were blocked",
                        received.len()
                    )
                })?
                .unwrap()[0],
        );
    }
    received.sort();
    assert_eq!(received, [0, 1, 2, 3, 4, 5]);
    assert_eq!(file_counts(&db, "r")?, (0, 6));
    assert!(commits.try_recv().is_err());
    let mut events = app.events.subscribe();
    receipts.add_permits(6);
    tokio::time::timeout(limit, async {
        while file_counts(&db, "r").unwrap() != (6, 0) {
            events.recv().await.unwrap();
        }
    })
    .await?;
    Ok(())
}

#[test]
fn pending_ignore_survives_restart_without_discarding_conflicts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let mut c = app.config()?;
    c.peer = Some(Peer {
        name: "Other".into(),
        address: "https://other.test:8743".into(),
        cert: String::new(),
        key: String::new(),
    });
    app.save(&c)?;
    assert!(app.queue_ignore(vec!["[".into()]).is_err());
    let db = app.db()?;
    assert!(get(&db, PENDING_IGNORE)?.is_none());
    enqueue(&db, "r", "conflicts", "manual", &Value::Null)?;
    enqueue(&db, "r", "sync", "ignored.TMP", &Value::Null)?;
    put(&db, PENDING_IGNORE, r#"["*.tmp"]"#)?;
    drop(db);
    drop(app);
    let recovered = App::open(dir.path().to_owned())?;
    assert_eq!(recovered.config()?.ignore, ["*.tmp"]);
    let db = recovered.db()?;
    assert!(get(&db, PENDING_IGNORE)?.is_none());
    assert_eq!(
        db.query_row("SELECT group_concat(kind) FROM jobs", [], |r| r
            .get::<_, String>(0))?,
        "conflicts"
    );
    Ok(())
}

#[test]
fn paused_root_skips_all_queues_and_retains_conflicts_and_dirty_events() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let mut config = app.config()?;
    config.roots.push(Root {
        id: "photos".into(),
        paths: ["/a".into(), "/b".into()],
        hours: 24,
        paused: false,
    });
    app.save(&config)?;
    let mut db = app.db()?;
    for kind in QUEUES {
        enqueue(&db, "photos", kind, "first", &Value::Null)?;
        enqueue(&db, "other", kind, "second", &Value::Null)?;
    }
    db.execute_batch("INSERT INTO dirty(root,path) VALUES('photos','first'),('other','second');")?;
    app.set_paused("photos", true)?;
    for kind in &QUEUES[..4] {
        assert_eq!(claim(&mut db, kind)?.unwrap().root, "other");
        assert!(claim(&mut db, kind)?.is_none());
    }
    let c = app.config()?;
    assert_eq!(
        engine::local(&app, &c, &json!({"op":"dirty"}))?,
        json!([[2, "other", "second"]])
    );
    let id: String = db.query_row(
        "SELECT id FROM jobs WHERE root='photos' AND kind='conflicts'",
        [],
        |r| r.get(0),
    )?;
    assert!(
        engine::resolve(&app, &c, 0, &json!({"ids":[id],"choice":"local"}))
            .unwrap_err()
            .to_string()
            .contains("paused")
    );
    app.set_paused("photos", false)?;
    engine::local(&app, &c, &json!({"op":"ack","ids":[2],"seq":2}))?;
    assert_eq!(
        engine::local(&app, &c, &json!({"op":"dirty"}))?,
        json!([[1, "photos", "first"]])
    );
    for kind in &QUEUES[..4] {
        assert_eq!(claim(&mut db, kind)?.unwrap().root, "photos");
    }
    assert!(db
        .prepare("SELECT 1 FROM jobs WHERE id=? AND status='manual'")?
        .exists([id])?);
    Ok(())
}

#[test]
fn upgrade_backfills_confirmed_and_in_flight_bytes_only_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Connection::open(dir.path().join("state.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE completed_files(root TEXT,path TEXT,PRIMARY KEY(root,path));
         CREATE TABLE pairs(root TEXT,path TEXT,parent TEXT,a TEXT,b TEXT,base TEXT,PRIMARY KEY(root,path));
         CREATE TABLE jobs(seq INTEGER PRIMARY KEY,id TEXT UNIQUE,root TEXT,kind TEXT,path TEXT,
             body TEXT,status TEXT,bytes INTEGER DEFAULT 0,error TEXT DEFAULT '',again INTEGER DEFAULT 0,
             UNIQUE(root,kind,path));
         INSERT INTO completed_files VALUES('r','done');
         INSERT INTO pairs VALUES('r','done','',json_object('size',42,'dir',0),NULL,NULL);"
    )?;
    let body = json!({"action":"create","versions":[null,file("incoming")],"source":1});
    enqueue(&db, "r", "sync", "new", &body)?;
    db.execute("UPDATE jobs SET bytes=7", [])?;
    drop(db);
    for _ in 0..2 {
        let app = App::open(dir.path().to_owned())?;
        let db = app.db()?;
        let result: (u64, u64, u64) = db.query_row(
            "SELECT completed,queued,staged FROM sync_bytes WHERE root='r'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(result, (42, 10, 7));
    }
    Ok(())
}

#[test]
fn uploads_reassemble_in_order_and_discard_interrupted_groups() -> Result<()> {
    use axum::body::Bytes;
    let mut uploads = network::Uploads::default();
    let id = uid();
    let batch = network::Batch {
        batch: uid(),
        first: 7,
        count: 2,
    };
    let last = 7 + engine::CHUNK as u64;
    let tail = Bytes::from_static(b"tail");
    assert!(uploads
        .receive("r", &id, batch.clone(), last, tail.clone())?
        .is_none());
    assert!(uploads
        .receive("r", &id, batch.clone(), last, tail.clone())
        .is_err());
    assert!(uploads
        .receive("r", &id, batch.clone(), 8, tail.clone())
        .is_err());
    uploads.reset(&id);
    assert!(uploads
        .receive("r", &id, batch.clone(), last, tail.clone())?
        .is_none());
    let head = Bytes::from(vec![3; engine::CHUNK]);
    let parts = uploads.receive("r", &id, batch, 7, head.clone())?.unwrap();
    assert_eq!(parts, [head, tail]);
    Ok(())
}

#[test]
fn speed_is_a_per_folder_sliding_window() {
    let mut p = progress::Progress::default();
    let start = std::time::Instant::now();
    p.record_transfer("a", 1_000_000, start);
    p.record_transfer("b", 10_000_000, start);
    p.record_transfer("a", 1_500_000, start + Duration::from_secs(1));
    let (rate, expiry) = p.rate("a", start + Duration::from_millis(4999));
    assert_eq!(rate, 500_000.);
    assert_eq!(expiry, Some(start + Duration::from_secs(5)));
    assert_eq!(p.rate("a", start + Duration::from_secs(5)).0, 300_000.);
    assert_eq!(p.rate("a", start + Duration::from_secs(6)), (0., None));
}

#[test]
fn file_progress_is_unique_and_resets_only_for_due_roots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let mut c = app.config()?;
    c.peer = Some(Peer {
        name: "peer".into(),
        address: "https://peer:8743".into(),
        cert: String::new(),
        key: String::new(),
    });
    for id in ["first", "second"] {
        c.roots.push(Root {
            id: id.into(),
            paths: ["/a".into(), "/b".into()],
            hours: 24,
            paused: false,
        });
    }
    app.save(&c)?;
    engine::schedule(&app, true)?;
    let mut db = app.db()?;
    let body = json!({"versions":[file("a"),null],"source":0,"action":"create"});
    let totals = |db: &Connection, root: &str| {
        db.query_row(
            "SELECT completed,queued,staged FROM sync_bytes WHERE root=?",
            [root],
            |r| {
                Ok((
                    r.get::<_, u64>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, u64>(2)?,
                ))
            },
        )
    };
    for root in ["first", "second"] {
        for path in ["one", "two", "one"] {
            enqueue(&db, root, "sync", path, &body)?;
            assert_eq!(file_counts(&db, root)?.1, 1);
            let job = claim(&mut db, "sync")?.unwrap();
            assert_eq!(file_counts(&db, root)?.1, 1);
            db.execute("UPDATE jobs SET bytes=4 WHERE id=?", [&job.id])?;
            let (_, queued, staged) = totals(&db, root)?;
            assert_eq!((queued, staged), (10, 4));
            finish(&mut db, &job)?;
        }
        assert_eq!(file_counts(&db, root)?, (2, 0));
        assert_eq!(totals(&db, root)?, (20, 0, 0));
    }
    enqueue(&db, "second", "conflicts", "one", &body)?;
    enqueue(
        &db,
        "second",
        "sync",
        "folder",
        &json!({"versions":[null,{"dir":true}],"source":1}),
    )?;
    assert_eq!(file_counts(&db, "second")?, (1, 0));
    engine::schedule(&app, true)?;
    assert_eq!(file_counts(&db, "first")?, (2, 0));
    put(&db, "next:first", "1")?;
    engine::schedule(&app, false)?;
    assert_eq!(file_counts(&db, "first")?, (0, 0));
    assert_eq!(file_counts(&db, "second")?, (1, 0));
    assert_eq!(totals(&db, "first")?, (0, 0, 0));
    assert_eq!(totals(&db, "second")?, (10, 0, 0));
    Ok(())
}

#[test]
fn restart_recovers_in_flight_work_and_preserves_path_order() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let mut db = app.db()?;
    enqueue(&db, "r", "sync", "album", &json!({"to":"archive"}))?;
    enqueue(&db, "r", "sync", "album/a", &Value::Null)?;
    enqueue(&db, "r", "sync", "archive/b", &Value::Null)?;
    enqueue(&db, "r", "sync", "unrelated", &Value::Null)?;
    enqueue(&db, "r", "conflicts", "manual", &Value::Null)?;
    let first = claim(&mut db, "sync")?.unwrap();
    assert_eq!(first.path, "album");
    let parallel = claim(&mut db, "sync")?.unwrap();
    assert_eq!(parallel.path, "unrelated");
    assert!(claim(&mut db, "sync")?.is_none());
    assert!(claim(&mut db, "conflicts")?.is_none());
    finish(&mut db, &parallel)?;
    drop(db);
    drop(app);
    let restarted = App::open(dir.path().to_owned())?;
    let mut db = restarted.db()?;
    let retry = claim(&mut db, "sync")?.unwrap();
    assert_eq!(retry.id, first.id);
    finish(&mut db, &retry)?;
    assert_eq!(claim(&mut db, "sync")?.unwrap().path, "album/a");
    assert_eq!(claim(&mut db, "sync")?.unwrap().path, "archive/b");
    Ok(())
}

#[test]
fn scan_counts_track_both_sides_and_only_direct_regular_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(dir.path().to_owned())?;
    let root = dir.path().canonicalize()?.join("library");
    std::fs::create_dir_all(root.join("nested"))?;
    for name in ["a", "b", "ignored.tmp", "nested/child"] {
        std::fs::write(root.join(name), "x")?;
    }
    let mut counts = vec![];
    index::scan_until_pause(
        &mut app.db()?,
        "r",
        &root,
        "",
        &["*.tmp".into()],
        false,
        &mut |done, total| {
            counts.push((done, total));
            Ok(())
        },
    )?;
    counts.dedup();
    assert_eq!(counts, [(0, 2), (1, 2), (2, 2)]);
    let mut local = progress::Counter::new(&app, "job", 0);
    local.report(1, Some(2));
    assert_eq!(app.counts.lock().unwrap().counts("job").total, None);
    progress::update(
        &app,
        "job",
        1,
        progress::Count {
            done: 3,
            total: Some(5),
        },
    );
    assert_eq!(
        app.counts.lock().unwrap().counts("job"),
        progress::Count {
            done: 4,
            total: Some(7)
        }
    );
    drop(local);
    assert_eq!(
        app.counts.lock().unwrap().counts("job"),
        progress::Count::default()
    );
    Ok(())
}

#[test]
fn manifest_pages_are_bounded_and_repeat_scan_only_returns_confirmation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("library");
    std::fs::create_dir(&root)?;
    for n in 0..1001 {
        std::fs::write(root.join(n.to_string()), "x")?;
    }
    let app = App::open(dir.path().to_owned())?;
    let mut c = app.config()?;
    c.roots.push(Root {
        id: "r".into(),
        paths: [root.clone(), root],
        hours: 24,
        paused: false,
    });
    let mut scan = json!({"op":"scan","root":"r","path":""});
    let response = engine::local(&app, &c, &scan)?;
    assert_eq!(response["count"], 2);
    for (n, len) in [1000, 1].into_iter().enumerate() {
        let page = engine::local(&app, &c, &json!({"op":"page","id":response["id"],"n":n}))?;
        assert_eq!(page.as_array().unwrap().len(), len);
    }
    scan["digest"] = response["digest"].clone();
    assert_eq!(
        engine::local(&app, &c, &scan)?,
        json!({"same":true,"files":1001})
    );
    Ok(())
}
