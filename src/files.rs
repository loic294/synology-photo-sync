use crate::Entry;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd, IntoRawFd},
    },
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[cfg(test)]
thread_local! {
    static REJECT_SWAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const STORE: &str = ".twinsync";
const MAX_CHUNK: usize = 16 * 1024 * 1024;

fn checked(rc: libc::c_int) -> io::Result<libc::c_int> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

// Keep the parent pinned: checking a pathname and later reopening it by name
// would allow a concurrently replaced ancestor to redirect the operation.
struct Slot {
    parent: File,
    name: CString,
}

impl Slot {
    fn at(parent: File, name: &str) -> Result<Self> {
        Ok(Self {
            parent,
            name: CString::new(name)?,
        })
    }

    fn mapped(root: &Path, path: &str) -> Result<Self> {
        let mut parent = root_dir(root)?;
        let mut parts = path.split('/').peekable();
        loop {
            let name = parts.next().context("empty path")?;
            ensure!(
                !name.to_ascii_lowercase().starts_with(STORE)
                    && !matches!(
                        name,
                        "" | "."
                            | ".."
                            | "#recycle"
                            | "#snapshot"
                            | "@eaDir"
                            | "@tmp"
                            | "@SynoResource"
                            | ".Trash"
                            | ".Trashes"
                            | "$RECYCLE.BIN"
                            | ".synology-photo-sync"
                    ),
                "invalid or reserved path component"
            );
            let slot = Self::at(parent, name)?;
            if parts.peek().is_none() {
                return Ok(slot);
            }
            parent = slot.open(libc::O_DIRECTORY)?;
        }
    }

    fn open(&self, flags: i32) -> io::Result<File> {
        // SAFETY: parent and the NUL-terminated single component live through
        // openat; only a successful, newly owned descriptor becomes a File.
        unsafe {
            let fd = checked(libc::openat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                0o600 as libc::c_int,
            ))?;
            Ok(File::from_raw_fd(fd))
        }
    }

    fn existing(&self) -> Result<Option<File>> {
        match self.open(libc::O_RDONLY) {
            Ok(f) => {
                let meta = f.metadata()?;
                ensure!(
                    meta.is_dir() || meta.is_file(),
                    "not a regular file or directory"
                );
                Ok(Some(f))
            }

            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn revalidate(&self, snapshot: &Metadata) -> Result<()> {
        ensure!(
            identity(&self.open(libc::O_RDONLY)?.metadata()?) == identity(snapshot),
            "entry changed since verification"
        );
        Ok(())
    }

    fn mkdir(&self, mode: libc::mode_t) -> io::Result<()> {
        let rc = unsafe { libc::mkdirat(self.parent.as_raw_fd(), self.name.as_ptr(), mode) };
        match checked(rc) {
            Ok(_) => self.parent.sync_all(),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                self.open(libc::O_DIRECTORY)?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn unlink(&self, dir: bool) -> Result<()> {
        let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
        checked(unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), flags) })?;
        self.parent.sync_all()?;
        Ok(())
    }

    fn rename_to(&self, to: &Slot, exchange: bool) -> io::Result<()> {
        #[cfg(test)]
        if exchange && REJECT_SWAP.get() {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let (a, b) = (self.parent.as_raw_fd(), to.parent.as_raw_fd());
        let (src, dst) = (self.name.as_ptr(), to.name.as_ptr());
        // Do not emulate these operations with check-then-overwrite on older
        // kernels/filesystems. Unsupported operations must fail closed.
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            let flags = if exchange {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            };
            libc::syscall(libc::SYS_renameat2, a, src, b, dst, flags) as i32
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            let flags = if exchange {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            };
            libc::renameatx_np(a, src, b, dst, flags)
        };
        checked(rc).map(|_| ())
    }

    fn sync_move(&self, to: &Slot) -> Result<()> {
        to.parent
            .sync_all()
            .context("Flush destination directory after rename")?;
        self.parent
            .sync_all()
            .context("Flush source directory after rename")?;
        Ok(())
    }

    fn move_to(&self, to: &Slot) -> Result<()> {
        self.rename_to(to, false)
            .context("Rename without overwriting")?;
        self.sync_move(to)
    }
}

fn root_dir(root: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?)
}

fn store(root: &Path) -> Result<File> {
    let slot = Slot::at(root_dir(root)?, STORE)?;
    slot.mkdir(0o700)?;
    let dir = slot.open(libc::O_DIRECTORY)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.uid() == unsafe { libc::geteuid() },
        ".twinsync must be owned by the TwinSync package account"
    );
    ensure!(
        meta.dev() == slot.parent.metadata()?.dev(),
        ".twinsync must be on the mapped filesystem"
    );
    Ok(dir)
}

// Use the pinned directory for enumeration too. Stop at the first entry
// when checking whether moving a directory would include unchecked children.
fn names(dir: &File, first_only: bool) -> Result<Vec<String>> {
    let fd = dir.try_clone()?.into_raw_fd();
    let mut result = Vec::new();
    unsafe {
        let stream = libc::fdopendir(fd);
        if stream.is_null() {
            let err = io::Error::last_os_error();
            drop(File::from_raw_fd(fd));
            return Err(err.into());
        }
        loop {
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            *errno = 0;
            let row = libc::readdir(stream);
            if row.is_null() {
                let error = (*errno != 0).then(io::Error::last_os_error);
                libc::closedir(stream);
                if let Some(e) = error {
                    return Err(e.into());
                }
                return Ok(result);
            }
            let name = CStr::from_ptr((*row).d_name.as_ptr()).to_string_lossy();
            if name != "." && name != ".." {
                result.push(name.into_owned());
                if first_only {
                    libc::closedir(stream);
                    return Ok(result);
                }
            }
        }
    }
}

fn identity(m: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

fn verify(file: &File, entry: &Entry) -> Result<String> {
    let before = file.metadata()?;
    if entry.dir {
        ensure!(before.is_dir(), "directory expected");
        return Ok(String::new());
    }
    ensure!(
        before.is_file() && before.len() == entry.size,
        "file size or type changed"
    );
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file)?;
    let hash = hasher.finalize().to_hex().to_string();
    ensure!(
        hash == entry.hash && identity(&before) == identity(&file.metadata()?),
        "file changed or digest mismatch"
    );
    Ok(hash)
}

fn checked_source(file: &File, entry: &Entry) -> Result<()> {
    verify(file, entry)?;
    if entry.dir {
        ensure!(names(file, true)?.is_empty(), "directory is not empty");
    }
    Ok(())
}

pub fn absent(root: &Path, path: &str) -> Result<()> {
    match Slot::mapped(root, path) {
        Ok(slot) => ensure!(slot.existing()?.is_none(), "source path recreated"),
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

pub fn verify_move(root: &Path, old: &Entry, to: &str) -> Result<()> {
    absent(root, &old.path)?;
    checked_source(&Slot::mapped(root, to)?.open(0)?, old)
}

// A plain unlink by a package daemon does not guarantee DSM recycling. Only
// use an existing, accessible share bin, after the private backup is durable.
pub fn recycle(root: &Path, id: &str) -> Result<()> {
    let mut components = root.components();
    if components.next() != Some(std::path::Component::RootDir) {
        return Ok(());
    }
    let Some(volume) = components.next() else {
        return Ok(());
    };
    let Some(share) = components.next() else {
        return Ok(());
    };
    if volume
        .as_os_str()
        .to_string_lossy()
        .strip_prefix("volume")
        .is_none_or(|n| n.parse::<u32>().is_err())
    {
        return Ok(());
    }
    let share = Path::new("/").join(volume).join(share);
    let bin = Slot::at(root_dir(&share)?, "#recycle")?;
    let dir = match bin.open(libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(())
        }
        Err(e) => return Err(e.into()),
    };
    let op = Operation::new(root, id)?;
    let Some(journal) = op.saved()? else {
        return Ok(());
    };
    let name = Path::new(&journal.old.path)
        .file_name()
        .context("Invalid saved path")?
        .to_string_lossy();
    let slot = Slot::at(dir, &format!("TwinSync-{id}-{name}"))?;
    op.data.move_to(&slot)?;
    op.journal.unlink(false)
}

pub fn preview_source(root: &Path, path: &str) -> Result<(File, Option<File>)> {
    let source = Slot::mapped(root, path)?;
    let file = source.open(libc::O_RDONLY)?;
    ensure!(file.metadata()?.is_file(), "Expected regular media file");
    let modified = file.metadata()?.modified()?;
    // Only inspect known DSM sidecars after opening the original with the
    // normal mapping checks. Never follow symlinks into another directory.
    let sidecar = || -> Result<Option<File>> {
        let ea = Slot::at(source.parent, "@eaDir")?.open(libc::O_DIRECTORY)?;
        let folder = Slot {
            parent: ea,
            name: source.name,
        }
        .open(libc::O_DIRECTORY)?;
        for name in [
            "SYNOPHOTO_THUMB_SM.jpg",
            "SYNOPHOTO_THUMB_M.jpg",
            "SYNOVIDEO_VIDEO_SCREENSHOT.jpg",
            "SYNOFILE_THUMB_M.jpg",
            "SYNOPHOTO_THUMB_S.jpg",
        ] {
            if let Some(thumb) = Slot::at(folder.try_clone()?, name)?.existing()? {
                let meta = thumb.metadata()?;
                if meta.is_file() && meta.len() > 0 && meta.modified()? >= modified {
                    return Ok(Some(thumb));
                }
            }
        }
        Ok(None)
    };
    let cached = match sidecar() {
        Ok(value) => value,
        Err(error) => {
            if error
                .downcast_ref::<io::Error>()
                .is_none_or(|e| e.kind() != io::ErrorKind::NotFound)
            {
                tracing::debug!("DSM thumbnail unavailable: {error:#}");
            }
            None
        }
    };
    Ok((file, cached))
}

pub fn read(root: &Path, entry: &Entry, offset: u64, len: usize) -> Result<Vec<u8>> {
    ensure!(
        !entry.dir && offset <= entry.size && len <= MAX_CHUNK,
        "invalid file range"
    );
    let file = Slot::mapped(root, &entry.path)?.open(libc::O_RDONLY)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.len() == entry.size,
        "source changed"
    );
    if let Some(ms) = entry.modified {
        let actual = before.mtime() * 1000 + before.mtime_nsec() / 1_000_000;
        ensure!(actual == ms, "source changed");
    }
    let mut bytes = vec![0; len.min((entry.size - offset) as usize)];
    file.read_exact_at(&mut bytes, offset)?;
    ensure!(
        identity(&before) == identity(&file.metadata()?),
        "source changed during read"
    );
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
struct Journal {
    old: Entry,
    // The stage itself becomes the backup in an atomic exchange. Its inode
    // distinguishes a crash before publication from a crash immediately after.
    incoming: Option<(u64, Entry)>,
}

struct Operation {
    data: Slot,
    journal: Slot,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Operation {
    fn new(root: &Path, id: &str) -> Result<Self> {
        Self::in_store(Uuid::parse_str(id)?, store(root)?)
    }

    fn in_store(id: Uuid, dir: File) -> Result<Self> {
        static LOCKS: [Mutex<()>; 256] = [const { Mutex::new(()) }; 256];
        let guard = LOCKS[id.as_bytes()[0] as usize]
            .lock()
            .map_err(|_| anyhow::anyhow!("operation lock poisoned"))?;
        Ok(Self {
            data: Slot::at(dir.try_clone()?, &format!("{id}.part"))?,
            journal: Slot::at(dir, &format!("{id}.json"))?,
            _guard: guard,
        })
    }

    fn load(&self) -> Result<Option<Journal>> {
        self.journal
            .existing()?
            .map(|f| Ok(serde_json::from_reader(f.take(65536))?))
            .transpose()
    }

    fn record(&self, old: &Entry, incoming: Option<(u64, Entry)>) -> Result<()> {
        let tmp = Slot::at(
            self.journal.parent.try_clone()?,
            &format!("{}.tmp", Uuid::new_v4()),
        )?;
        let mut file = tmp.open(libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        let result = (|| {
            serde_json::to_writer(
                &mut file,
                &Journal {
                    old: old.clone(),
                    incoming,
                },
            )?;
            file.sync_all().context("Flush recovery record")?;
            tmp.move_to(&self.journal)
                .context("Publish recovery record")
        })();
        if result.is_err() {
            let _ = tmp.unlink(false);
        }
        result
    }

    fn saved(&self) -> Result<Option<Journal>> {
        let Some(journal) = self.load()? else {
            return Ok(None);
        };
        let Some(data) = self.data.existing()? else {
            return Ok(None);
        };
        let inode = data.metadata()?.ino();
        Ok((!matches!(&journal.incoming, Some((n, _)) if *n == inode)).then_some(journal))
    }

    // On filesystems without exchange, .incoming holds the verified new file
    // until .part holds the original. Every step uses no-replace, including rollback.
    fn publish_reserved(
        &self,
        incoming: &Slot,
        target: &Slot,
        old: &Entry,
        meta: &Metadata,
    ) -> Result<()> {
        let install = (|| -> Result<()> {
            if let Some(saved) = self.data.existing()? {
                verify(&saved, old).context("Verify interrupted replacement backup")?;
                ensure!(
                    target.existing()?.is_none(),
                    "Destination recreated during replacement"
                );
            } else {
                let current = target.open(0).context("Open original for replacement")?;
                let snapshot = current.metadata()?;
                verify(&current, old).context("Recheck original before backup")?;
                target.revalidate(&snapshot)?;
                target
                    .move_to(&self.data)
                    .context("Reserve original in Recovery")?;
                ensure!(
                    self.data.open(0)?.metadata()?.ino() == snapshot.ino(),
                    "Unexpected displaced file"
                );
            }
            incoming.revalidate(meta)?;
            incoming.move_to(target)
        })();
        if let Err(error) = install {
            if target.existing()?.is_none() && self.data.existing()?.is_some() {
                verify(&self.data.open(0)?, old).context("Verify backup before rollback")?;
                self.data.move_to(target).with_context(|| {
                    format!("Cannot restore original after failed installation: {error:#}")
                })?;
            }
            return Err(error.context("Publish replacement without overwriting"));
        }
        Ok(())
    }
}

pub fn resume(root: &Path, id: &str, checkpoint: Option<u64>) -> Result<u64> {
    let op = Operation::new(root, id)?;
    if let Some(j) = op.load()? {
        return Ok(j.incoming.context("not a transfer")?.1.size);
    }
    let Some(file) = op.data.existing()? else {
        return Ok(0);
    };
    let meta = file.metadata()?;
    // A crash can leave a partially written batch past the last durable receipt.
    // Never trim a journaled replacement or a file linked outside staging.
    if let Some(saved) = checkpoint.filter(|&saved| saved < meta.len()) {
        let stage = op.data.open(libc::O_WRONLY)?;
        let current = stage.metadata()?;
        ensure!(
            current.is_file()
                && current.nlink() == 1
                && current.uid() == unsafe { libc::geteuid() }
                && identity(&current) == identity(&meta),
            "Invalid partial batch"
        );
        stage.set_len(saved)?;
        return Ok(saved);
    }
    Ok(meta.len())
}

pub fn append(root: &Path, id: &str, offset: u64, data: &[u8]) -> Result<Duration> {
    append_batch(root, id, offset, &[data])
}

pub fn append_batch(
    root: &Path,
    id: &str,
    offset: u64,
    parts: &[impl AsRef<[u8]>],
) -> Result<Duration> {
    let size = parts.iter().map(|part| part.as_ref().len()).sum::<usize>();
    ensure!(size <= MAX_CHUNK, "batch too large");
    let op = Operation::new(root, id)?;
    if let Some(j) = op.load()? {
        ensure!(
            offset == 0 && size == 0 && j.incoming.is_some_and(|(_, new)| new.size == 0),
            "operation already journaled"
        );
        return Ok(Duration::ZERO);
    }
    let mut file = op
        .data
        .open(libc::O_APPEND | libc::O_WRONLY | libc::O_CREAT)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.len() == offset,
        "invalid stage or offset"
    );
    for part in parts {
        file.write_all(part.as_ref())?;
    }
    let flush = Instant::now();
    file.sync_data()?;
    Ok(flush.elapsed())
}

pub fn commit(root: &Path, id: &str, entry: &Entry, old: Option<&Entry>) -> Result<String> {
    let target = Slot::mapped(root, &entry.path).context("Open destination directory")?;
    ensure!(
        old.is_none_or(|e| e.path == entry.path && e.dir == entry.dir),
        "path or type collision"
    );
    if entry.dir {
        Uuid::parse_str(id)?;
        if old.is_some() {
            verify(&target.open(libc::O_DIRECTORY)?, entry)?;
        } else {
            target.mkdir(0o777)?;
        }
        return Ok(String::new());
    }
    let op = Operation::new(root, id)?;
    let journal = op.load().context("Read replacement journal")?;
    let reserved = Slot::at(op.data.parent.try_clone()?, &format!("{id}.incoming"))?;
    let pending = if journal.is_some() {
        reserved.existing()?
    } else {
        None
    };
    let resuming = pending.is_some();
    let stage = match pending.or(op.data.existing()?) {
        Some(file) => file,
        None if old.is_none() && target.existing()?.is_some() => {
            return verify(&target.open(0)?, entry)
        }
        None if entry.size == 0 && journal.is_none() => {
            op.data.open(libc::O_CREAT | libc::O_EXCL)?
        }
        None => anyhow::bail!("missing stage"),
    };
    let meta = stage.metadata()?;
    if let Some(j) = &journal {
        let (inode, next) = j.incoming.as_ref().context("not a transfer")?;
        ensure!(next == entry && old == Some(&j.old), "operation mismatch");
        ensure!(
            !resuming || *inode == meta.ino(),
            "Reserved replacement changed"
        );
        if *inode != meta.ino() {
            verify(&stage, &j.old)?;
            return verify(&target.open(0)?, entry);
        }
    }
    ensure!(meta.nlink() == 1, "invalid stage");
    let started = Instant::now();
    let hash = verify(&stage, entry).context("Verify incoming file")?;
    let verify_time = started.elapsed();
    let flush = Instant::now();
    stage.sync_all().context("Flush verified incoming file")?;
    let flush_time = flush.elapsed();
    let mut old_verify = Duration::ZERO;
    if resuming {
        op.publish_reserved(&reserved, &target, old.context("Missing original")?, &meta)?;
    } else if let Some(old) = old {
        let current = target.open(0).context("Open existing destination")?;
        let snapshot = current.metadata()?;
        let started = Instant::now();
        verify(&current, old).context("Verify existing destination")?;
        old_verify = started.elapsed();
        if journal.is_none() {
            op.record(old, Some((meta.ino(), entry.clone())))
                .context("Prepare recovery record")?;
        }
        op.data.revalidate(&meta)?;
        target.revalidate(&snapshot)?;
        match op.data.rename_to(&target, true) {
            Ok(()) => op.data.sync_move(&target)?,
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EINVAL | libc::EOPNOTSUPP | libc::ENOSYS)
                ) =>
            {
                tracing::info!(
                    job = id,
                    "Atomic exchange unsupported ({e}); using journaled replacement"
                );
                op.data
                    .move_to(&reserved)
                    .context("Reserve incoming replacement")?;
                let incoming = reserved.open(0)?;
                let reserved_meta = incoming.metadata()?;
                ensure!(
                    reserved_meta.ino() == meta.ino() && reserved_meta.nlink() == 1,
                    "Incoming file changed during reservation"
                );
                verify(&incoming, entry).context("Verify reserved replacement")?;
                op.publish_reserved(&reserved, &target, old, &reserved_meta)?;
            }
            Err(e) => return Err(e).context("Exchange incoming and existing files"),
        }
        ensure!(
            op.data.open(0)?.metadata()?.ino() == snapshot.ino(),
            "unexpected displaced file"
        );
    } else if let Some(current) = target.existing()? {
        verify(&current, entry)?;
        op.data.unlink(false)?;
    } else {
        op.data.revalidate(&meta)?;
        op.data.move_to(&target)?;
    }
    tracing::info!(
        job = id,
        bytes = entry.size,
        verify_us = verify_time.as_micros() as u64,
        old_verify_us = old_verify.as_micros() as u64,
        final_flush_us = flush_time.as_micros() as u64,
        "Destination verification"
    );
    Ok(hash)
}

pub fn delete(root: &Path, id: &str, old: &Entry) -> Result<()> {
    let target = Slot::mapped(root, &old.path)?;
    let op = Operation::new(root, id)?;
    let previous = op.load()?;
    if let Some(j) = &previous {
        ensure!(j.old == *old && j.incoming.is_none(), "operation mismatch");
        if let Some(saved) = op.data.existing()? {
            ensure!(target.existing()?.is_none(), "path recreated");
            return checked_source(&saved, old);
        }
    }
    let file = target.open(0)?;
    let snapshot = file.metadata()?;
    checked_source(&file, old)?;
    if previous.is_none() {
        ensure!(op.data.existing()?.is_none(), "operation in use");
        op.record(old, None)?;
    }
    target.revalidate(&snapshot)?;
    target.move_to(&op.data)?;
    ensure!(
        op.data.open(0)?.metadata()?.ino() == file.metadata()?.ino(),
        "unexpected displaced file"
    );
    Ok(())
}

pub fn rename(root: &Path, old: &Entry, to: &str) -> Result<()> {
    let src = Slot::mapped(root, &old.path)?;
    let dst = Slot::mapped(root, to)?;
    let Some(file) = src.existing()? else {
        return checked_source(&dst.open(0)?, old);
    };
    let snapshot = file.metadata()?;
    checked_source(&file, old)?;
    src.revalidate(&snapshot)?;
    src.move_to(&dst)
}

pub fn trash(root: &Path) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let dir = store(root)?;
    for name in names(&dir, false)? {
        if let Some(id) = name.strip_suffix(".json") {
            if let Some(j) = Operation::in_store(Uuid::parse_str(id)?, dir.try_clone()?)?.saved()? {
                items.push(json!({"id":id, "path":j.old.path, "size":j.old.size, "modified":j.old.modified}));
            }
        }
    }
    Ok(items)
}

pub fn restore(root: &Path, id: &str) -> Result<()> {
    let op = Operation::new(root, id)?;
    let old = op.saved()?.context("no saved version")?.old;
    checked_source(&op.data.open(0)?, &old)?;
    op.data.move_to(&Slot::mapped(root, &old.path)?)?;
    op.journal.unlink(false)
}

pub fn purge(root: &Path, id: &str) -> Result<()> {
    let op = Operation::new(root, id)?;
    let old = op.saved()?.context("no saved version")?.old;
    op.data.unlink(old.dir)?;
    op.journal.unlink(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn file(path: &str, bytes: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            dir: false,
            size: bytes.len() as u64,
            hash: blake3::hash(bytes).to_hex().to_string(),
            created: None,
            modified: None,
        }
    }

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    #[test]
    fn interrupted_batch_replays_only_unconfirmed_bytes() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let op = id();
        append_batch(root, &op, 0, &[b"ab", b"cd"])?;
        append(root, &op, 4, b"partial")?;
        assert_eq!(resume(root, &op, Some(4))?, 4);
        append_batch(root, &op, 4, &[b"ef", b"gh"])?;
        let entry = file("photo", b"abcdefgh");
        assert_eq!(commit(root, &op, &entry, None)?, entry.hash);
        assert_eq!(fs::read(root.join("photo"))?, b"abcdefgh");
        Ok(())
    }

    #[test]
    fn resumed_replacement_and_recovery_do_not_clobber_edits() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let old = file("photo", b"old");
        let new = file("photo", b"edited");
        let op = id();
        fs::write(root.join("photo"), b"old")?;
        append(root, &op, 0, b"edi")?;
        assert!(append(root, &op, 0, b"edi").is_err());
        assert!(commit(root, &op, &new, Some(&old)).is_err());
        append(root, &op, resume(root, &op, None)?, b"ted")?;
        fs::write(root.join("photo"), b"bad")?;
        assert!(commit(root, &op, &new, Some(&old)).is_err());
        assert_eq!(fs::read(root.join("photo"))?, b"bad");
        fs::write(root.join("photo"), b"old")?;
        for _ in 0..2 {
            assert_eq!(commit(root, &op, &new, Some(&old))?, new.hash);
        }
        assert_eq!(read(root, &new, 2, 12)?, b"ited");
        assert_eq!(trash(root)?[0]["id"], op);
        assert!(restore(root, &op).is_err());
        assert!(append(root, &op, 3, b"overwrite").is_err());
        let deletion = id();
        delete(root, &deletion, &new)?;
        delete(root, &deletion, &new)?;
        restore(root, &op)?;
        assert_eq!(fs::read(root.join("photo"))?, b"old");
        purge(root, &deletion)?;
        assert!(trash(root)?.is_empty());
        Ok(())
    }

    #[test]
    fn empty_replacement_survives_repeated_zero_length_chunks() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let op = id();
        let old = file("a", b"x");
        let empty = file("a", b"");
        fs::write(root.join("a"), b"x")?;
        for _ in 0..2 {
            append(root, &op, resume(root, &op, None)?, b"")?;
            assert_eq!(commit(root, &op, &empty, Some(&old))?, empty.hash);
        }
        assert_eq!(trash(root)?[0]["size"], 1);
        Ok(())
    }

    #[test]
    fn replacement_when_filesystem_refuses_exchange() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let op = id();
        let old = file("photo", &[1; 3417]);
        let new = file("photo", &[2; 3488]);
        fs::write(root.join("photo"), [1; 3417])?;
        append(root, &op, 0, &[2; 3488])?;
        REJECT_SWAP.set(true);
        let result = commit(root, &op, &new, Some(&old));
        REJECT_SWAP.set(false);
        assert_eq!(result?, new.hash);
        assert_eq!(commit(root, &op, &new, Some(&old))?, new.hash);
        assert_eq!(fs::read(root.join("photo"))?, [2; 3488]);
        assert!(restore(root, &op).is_err());
        fs::remove_file(root.join("photo"))?;
        restore(root, &op)?;
        assert_eq!(fs::read(root.join("photo"))?, [1; 3417]);
        Ok(())
    }

    #[test]
    fn interrupted_no_replace_never_overwrites_a_recreated_destination() -> Result<()> {
        for recreated in [false, true] {
            let tmp = tempfile::tempdir_in(".")?;
            let root = tmp.path();
            let op = id();
            let old = file("a", b"before");
            let new = file("a", b"after");
            fs::write(root.join("a"), b"before")?;
            append(root, &op, 0, b"after")?;
            {
                let transfer = Operation::new(root, &op)?;
                let inode = transfer.data.open(0)?.metadata()?.ino();
                transfer.record(&old, Some((inode, new.clone())))?;
                let reserved = Slot::at(store(root)?, &format!("{op}.incoming"))?;
                transfer.data.move_to(&reserved)?;
                Slot::mapped(root, "a")?.move_to(&transfer.data)?;
            }
            assert_eq!(resume(root, &op, Some(0))?, new.size);
            if recreated {
                fs::write(root.join("a"), b"another edit")?;
                assert!(commit(root, &op, &new, Some(&old)).is_err());
                assert_eq!(fs::read(root.join("a"))?, b"another edit");
            } else {
                assert_eq!(commit(root, &op, &new, Some(&old))?, new.hash);
                assert_eq!(fs::read(root.join("a"))?, b"after");
            }
            fs::remove_file(root.join("a"))?;
            restore(root, &op)?;
            assert_eq!(fs::read(root.join("a"))?, b"before");
        }
        Ok(())
    }

    #[test]
    fn prepared_exchange_cannot_be_purged_as_trash() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let op = id();
        let old = file("a", b"before");
        let new = file("a", b"after");
        fs::write(root.join("a"), b"before")?;
        append(root, &op, 0, b"after")?;
        {
            let transfer = Operation::new(root, &op)?;
            let inode = transfer.data.open(0)?.metadata()?.ino();
            transfer.record(&old, Some((inode, new.clone())))?;
        }
        assert!(trash(root)?.is_empty());
        assert!(purge(root, &op).is_err());
        commit(root, &op, &new, Some(&old))?;
        assert_eq!(trash(root)?.len(), 1);
        Ok(())
    }

    #[test]
    fn no_recursive_deletion_or_overwriting_moves() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        let dir = Entry {
            dir: true,
            hash: String::new(),
            ..file("album", b"")
        };
        commit(root, &id(), &dir, None)?;
        let child = file("album/a", b"");
        commit(root, &id(), &child, None)?;
        assert!(delete(root, &id(), &dir).is_err());
        fs::write(root.join("b"), b"occupied")?;
        assert!(rename(root, &child, "b").is_err());
        rename(root, &child, "c")?;
        rename(root, &child, "c")?;
        let removal = id();
        delete(root, &removal, &dir)?;
        restore(root, &removal)?;
        assert!(root.join("album").is_dir());
        Ok(())
    }

    #[test]
    fn shared_staging_supports_transfer_and_recovery_without_changing_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let store_path = root.join(STORE);
        fs::create_dir(&store_path)?;
        fs::set_permissions(&store_path, fs::Permissions::from_mode(0o777))?;
        let op = id();
        let entry = file("photo.jpg", b"photo");
        assert_eq!(resume(root, &op, None)?, 0);
        append(root, &op, 0, b"photo")?;
        assert_eq!(commit(root, &op, &entry, None)?, entry.hash);
        let removal = id();
        delete(root, &removal, &entry)?;
        assert_eq!(trash(root)?[0]["path"], entry.path);
        restore(root, &removal)?;
        assert_eq!(fs::read(root.join("photo.jpg"))?, b"photo");
        assert_eq!(store_path.metadata()?.mode() & 0o777, 0o777);
        Ok(())
    }

    #[test]
    fn unsafe_paths_bad_digest_and_unavailable_trash_leave_original_intact() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let root = tmp.path();
        fs::write(root.join("a"), b"data")?;
        symlink(root.canonicalize()?, root.join("link"))?;
        symlink("a", root.join("alias"))?;
        for path in [
            "../a",
            "/a",
            "./a",
            "link/a",
            "alias",
            "#recycle/a",
            ".twinsync/a",
        ] {
            assert!(read(root, &file(path, b"data"), 0, 4).is_err());
        }
        assert!(resume(root, "../a", None).is_err());
        let old = file("a", b"data");
        let new = file("a", b"good");
        symlink(".", root.join(STORE))?;
        assert!(delete(root, &id(), &old).is_err());
        fs::remove_file(root.join(STORE))?;
        let op = id();
        append(root, &op, 0, b"oops")?;
        assert!(commit(root, &op, &new, Some(&old)).is_err());
        assert_eq!(fs::read(root.join("a"))?, b"data");
        Ok(())
    }
}
