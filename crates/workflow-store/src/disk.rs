//! 专用私有目录。单一身份文件持锁，活动文件切换不释放写锁。
//! 备份与外部锚点由宿主另存。恢复只写全新代次，保留损坏的旧文件。
use super::journal::{self, Head, Segment, UPSERT};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Missing,
    Uninitialized,
    WrongProject,
    Corrupt,
    Busy,
    UnsafeLocation,
    AlreadyExists,
    Io,
    Gap,
}
impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                Self::Busy
            }
            Some(
                rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::DiskFull
                | rusqlite::ErrorCode::SystemIoFailure,
            ) => Self::Io,
            _ => Self::Corrupt,
        }
    }
}
impl From<serde_json::Error> for Fault {
    fn from(_: serde_json::Error) -> Self {
        Self::Corrupt
    }
}
impl From<std::io::Error> for Fault {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => Self::Missing,
            std::io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            _ => Self::Io,
        }
    }
}

pub(super) fn regular(path: &Path, dir: bool) -> Result<(), Fault> {
    let m = fs::symlink_metadata(path)?;
    if (dir && !m.is_dir()) || (!dir && !m.is_file()) || m.is_symlink() {
        return Err(Fault::UnsafeLocation);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(Fault::UnsafeLocation);
        }
    }
    Ok(())
}

pub(super) fn private(dir: &Path) -> Result<(), Fault> {
    use std::env;
    if !dir.is_absolute()
        || dir.file_name().is_none()
        || dir
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
    {
        return Err(Fault::UnsafeLocation);
    }
    let parent = dir.parent().ok_or(Fault::UnsafeLocation)?;
    let canonical = parent.canonicalize()?;
    let mut allowed = vec![env::temp_dir()];
    if let Some(p) = env::var_os("LOCALAPPDATA") {
        allowed.push(p.into())
    }
    #[cfg(not(windows))]
    if let Some(p) = env::var_os("XDG_STATE_HOME") {
        allowed.push(p.into())
    }
    let in_scope = allowed
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .any(|root| canonical.starts_with(root));
    let sync = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .into_iter()
        .filter_map(env::var_os)
        .filter_map(|p| PathBuf::from(p).canonicalize().ok())
        .any(|p| canonical.starts_with(p));
    if !in_scope
        || sync
        || canonical
            .join(dir.file_name().ok_or(Fault::UnsafeLocation)?)
            .components()
            .any(|c| {
                let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
                s.starts_with("onedrive") || s == "dropbox" || s == "google drive"
            })
    {
        return Err(Fault::UnsafeLocation);
    }
    #[cfg(windows)]
    if !matches!(canonical.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::VerbatimDisk(_)|std::path::Prefix::Disk(_)))
    {
        return Err(Fault::UnsafeLocation);
    }
    regular(parent, true)
}

#[derive(Serialize, Deserialize)]
struct Identity {
    location: [u8; 32],
    project: String,
    lineage: [u8; 16],
}
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Active {
    pending: Option<Head>,
    generation: u64,
    head: Head,
}
// S2 不支持搬迁。整个私有目录的复制件也不能产生另一个有效写者。
fn location(dir: &Path) -> Result<[u8; 32], Fault> {
    use sha2::{Digest, Sha256};
    Ok(Sha256::digest(dir.canonicalize()?.as_os_str().as_encoded_bytes()).into())
}

struct Root {
    dir: PathBuf,
    _lock: File,
    zero: Head,
}
impl Root {
    fn lock(dir: &Path, project: &str) -> Result<Self, Fault> {
        private(dir)?;
        regular(dir, true)?;
        let path = dir.join("identity");
        if !path.try_exists()? {
            return Err(Fault::Uninitialized);
        }
        regular(&path, false)?;
        let lock = OpenOptions::new().read(true).write(true).open(&path)?;
        lock.try_lock().map_err(|_| Fault::Busy)?;
        let id: Identity = serde_json::from_reader(&lock)?;
        if id.project != project || id.location != location(dir)? {
            return Err(Fault::WrongProject);
        }
        Ok(Self {
            dir: dir.to_owned(),
            _lock: lock,
            zero: Head::genesis(project, id.lineage),
        })
    }

    fn current(&self) -> Result<Active, Fault> {
        let path = self.dir.join("active");
        if !path.try_exists()? {
            return Err(Fault::Uninitialized);
        }
        regular(&path, false)?;
        let a: Active = serde_json::from_slice(&fs::read(path)?)?;
        if a.head.lineage != self.zero.lineage {
            return Err(Fault::WrongProject);
        }
        if let Some(p) = a.pending
            && (p.lineage != a.head.lineage || a.head.revision.checked_add(1) != Some(p.revision))
        {
            return Err(Fault::Corrupt);
        }
        Ok(a)
    }

    fn path(&self, generation: u64) -> PathBuf {
        self.dir.join(format!("ledger-{generation}.sqlite"))
    }

    fn publish(&self, generation: u64, head: Head, pending: Option<Head>) -> Result<(), Fault> {
        let target = self.dir.join("active");
        let tmp = self.dir.join("active.next");
        if tmp.try_exists()? {
            regular(&tmp, false)?;
            fs::remove_file(&tmp)?;
        }
        save_new(
            &tmp,
            &Active {
                generation,
                head,
                pending,
            },
        )?;
        fs::rename(tmp, target)?;
        #[cfg(unix)]
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn fresh(&self, mut generation: u64) -> Result<(u64, Connection), Fault> {
        loop {
            let path = self.path(generation);
            match File::create_new(&path) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    generation = generation.checked_add(1).ok_or(Fault::Corrupt)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        let db = new_database(&self.path(generation), self.zero)?;
        Ok((generation, db))
    }
}

pub(super) fn new_directory(dir: &Path) -> Result<(), Fault> {
    private(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)?;
    regular(dir, true)
}

// Existing, newly allocated file. Neither a live identity nor a write lease is created here.
pub(super) fn new_database(path: &Path, zero: Head) -> Result<Connection, Fault> {
    let db = connect(path)?;
    db.execute_batch("
            CREATE TABLE meta(id INTEGER PRIMARY KEY CHECK(id=1),lineage BLOB NOT NULL,seq INTEGER NOT NULL,digest BLOB NOT NULL);
            CREATE TABLE journal(seq INTEGER PRIMARY KEY CHECK(seq>0),payload TEXT NOT NULL);
            CREATE TABLE kv(bucket TEXT NOT NULL,k TEXT NOT NULL,v BLOB NOT NULL,PRIMARY KEY(bucket,k)) WITHOUT ROWID;")?;
    db.execute(
        "INSERT INTO meta VALUES (1,?,0,?)",
        params![zero.lineage, zero.digest],
    )?;
    Ok(db)
}

pub(super) fn replay_database(
    db: &mut Connection,
    zero: Head,
    tip: Head,
    segments: &[Segment],
) -> Result<(), Fault> {
    let tx = db.transaction()?;
    let mut at = zero;
    for s in segments {
        at = s.replay(at, |head, raw, values| {
            for (b, k, v) in values {
                tx.execute(UPSERT, params![b, k, v])?;
            }
            journal::record(&tx, head, raw)?;
            Ok(())
        })?;
    }
    if at != tip {
        return Err(Fault::Gap);
    }
    tx.commit()?;
    Ok(())
}

fn save_new(path: &Path, data: &impl Serialize) -> Result<(), Fault> {
    let mut f = File::create_new(path)?;
    f.write_all(&serde_json::to_vec(data)?)?;
    f.sync_all()?;
    Ok(())
}
fn connect(path: &Path) -> Result<Connection, Fault> {
    regular(path, false)?;
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        match regular(&sidecar, false) {
            Ok(()) | Err(Fault::Missing) => {}
            Err(e) => return Err(e),
        }
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY;")?;
    Ok(db)
}

pub struct SqliteLedger {
    pub(crate) state: Mutex<Book>,
    generation: u64,
    root: Root,
}
pub(crate) struct Book {
    pub db: Connection,
    pub head: Head,
    pub uncertain: bool,
}
impl SqliteLedger {
    /// 唯一创建入口。父目录由宿主提供，工程目录必须尚不存在。
    pub fn init(dir: &Path, project: &str) -> Result<Self, Fault> {
        if project.trim().is_empty() || project.trim() != project {
            return Err(Fault::WrongProject);
        }
        let lineage =
            Connection::open_in_memory()?.query_row("SELECT randomblob(16)", [], |r| r.get(0))?;
        new_directory(dir)?;
        save_new(
            &dir.join("identity"),
            &Identity {
                location: location(dir)?,
                project: project.into(),
                lineage,
            },
        )?;
        let root = Root::lock(dir, project)?;
        let (generation, db) = root.fresh(1)?;
        let zero = root.zero;
        Self::checked(root, generation, db, zero, None)
    }

    /// Probe a stopped ledger at its bound path without opening for repair.
    /// The local lock is held for this inspection only. It is not a handover.
    pub fn inspect_stopped(
        dir: &Path,
        project: &str,
        trusted: Head,
        bound: (&str, &str, &[u8]),
    ) -> Result<(u64, Head, bool), Fault> {
        let root = Root::lock(dir, project)?;
        let current = root.current()?;
        if trusted.lineage != current.head.lineage {
            return Err(Fault::WrongProject);
        }
        if current.pending.is_some() {
            return Ok((current.generation, current.head, true));
        }
        let path = root.path(current.generation);
        regular(&path, false)?;
        for suffix in ["-journal", "-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            if PathBuf::from(side).try_exists()? {
                return Err(Fault::Gap);
            }
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;",
        )?;
        journal::verify_copy(&db, root.zero, current.head)?;
        if current.head.revision == trusted.revision && current.head != trusted {
            return Err(Fault::Corrupt);
        }
        let actual: Vec<u8> = db.query_row(
            "SELECT v FROM kv WHERE bucket=? AND k=?",
            params![bound.0, bound.1],
            |row| row.get(0),
        )?;
        if actual != bound.2 {
            return Err(Fault::WrongProject);
        }
        Ok((current.generation, current.head, false))
    }

    pub fn open(dir: &Path, project: &str) -> Result<Self, Fault> {
        let root = Root::lock(dir, project)?;
        let a = root.current()?;
        let path = root.path(a.generation);
        if fs::metadata(&path)?.len() == 0 {
            return Err(Fault::Uninitialized);
        }
        Self::checked(root, a.generation, connect(&path)?, a.head, a.pending)
    }

    fn checked(
        root: Root,
        generation: u64,
        mut db: Connection,
        witness: Head,
        pending: Option<Head>,
    ) -> Result<Self, Fault> {
        let tx = db.transaction()?;
        let head = journal::verify(&tx, root.zero, witness)?;
        if head != witness && pending != Some(head) {
            return Err(Fault::Gap);
        }
        tx.commit()?;
        root.publish(generation, head, None)?;
        Ok(Self {
            root,
            generation,
            state: Mutex::new(Book {
                db,
                head,
                uncertain: false,
            }),
        })
    }
    pub(crate) fn publish(&self, head: Head) -> Result<(), Fault> {
        self.root.publish(self.generation, head, None)
    }
    pub(crate) fn prepare(&self, head: Head, pending: Head) -> Result<(), Fault> {
        self.root.publish(self.generation, head, Some(pending))
    }
    pub fn head(&self) -> Result<Head, Fault> {
        let state = self.state.lock().map_err(|_| Fault::Busy)?;
        if state.uncertain {
            return Err(Fault::Gap);
        }
        Ok(state.head)
    }

    /// None 导出从零到当前的完整前缀，有锚点则只导出后缀。
    pub fn backup(&self, from: Option<Head>) -> Result<Vec<u8>, Fault> {
        let book = self.state.lock().map_err(|_| Fault::Busy)?;
        if book.uncertain {
            return Err(Fault::Gap);
        }
        let base = from.unwrap_or(self.root.zero);
        let segment = journal::load(&book.db, base, book.head)?;
        segment.replay(base, |_, _, _| Ok(()))?;
        Ok(serde_json::to_vec(&segment)?)
    }

    /// tip 应独立于恢复包保存。不能将包中自报的末尾当作目标。
    pub fn restore(dir: &Path, project: &str, tip: Head, parts: &[&[u8]]) -> Result<Self, Fault> {
        let root = Root::lock(dir, project)?;
        let current = root.current()?;
        if current.pending.is_some() || current.head != tip || parts.is_empty() {
            return Err(Fault::Gap);
        }
        let mut at = root.zero;
        let segments = parts
            .iter()
            .map(|p| serde_json::from_slice::<Segment>(p))
            .collect::<Result<Vec<_>, _>>()?;
        for s in &segments {
            at = s.replay(at, |_, _, _| Ok(()))?;
        }
        if at != tip {
            return Err(Fault::Gap);
        }
        let (generation, mut db) =
            root.fresh(current.generation.checked_add(1).ok_or(Fault::Corrupt)?)?;
        replay_database(&mut db, root.zero, tip, &segments)?;
        Self::checked(root, generation, db, tip, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_application::{Service, domain::work::ActorId};

    #[test]
    fn interrupted_publication_requires_the_original_sqlite_outcome_before_restore() {
        for committed in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("db");
            let db = SqliteLedger::init(&path, "one").unwrap();
            let old = db.head().unwrap();
            let backup = db.backup(None).unwrap();
            let actor = ActorId(12);
            let expected = if committed {
                Service::new(&db).revoke(actor).unwrap();
                db.head().unwrap()
            } else {
                old
            };
            // 重建“活动指针仍待核”的两个合法落盘现场，SQLite 分别已提交或已回滚。
            db.prepare(
                old,
                if committed {
                    expected
                } else {
                    old.advance(b"rolled back").unwrap()
                },
            )
            .unwrap();
            drop(db);
            assert!(matches!(
                SqliteLedger::restore(&path, "one", old, &[&backup]),
                Err(Fault::Gap)
            ));
            let cold = SqliteLedger::open(&path, "one").unwrap();
            assert_eq!(cold.head(), Ok(expected));
            assert_eq!(
                Service::new(&cold)
                    .inspect()
                    .unwrap()
                    .revocations()
                    .contains_key(&actor),
                committed
            );
            drop(cold);
            assert_eq!(
                SqliteLedger::restore(&path, "one", old, &[&backup]).is_err(),
                committed
            );
        }
    }
}
