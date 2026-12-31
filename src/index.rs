use std::{
    collections::HashMap,
    fs::{self, Metadata, OpenOptions},
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rusqlite::{params, Connection, OptionalExtension};

use crate::Entry;

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS index_roots(
            mapping TEXT, root BLOB, device INTEGER, inode INTEGER,
            PRIMARY KEY(mapping,root)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS index_items(
            mapping TEXT, root BLOB, folder TEXT, path TEXT, stamp TEXT, hash TEXT,
            PRIMARY KEY(mapping,root,folder,path)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS index_birth(
            mapping TEXT, root BLOB, identity TEXT, created INTEGER,
            PRIMARY KEY(mapping,root,identity)
        ) WITHOUT ROWID;",
    )?;
    Ok(())
}

pub(crate) fn patterns(rules: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for rule in rules {
        let rule = rule.trim_end_matches('/');
        ensure!(!rule.is_empty(), "empty ignore rule");
        builder.add(
            GlobBuilder::new(rule)
                .literal_separator(true)
                .case_insensitive(true)
                .build()?,
        );
    }
    Ok(builder.build()?)
}

fn ignored(path: &Path, rules: &GlobSet) -> bool {
    path.ancestors().any(|part| {
        let Some(name) = part.file_name() else {
            return false;
        };
        name.as_bytes()
            .get(..b".twinsync".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b".twinsync"))
            || matches!(
                name.to_str(),
                Some(
                    "#recycle"
                        | ".synology-photo-sync"
                        | "#snapshot"
                        | "@eaDir"
                        | "@tmp"
                        | "@SynoResource"
                        | ".Trash"
                        | ".Trashes"
                        | "$RECYCLE.BIN"
                )
            )
            || rules.is_match(part)
            || rules.is_match(name)
    })
}

fn nanos(time: SystemTime) -> Option<i64> {
    let n = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    n.try_into().ok()
}

fn stamp(m: &Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}

fn identity(m: &Metadata) -> String {
    // Without a birth time, prefer losing an override on edit to reusing it for a recycled inode.
    match m.created().ok().and_then(nanos) {
        Some(birth) => format!("{}:{}:b{birth}", m.dev(), m.ino()),
        None => format!("{}:{}:c{}:{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
    }
}

fn validate(path: &str) -> Result<()> {
    ensure!(
        path.is_empty() || path.split('/').all(|s| !matches!(s, "" | "." | "..")),
        "invalid relative path: {path}"
    );
    Ok(())
}

fn directory(root: &Path, folder: &str) -> Result<Option<Metadata>> {
    validate(folder)?;
    let mut current = root.to_owned();
    let mut metadata = fs::symlink_metadata(root).context("mapped root unavailable")?;
    ensure!(metadata.is_dir(), "not a directory: {}", root.display());
    for part in Path::new(folder).components() {
        current.push(part);
        metadata = match fs::symlink_metadata(&current) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let parent = current.parent().context("missing parent")?;
                ensure!(
                    stamp(&metadata) == stamp(&fs::symlink_metadata(parent)?),
                    "parent changed during lookup"
                );
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        ensure!(metadata.is_dir(), "not a directory: {}", current.display());
    }
    Ok(Some(metadata))
}

fn visit(
    root: &Path,
    folder: &str,
    rules: &GlobSet,
    mut discovery: Option<&mut dyn FnMut()>,
    mut accept: impl FnMut(String, Metadata) -> Result<()>,
) -> Result<()> {
    ensure!(
        !ignored(Path::new(folder), rules),
        "excluded folder: {folder}"
    );
    let Some(before) = directory(root, folder)? else {
        ensure!(
            discovery.is_none(),
            "folder disappeared during discovery: {folder}"
        );
        return Ok(());
    };
    let path = root.join(folder);
    for child in fs::read_dir(&path).with_context(|| format!("reading {}", path.display()))? {
        let child = child?;
        let relative = PathBuf::from(folder).join(child.file_name());
        if ignored(&relative, rules) {
            continue;
        }
        let kind = child.file_type()?;
        if kind.is_file() {
            if let Some(count) = &mut discovery {
                count();
                continue;
            }
        } else if !kind.is_dir() {
            continue;
        }
        let m = child.metadata()?;
        ensure!(m.file_type() == kind, "entry changed during enumeration");
        let relative = relative.to_str().context("unsupported non-UTF-8 path")?;
        accept(relative.to_owned(), m).with_context(|| format!("indexing {relative}"))?;
    }
    ensure!(
        stamp(&before) == stamp(&fs::symlink_metadata(&path)?),
        "directory changed during enumeration: {folder}"
    );
    Ok(())
}

#[cfg(test)]
fn folders(root: &Path, ignore: &[String]) -> Result<Vec<String>> {
    folders_until_pause(root, ignore, &|| Ok(()), &mut |_, _| {})
}

pub fn folders_until_pause(
    root: &Path,
    ignore: &[String],
    checkpoint: &dyn Fn() -> Result<()>,
    report: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<String>> {
    let rules = patterns(ignore)?;
    let mut result = vec![String::new()];
    let mut next = 0;
    let mut files = 0;
    while next < result.len() {
        checkpoint()?;
        let folder = result[next].clone();
        let start = result.len();
        visit(
            root,
            &folder,
            &rules,
            Some(&mut || {
                files += 1;
                report(files, None)
            }),
            |relative, _| {
                result.push(relative);
                Ok(())
            },
        )?;
        result[start..].sort_unstable();
        next += 1;
    }
    report(files, Some(files));
    Ok(result)
}

fn digest(
    path: &Path,
    expected: &str,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    use std::io::Read;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let start = file.metadata()?;
    ensure!(
        start.is_file() && stamp(&start) == expected,
        "file changed before hashing"
    );
    let mut hasher = blake3::Hasher::new();
    let mut bytes = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        checkpoint()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        bytes += n as u64;
    }
    ensure!(
        bytes == start.len() && stamp(&file.metadata()?) == expected,
        "file changed during hashing"
    );
    Ok(hasher.finalize().to_hex().to_string())
}

pub fn remember(db: &Connection, id: &str, root: &Path, entry: &Entry) -> Result<()> {
    validate(&entry.path)?;
    let relative = Path::new(&entry.path);
    let parent = relative.parent().context("expected a child path")?;
    directory(root, parent.to_str().context("invalid path")?)?.context("missing parent")?;
    let m = fs::symlink_metadata(root.join(relative))?;
    ensure!(
        if entry.dir {
            m.is_dir()
        } else {
            m.is_file() && m.len() == entry.size
        },
        "installed entry changed"
    );
    db.execute(
        "INSERT OR REPLACE INTO index_birth VALUES (?1,?2,?3,?4)",
        params![id, root.as_os_str().as_bytes(), identity(&m), entry.created],
    )?;
    Ok(())
}

#[cfg(test)]
fn scan(
    db: &mut Connection,
    id: &str,
    root: &Path,
    folder: &str,
    ignore: &[String],
    verify: bool,
) -> Result<Vec<Entry>> {
    scan_until_pause(db, id, root, folder, ignore, verify, &mut |_, _| Ok(()))
}

pub fn scan_until_pause(
    db: &mut Connection,
    id: &str,
    root: &Path,
    folder: &str,
    ignore: &[String],
    verify: bool,
    report: &mut dyn FnMut(u64, u64) -> Result<()>,
) -> Result<Vec<Entry>> {
    let rules = patterns(ignore)?;
    let key = root.as_os_str().as_bytes();
    let mapped = directory(root, "")?.context("missing mapped root")?;
    let device = mapped.dev() as i64;
    let inode = mapped.ino() as i64;
    db.execute(
        "INSERT OR IGNORE INTO index_roots VALUES (?1,?2,?3,?4)",
        params![id, key, device, inode],
    )?;
    ensure!(
        db.query_row(
            "SELECT device=?3 AND inode=?4 FROM index_roots WHERE mapping=?1 AND root=?2",
            params![id, key, device, inode],
            |row| row.get::<_, bool>(0)
        )?,
        "mapped root replaced or unmounted"
    );

    let mut old = db
        .prepare(
            "SELECT path,stamp,hash FROM index_items WHERE mapping=?1 AND root=?2 AND folder=?3",
        )?
        .query_map(params![id, key, folder], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut entries = Vec::new();
    let mut updates = Vec::new();
    let before = directory(root, folder)?.as_ref().map(stamp);
    let mut children = Vec::new();
    let mut total = 0;
    visit(root, folder, &rules, None, |path, m| {
        total += u64::from(m.is_file());
        children.push((path, m));
        Ok(())
    })?;
    let mut done = 0;
    report(done, total)?;
    {
        let mut birth = db.prepare(
            "SELECT created FROM index_birth WHERE mapping=?1 AND root=?2 AND identity=?3",
        )?;
        for (path, m) in children {
            let current = stamp(&m);
            let cached = old.remove(&path).filter(|(s, _)| *s == current);
            let dir = m.is_dir();
            let hash = if dir {
                String::new()
            } else if let Some((_, hash)) = cached.as_ref().filter(|_| !verify) {
                hash.clone()
            } else {
                digest(&root.join(&path), &current, &mut || report(done, total))?
            };
            let created = birth
                .query_row(params![id, key, identity(&m)], |row| {
                    row.get::<_, Option<i64>>(0)
                })
                .optional()?
                .unwrap_or_else(|| {
                    m.created()
                        .ok()
                        .and_then(nanos)
                        .map(|t| t.div_euclid(1_000_000))
                });
            ensure!(
                stamp(&fs::symlink_metadata(root.join(&path))?) == current,
                "entry changed while indexing"
            );
            if cached.as_ref().is_none_or(|(_, h)| *h != hash) {
                updates.push((entries.len(), current));
            }
            entries.push(Entry {
                path,
                dir,
                size: if dir { 0 } else { m.len() },
                created,
                modified: m
                    .modified()
                    .ok()
                    .and_then(nanos)
                    .map(|t| t.div_euclid(1_000_000)),
                hash,
            });
            done += u64::from(!dir);
            report(done, total)?;
        }
    }
    ensure!(
        before == directory(root, folder)?.as_ref().map(stamp),
        "directory changed during scan: {folder}"
    );
    let after = fs::symlink_metadata(root)?;
    ensure!(
        after.dev() == mapped.dev() && after.ino() == mapped.ino(),
        "mapped root changed"
    );
    // Keep the writer lock out of filesystem enumeration and hashing.
    if !updates.is_empty() || !old.is_empty() {
        let tx = db.transaction()?;
        {
            let mut put =
                tx.prepare("INSERT OR REPLACE INTO index_items VALUES (?1,?2,?3,?4,?5,?6)")?;
            for (i, current) in updates {
                let entry = &entries[i];
                put.execute(params![id, key, folder, entry.path, current, entry.hash])?;
            }
            let mut remove = tx.prepare(
                "DELETE FROM index_items WHERE mapping=?1 AND root=?2 AND folder=?3 AND path=?4",
            )?;
            for path in old.keys() {
                remove.execute(params![id, key, folder, path])?;
            }
        }
        tx.commit()?;
    }
    entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};

    fn setup() -> (tempfile::TempDir, Connection) {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        (tempfile::tempdir_in(".").unwrap(), db)
    }

    #[test]
    #[ignore = "creates 300,000 temporary files"]
    fn library_scale() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("library");
        let mut db = Connection::open(tmp.path().join("index.sqlite"))?;
        init(&db)?;
        for n in 0..300 {
            let dir = root.join(n.to_string());
            fs::create_dir_all(&dir)?;
            for i in 0..1000 {
                fs::write(dir.join(i.to_string()), b"small file")?;
            }
        }
        for pass in 1..=2 {
            let start = std::time::Instant::now();
            let mut count = 0;
            for folder in folders(&root, &[])? {
                count += scan(&mut db, "scale", &root, &folder, &[], false)?
                    .into_iter()
                    .filter(|e| !e.dir)
                    .count();
            }
            assert_eq!(count, 300_000);
            eprintln!("300,000 files, pass {pass}: {:?}", start.elapsed());
        }
        Ok(())
    }

    #[test]
    fn discovers_parents_before_children_and_scans_one_level() -> Result<()> {
        let (tmp, mut db) = setup();
        let root = tmp.path();
        for dir in [
            "a/empty",
            "a/raw",
            "b",
            "#recycle",
            "@eaDir",
            ".twinsync-stage",
            ".TwinSync",
            "cache",
        ] {
            fs::create_dir_all(root.join(dir))?;
        }
        fs::write(root.join("a/photo"), b"abc")?;
        fs::write(root.join("a/notes.tmp"), b"ignored")?;
        symlink(root, root.join("link"))?;
        let _socket = UnixListener::bind(root.join("socket"))?;
        let rules = ["*.tmp".into(), "a/raw/".into(), "cache".into()];
        assert_eq!(folders(root, &rules)?, ["", "a", "b", "a/empty"]);
        let top = scan(&mut db, "id", root, "", &rules, false)?;
        assert_eq!(
            top.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(top
            .iter()
            .all(|e| e.dir && e.hash.is_empty() && e.size == 0));
        let items = scan(&mut db, "id", root, "a", &rules, false)?;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, "a/empty");
        assert_eq!(items[1].path, "a/photo");
        assert_eq!(items[1].hash, blake3::hash(b"abc").to_hex().as_str());
        assert!(scan(&mut db, "id", root, "a/empty", &rules, false)?.is_empty());
        assert!(scan(&mut db, "id", root, "gone", &rules, false)?.is_empty());
        for bad in ["a/raw", "../escape", "link", "/absolute", "a/photo"] {
            assert!(scan(&mut db, "id", root, bad, &rules, false).is_err());
        }
        Ok(())
    }

    #[test]
    fn reuses_only_matching_stamps_and_verify_bypasses_cache() -> Result<()> {
        let (tmp, mut db) = setup();
        let root = tmp.path();
        let file = root.join("photo");
        fs::write(&file, b"abc")?;
        let read = |db: &mut Connection, verify| -> Result<Entry> {
            Ok(scan(db, "id", root, "", &[], verify)?.remove(0))
        };
        let original = read(&mut db, false)?;
        db.execute("UPDATE index_items SET hash='sentinel'", [])?;
        assert_eq!(read(&mut db, false)?.hash, "sentinel");
        assert_eq!(read(&mut db, true)?, original);
        assert_eq!(read(&mut db, false)?, original);
        let replacement = root.join("new");
        fs::write(&replacement, b"xyz")?;
        fs::File::open(&replacement)?.set_modified(file.metadata()?.modified()?)?;
        fs::rename(replacement, file)?;
        assert_eq!(
            read(&mut db, false)?.hash,
            blake3::hash(b"xyz").to_hex().as_str()
        );
        Ok(())
    }

    #[test]
    fn logical_birth_follows_identity_not_path_or_mapping() -> Result<()> {
        let (tmp, mut db) = setup();
        let root = tmp.path();
        fs::write(root.join("photo"), b"abc")?;
        let mut source = scan(&mut db, "id", root, "", &[], false)?.remove(0);
        source.created = Some(123);
        remember(&db, "id", root, &source)?;
        assert_eq!(scan(&mut db, "id", root, "", &[], false)?, [source.clone()]);
        assert_ne!(
            scan(&mut db, "other", root, "", &[], false)?[0].created,
            source.created
        );
        fs::rename(root.join("photo"), root.join("moved"))?;
        fs::write(root.join("photo"), b"abc")?;
        let items = scan(&mut db, "id", root, "", &[], false)?;
        if root.join("moved").metadata()?.created().is_ok() {
            assert_eq!(items[0].created, source.created);
        }
        assert_ne!(items[1].created, source.created);
        Ok(())
    }

    #[test]
    fn missing_or_replaced_root_never_confirms_deletions() -> Result<()> {
        let (tmp, mut db) = setup();
        let root = tmp.path().join("share");
        fs::create_dir(&root)?;
        fs::write(root.join("photo"), b"abc")?;
        let original = scan(&mut db, "id", &root, "", &[], false)?;
        let away = tmp.path().join("away");
        fs::rename(&root, &away)?;
        assert!(scan(&mut db, "id", &root, "", &[], false).is_err());
        fs::create_dir(&root)?;
        assert!(scan(&mut db, "id", &root, "", &[], false).is_err());
        fs::remove_dir(&root)?;
        fs::rename(away, &root)?;
        assert_eq!(scan(&mut db, "id", &root, "", &[], false)?, original);
        Ok(())
    }
}
