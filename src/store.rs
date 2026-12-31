use super::*;
use tokio::sync::{broadcast, Notify};

pub const QUEUES: [&str; 5] = ["folders", "files", "check", "sync", "conflicts"];
pub const PENDING_IGNORE: &str = "pending_ignore";
#[derive(Debug)]
pub struct FolderPaused;
impl std::fmt::Display for FolderPaused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Folder paused")
    }
}
impl std::error::Error for FolderPaused {}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Peer {
    pub name: String,
    pub address: String,
    pub cert: String,
    pub key: String,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Root {
    pub id: String,
    pub paths: [PathBuf; 2],
    pub hours: u64,
    #[serde(default)]
    pub paused: bool,
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Config {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub peer: Option<Peer>,
    pub side: usize,
    pub leader: usize,
    pub epoch: u64,
    pub frozen: bool,
    pub roots: Vec<Root>,
    pub ignore: Vec<String>,
}
impl Config {
    pub fn root(&self, id: &str) -> Result<&Root> {
        self.roots
            .iter()
            .find(|r| r.id == id)
            .context("Unknown mapping")
    }
    pub fn active(&self) -> bool {
        self.side == self.leader && !self.frozen && self.peer.is_some()
    }
}
#[derive(Clone)]
pub struct App(pub Arc<Inner>);
pub struct Inner {
    pub uploads: Mutex<network::Uploads>,
    pub counts: Mutex<progress::Progress>,
    pub data: PathBuf,
    pub events: broadcast::Sender<String>,
    pub work: Notify,
    pub online: std::sync::atomic::AtomicBool,
    pub config: Mutex<Config>,
    pub gate: tokio::sync::RwLock<()>,
    pub pause_control: tokio::sync::Mutex<()>,
    pub sessions: Mutex<std::collections::HashMap<String, i64>>,
    pub client: Mutex<Option<(String, reqwest::Client)>>,
}
impl std::ops::Deref for App {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}
impl App {
    pub fn db(&self) -> Result<Connection> {
        connect(&self.data)
    }
    pub fn open(data: PathBuf) -> Result<Self> {
        let db = connect(&data)?;
        db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS jobs(seq INTEGER PRIMARY KEY,id TEXT UNIQUE,root TEXT,kind TEXT,path TEXT,body TEXT,status TEXT,bytes INTEGER DEFAULT 0,error TEXT DEFAULT '',again INTEGER DEFAULT 0, UNIQUE(root,kind,path));
        CREATE INDEX IF NOT EXISTS pending ON jobs(kind,status,seq);
        CREATE INDEX IF NOT EXISTS byroot ON jobs(root,kind,seq);
        CREATE VIEW IF NOT EXISTS paused_roots AS
            SELECT json_extract(value,'$.id') AS id
            FROM json_each((SELECT value FROM settings WHERE key='config'),'$.roots')
            WHERE json_extract(value,'$.paused')=1;
        CREATE VIEW IF NOT EXISTS runnable_jobs AS
            SELECT * FROM jobs WHERE status='ready' AND root NOT IN (SELECT id FROM paused_roots);
        CREATE TABLE IF NOT EXISTS pairs(root TEXT,path TEXT,parent TEXT,a TEXT,b TEXT,base TEXT,PRIMARY KEY(root,path));
        CREATE INDEX IF NOT EXISTS directory ON pairs(root,parent);
        CREATE TABLE IF NOT EXISTS totals(root TEXT PRIMARY KEY,a INTEGER DEFAULT 0,b INTEGER DEFAULT 0);
        INSERT OR IGNORE INTO totals SELECT root,count(CASE WHEN json_extract(a,'$.dir')=0 THEN 1 END),count(CASE WHEN json_extract(b,'$.dir')=0 THEN 1 END) FROM pairs GROUP BY root;
        CREATE TRIGGER IF NOT EXISTS add_counts AFTER INSERT ON pairs BEGIN
            INSERT INTO totals VALUES(new.root,coalesce(json_extract(new.a,'$.dir')=0,0),coalesce(json_extract(new.b,'$.dir')=0,0))
            ON CONFLICT(root) DO UPDATE SET a=a+excluded.a,b=b+excluded.b;
        END;
        CREATE TRIGGER IF NOT EXISTS change_counts AFTER UPDATE OF a,b ON pairs BEGIN
            UPDATE totals SET a=a+coalesce(json_extract(new.a,'$.dir')=0,0)-coalesce(json_extract(old.a,'$.dir')=0,0),
              b=b+coalesce(json_extract(new.b,'$.dir')=0,0)-coalesce(json_extract(old.b,'$.dir')=0,0) WHERE root=new.root;
        END;
        CREATE TRIGGER IF NOT EXISTS subtract_counts AFTER DELETE ON pairs BEGIN
            UPDATE totals SET a=a-coalesce(json_extract(old.a,'$.dir')=0,0),b=b-coalesce(json_extract(old.b,'$.dir')=0,0) WHERE root=old.root;
        END;
        CREATE TABLE IF NOT EXISTS marks(root TEXT,path TEXT,side INTEGER,digest TEXT,PRIMARY KEY(root,path,side));
        CREATE TABLE IF NOT EXISTS pages(id TEXT,n INTEGER,body TEXT,stamp INTEGER,PRIMARY KEY(id,n));
        CREATE TABLE IF NOT EXISTS receipts(id TEXT PRIMARY KEY,result TEXT);
        CREATE TABLE IF NOT EXISTS dirty(seq INTEGER PRIMARY KEY AUTOINCREMENT,root TEXT,path TEXT,UNIQUE(root,path));
        CREATE TABLE IF NOT EXISTS history(root TEXT,kind TEXT,done INTEGER,PRIMARY KEY(root,kind));
        CREATE TABLE IF NOT EXISTS completed_files(root TEXT, path TEXT, PRIMARY KEY(root,path));
        CREATE TABLE IF NOT EXISTS completed_counts(root TEXT PRIMARY KEY, files INTEGER NOT NULL);
        CREATE TRIGGER IF NOT EXISTS count_completed AFTER INSERT ON completed_files BEGIN
            INSERT INTO completed_counts VALUES(new.root,1)
                ON CONFLICT(root) DO UPDATE SET files=files+1;
        END;
        CREATE TRIGGER IF NOT EXISTS uncount_completed AFTER DELETE ON completed_files BEGIN
            UPDATE completed_counts SET files=files-1 WHERE root=old.root;
        END;
        CREATE TRIGGER IF NOT EXISTS pending_file AFTER INSERT ON jobs
            WHEN new.kind IN ('sync','conflicts') BEGIN
            DELETE FROM completed_files WHERE root=new.root AND path=new.path;
        END;
        CREATE TRIGGER IF NOT EXISTS retired_file AFTER DELETE ON pairs BEGIN
            DELETE FROM completed_files WHERE root=old.root AND path=old.path;
        END;
        CREATE INDEX IF NOT EXISTS syncing_by_root ON jobs(root)
            WHERE kind='sync' AND (json_extract(body,'$.versions[0].dir')=0
                OR json_extract(body,'$.versions[1].dir')=0);
        UPDATE jobs SET status='ready' WHERE status='running';")?;
        init_sync_bytes(&db)?;
        index::init(&db)?;
        let config = match get(&db, "config")? {
            Some(s) => serde_json::from_str(&s)?,
            None => Config {
                name: String::new(),
                address: String::new(),
                port: std::env::var("TWINSYNC_PORT")
                    .unwrap_or_else(|_| "8743".into())
                    .parse()?,
                peer: None,
                side: 0,
                leader: 0,
                epoch: 0,
                frozen: false,
                roots: vec![],
                ignore: vec![],
            },
        };
        if get(&db, "diagnostics")?.is_none() {
            let key = uid();
            std::fs::write(data.join("diagnostics.token"), &key)?;
            put(&db, "diagnostics", &key)?;
        }
        let app = Self(Arc::new(Inner {
            uploads: Default::default(),
            counts: Default::default(),
            data,
            events: broadcast::channel(512).0,
            work: Notify::new(),
            online: false.into(),
            config: Mutex::new(config),
            gate: Default::default(),
            pause_control: Default::default(),
            sessions: Default::default(),
            client: Default::default(),
        }));
        // Recover a durably accepted save before any job can use the old filters.
        app.apply_pending_ignore()?;
        Ok(app)
    }
    pub fn config(&self) -> Result<Config> {
        Ok(self.config.lock().unwrap().clone())
    }
    pub fn paused(&self, id: &str) -> bool {
        self.config
            .lock()
            .unwrap()
            .roots
            .iter()
            .any(|r| r.id == id && r.paused)
    }
    pub fn checkpoint(&self, id: &str) -> Result<()> {
        ensure!(!self.paused(id), FolderPaused);
        Ok(())
    }
    // Hold the shared authority gate, not its exclusive side: a transfer may
    // be many gigabytes long and needs to observe the pause between chunks.
    pub fn set_paused(&self, id: &str, paused: bool) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let mut c = self.config()?;
        let root = c
            .roots
            .iter_mut()
            .find(|r| r.id == id)
            .context("Unknown mapping")?;
        root.paused = paused;
        put(&tx, "config", &serde_json::to_string(&c)?)?;
        tx.commit()?;
        *self.config.lock().unwrap() = c;
        if paused {
            self.uploads.lock().unwrap().discard_root(id);
        }
        self.signal(id);
        if !paused {
            self.signal("schedule");
            self.signal("pull");
        }
        Ok(())
    }
    pub fn save(&self, c: &Config) -> Result<()> {
        put(&self.db()?, "config", &serde_json::to_string(c)?)?;
        self.publish_config(c);
        Ok(())
    }
    fn publish_config(&self, c: &Config) {
        *self.config.lock().unwrap() = c.clone();
        self.online
            .store(false, std::sync::atomic::Ordering::Release);
        self.signal("config");
    }

    pub fn queue_ignore(&self, rules: Vec<String>) -> Result<()> {
        let _guard = self
            .gate
            .try_read()
            .context("Settings are being applied. Retry when the current change finishes.")?;
        ensure!(self.config()?.active(), "Coordinator only");
        ensure!(rules.len() <= 1000, "Too many patterns");
        index::patterns(&rules)?;
        let db = self.db()?;
        db.busy_timeout(Duration::from_secs(3))?;
        put(&db, PENDING_IGNORE, &serde_json::to_string(&rules)?)
            .context("Could not save patterns. Retry after the database is available")?;
        let app = self.clone();
        tokio::spawn(async move {
            loop {
                let worker = app.clone();
                let result = tokio::task::spawn_blocking(move || {
                    // The exclusive gate drains existing jobs without holding the HTTP request.
                    let _guard = worker.gate.blocking_write();
                    worker.apply_pending_ignore()
                })
                .await;
                match result {
                    Ok(Ok(())) => break,
                    Ok(Err(e)) => warn!("Applying saved ignore patterns failed, retrying: {e:#}"),
                    Err(e) => warn!("Ignore pattern worker failed, retrying: {e}"),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        self.progress("settings");
        Ok(())
    }

    fn apply_pending_ignore(&self) -> Result<()> {
        let mut db = self.db()?;
        let Some(pending) = get(&db, PENDING_IGNORE)? else {
            return Ok(());
        };
        let mut config = self.config()?;
        ensure!(
            config.active(),
            "Pending ignore update requires the coordinator"
        );
        config.ignore = serde_json::from_str(&pending)?;
        let tx = db.transaction()?;
        tx.execute_batch("DELETE FROM jobs WHERE kind!='conflicts'; DELETE FROM marks;")?;
        put(&tx, "config", &serde_json::to_string(&config)?)?;
        tx.execute("DELETE FROM settings WHERE key=?", [PENDING_IGNORE])?;
        tx.commit()?;
        self.publish_config(&config);
        Ok(())
    }
    pub fn signal(&self, topic: &str) {
        let _ = self.events.send(topic.to_string());
        self.work.notify_waiters();
    }
    pub fn progress(&self, root: &str) {
        let _ = self.events.send(root.to_string());
    }
    pub fn connected(&self) -> bool {
        self.online.load(std::sync::atomic::Ordering::Acquire)
    }
}
fn connect(data: &Path) -> Result<Connection> {
    let mut db = Connection::open(data.join("state.sqlite"))?;
    // Read-then-write transactions must not upgrade a stale WAL snapshot.
    db.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
    db.busy_timeout(Duration::from_secs(30))?;
    Ok(db)
}
pub fn get(db: &Connection, k: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT value FROM settings WHERE key=?", [k], |r| r.get(0))
        .optional()?)
}
pub fn put(db: &Connection, k: &str, v: &str) -> Result<()> {
    db.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", (k, v))?;
    Ok(())
}
pub fn enqueue(db: &Connection, root: &str, kind: &str, path: &str, body: &Value) -> Result<()> {
    db.execute("INSERT INTO jobs(id,root,kind,path,body,status) VALUES(?,?,?,?,?,?) ON CONFLICT(root,kind,path) DO UPDATE SET again=(jobs.status='running'),status=CASE WHEN jobs.status='failed' THEN 'ready' ELSE jobs.status END,error='',body=CASE WHEN jobs.body='true' THEN jobs.body ELSE excluded.body END WHERE jobs.kind IN ('folders','files','check')",
    params![uid(),root,kind,path,body.to_string(),if kind=="conflicts"{"manual"}else{"ready"}])?;
    Ok(())
}
#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub bytes: u64,
    pub root: String,
    pub kind: String,
    pub path: String,
    pub body: Value,
}
fn intersects(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|s| s.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|s| s.starts_with('/'))
}
pub fn claim(db: &mut Connection, kind: &str) -> Result<Option<Job>> {
    if !db
        .prepare("SELECT 1 FROM runnable_jobs WHERE kind=?")?
        .exists([kind])?
    {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut busy = vec![];
    if kind == "sync" {
        let mut q =
            tx.prepare("SELECT root,path,body FROM jobs WHERE kind='sync' AND status='running'")?;
        for row in q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (root, path, body) = row?;
            busy.push((root.clone(), path));
            if let Some(to) = serde_json::from_str::<Value>(&body)?["to"].as_str() {
                busy.push((root, to.into()));
            }
        }
    }
    let mut q =
        tx.prepare("SELECT id,root,path,body,bytes FROM runnable_jobs WHERE kind=? ORDER BY seq")?;
    let mut rows = q.query([kind])?;
    let mut next = None;
    while let Some(r) = rows.next()? {
        let j = Job {
            id: r.get(0)?,
            root: r.get(1)?,
            kind: kind.into(),
            path: r.get(2)?,
            body: serde_json::from_str(&r.get::<_, String>(3)?)?,
            bytes: r.get(4)?,
        };
        if busy.iter().any(|(root, p)| {
            root == &j.root
                && (intersects(p, &j.path)
                    || j.body["to"].as_str().is_some_and(|t| intersects(p, t)))
        }) {
            continue;
        }
        next = Some(j);
        break;
    }
    drop(rows);
    drop(q);
    if let Some(j) = &next {
        tx.execute("UPDATE jobs SET status='running' WHERE id=?", [&j.id])?;
    }
    tx.commit()?;
    Ok(next)
}
// Keep folder totals independent of pagination. Never sum the entire inventory
// or reparse every queued job on each chunk notification.
fn init_sync_bytes(db: &Connection) -> Result<()> {
    if db.table_exists(None, "sync_bytes")? {
        return Ok(());
    }
    db.execute_batch("BEGIN IMMEDIATE;
        ALTER TABLE completed_files ADD COLUMN size INTEGER;
        UPDATE completed_files SET size=coalesce((SELECT json_extract(p.a,'$.size')
            FROM pairs p WHERE p.root=completed_files.root AND p.path=completed_files.path),0);
        CREATE TABLE sync_bytes(root TEXT PRIMARY KEY, completed INTEGER DEFAULT 0,
            queued INTEGER DEFAULT 0, staged INTEGER DEFAULT 0);
        CREATE VIEW transfer_sizes AS SELECT id,root,bytes,
            coalesce(json_extract(body,'$.versions[' || json_extract(body,'$.source') || '].size'),0) AS size
            FROM jobs WHERE kind='sync' AND json_extract(body,'$.action') IN ('create','both');
        INSERT INTO sync_bytes(root,completed) SELECT root,sum(size) FROM completed_files GROUP BY root;
        INSERT INTO sync_bytes(root,queued,staged) SELECT root,sum(size),sum(bytes)
            FROM transfer_sizes GROUP BY root
            ON CONFLICT(root) DO UPDATE SET queued=excluded.queued,staged=excluded.staged;

        CREATE TRIGGER size_completed AFTER INSERT ON completed_files BEGIN
            UPDATE completed_files SET size=coalesce((SELECT json_extract(a,'$.size') FROM pairs
                WHERE root=new.root AND path=new.path),0) WHERE rowid=new.rowid AND new.size IS NULL;
            INSERT INTO sync_bytes(root,completed) SELECT root,size FROM completed_files WHERE rowid=new.rowid
                ON CONFLICT(root) DO UPDATE SET completed=completed+excluded.completed;
        END;
        CREATE TRIGGER size_retired AFTER DELETE ON completed_files BEGIN
            UPDATE sync_bytes SET completed=completed-old.size WHERE root=old.root;
        END;
        CREATE TRIGGER size_changed AFTER UPDATE OF size ON completed_files WHEN old.size IS NOT NULL BEGIN
            UPDATE sync_bytes SET completed=completed+new.size-old.size WHERE root=new.root;
        END;
        CREATE TRIGGER size_queued AFTER INSERT ON jobs WHEN new.kind='sync' BEGIN
            INSERT INTO sync_bytes(root,queued,staged) SELECT root,size,bytes FROM transfer_sizes WHERE id=new.id
                ON CONFLICT(root) DO UPDATE SET queued=queued+excluded.queued,staged=staged+excluded.staged;
        END;
        CREATE TRIGGER size_staged AFTER UPDATE OF bytes ON jobs WHEN new.kind='sync' BEGIN
            UPDATE sync_bytes SET staged=staged+new.bytes-old.bytes WHERE root=new.root;
        END;
        CREATE TRIGGER size_dequeued BEFORE DELETE ON jobs WHEN old.kind='sync' BEGIN
            UPDATE sync_bytes SET queued=queued-coalesce((SELECT size FROM transfer_sizes WHERE id=old.id),0),
                staged=staged-old.bytes WHERE root=old.root;
        END;
        COMMIT;")?;
    Ok(())
}

pub fn file_counts(db: &Connection, root: &str) -> Result<(u64, u64)> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT files FROM completed_counts WHERE root=?1),0),
                (SELECT count(*) FROM jobs WHERE root=?1 AND kind='sync' AND
                (json_extract(body,'$.versions[0].dir')=0 OR json_extract(body,'$.versions[1].dir')=0))",
        [root],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub fn finish(db: &mut Connection, j: &Job) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute("DELETE FROM jobs WHERE id=? AND again=0", [&j.id])?;
    tx.execute("UPDATE jobs SET again=0,status='ready' WHERE id=?", [&j.id])?;
    if j.kind == "sync" {
        let source = j.body["source"].as_u64().unwrap_or(0) as usize;
        if j.body["versions"][source]["dir"] == false {
            let path = j.body["to"]
                .as_str()
                .filter(|_| j.body["action"] == "move")
                .unwrap_or(&j.path);
            tx.execute(
                "INSERT OR IGNORE INTO completed_files(root,path,size) VALUES(?,?,?)",
                (
                    &j.root,
                    path,
                    j.body["versions"][source]["size"]
                        .as_u64()
                        .context("Missing file size")?,
                ),
            )?;
        }
    }
    tx.execute(
        "INSERT INTO history VALUES(?,?,1) ON CONFLICT(root,kind) DO UPDATE SET done=done+1",
        (&j.root, &j.kind),
    )?;
    tx.commit()?;
    Ok(())
}
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |p| p.0)
}
