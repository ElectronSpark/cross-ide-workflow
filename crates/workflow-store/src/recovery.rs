//! 离线核对。调用方从独立来源取得目标水位，按顺序传入全备和增量。
//! 原始提交及投影可能包含受限内容，均只供受控环境内的核验使用。
use crate::{
    Fault, Head, disk,
    journal::{self, Segment},
};
use rusqlite::{Connection, OpenFlags};
use std::{collections::BTreeMap, fs, path::Path};
use workflow_application::{Error, Ledger, Row, Tx};

type Projection = BTreeMap<String, BTreeMap<String, Vec<u8>>>;

/// 所有字段保持私有。核对和隔离重建共用已验字节，不再从来源路径取件。
pub struct VerifiedChain {
    zero: Head,
    head: Head,
    segments: Vec<Segment>,
    projection: Projection,
}

/// 从指定工程的创世水位开始验证每一笔提交，包括没有业务事件的提交。
/// 允许核查真实空库的全备，但拒绝无进展的增量和空库重建。
pub fn verify_chain(project: &str, trusted: Head, parts: &[&[u8]]) -> Result<VerifiedChain, Fault> {
    if project.is_empty() || project.trim() != project {
        return Err(Fault::WrongProject);
    }
    let zero = Head::genesis(project, trusted.lineage);
    let mut at = zero;
    let mut projection = Projection::new();
    let mut segments = Vec::new();
    for bytes in parts {
        let part: Segment = serde_json::from_slice(bytes)?;
        if part.base.lineage != zero.lineage
            || (segments.is_empty() && part.base.revision == 0 && part.base != zero)
        {
            return Err(Fault::WrongProject);
        }
        if !segments.is_empty() && part.entries.is_empty() {
            return Err(Fault::Gap);
        }
        at = part.replay(at, |_, _, changes| {
            for (bucket, key, bytes) in changes {
                projection.entry(bucket).or_default().insert(key, bytes);
            }
            Ok(())
        })?;
        segments.push(part);
    }
    if segments.is_empty() || at != trusted {
        return Err(Fault::Gap);
    }
    Ok(VerifiedChain {
        zero,
        head: at,
        segments,
        projection,
    })
}

impl VerifiedChain {
    pub fn head(&self) -> Head {
        self.head
    }

    /// 只创建独立的 recovered.sqlite。无 identity、active 或运行绑定，
    /// 不分配新代次，也不授予任何写入或交权能力。
    pub fn rebuild(&self, new_directory: &Path) -> Result<(), Fault> {
        if self.head == self.zero {
            return Err(Fault::Uninitialized);
        }
        disk::new_directory(new_directory)?;
        let staging = tempfile::NamedTempFile::new_in(new_directory)?.into_temp_path();
        {
            let mut db = disk::new_database(&staging, self.zero)?;
            disk::replay_database(&mut db, self.zero, self.head, &self.segments)?;
        }
        read_back(&staging, self.zero, self.head)?;
        let target = new_directory.join("recovered.sqlite");
        staging
            .persist_noclobber(&target)
            .map_err(|e| Fault::from(e.error))?;
        let mut permissions = fs::metadata(&target)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&target, permissions)?;
        #[cfg(unix)]
        fs::File::open(new_directory)?.sync_all()?;
        Ok(())
    }
}

fn read_back(path: &Path, zero: Head, trusted: Head) -> Result<(), Fault> {
    disk::regular(path, false)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")?;
    journal::verify_copy(&db, zero, trusted)
}

impl Ledger for VerifiedChain {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        let mut view = self;
        op(&mut view)
    }
}

impl Tx for &VerifiedChain {
    fn lineage(&self) -> [u8; 16] {
        self.head.lineage
    }
    fn revision(&self) -> u64 {
        self.head.revision
    }
    fn put(&mut self, _: &str, _: &str, _: Vec<u8>) -> Result<(), Error> {
        Err(Error::NotAuthorized)
    }
    fn get(&self, bucket: &str, key: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self
            .projection
            .get(bucket)
            .and_then(|b| b.get(key))
            .cloned())
    }
    fn buckets(&self) -> Result<Vec<String>, Error> {
        Ok(self.projection.keys().cloned().collect())
    }
    fn scan(&self, bucket: &str, after: Option<&str>, limit: usize) -> Result<Vec<Row>, Error> {
        use std::ops::Bound::{Excluded, Unbounded};
        let Some(rows) = self.projection.get(bucket) else {
            return Ok(Vec::new());
        };
        Ok(rows
            .range::<str, _>((after.map_or(Unbounded, Excluded), Unbounded))
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteLedger;

    fn sample(dir: &Path) -> (Head, [Vec<u8>; 3]) {
        let db = SqliteLedger::init(dir, "one").unwrap();
        db.transact(|tx| {
            tx.put("office", "paused", vec![0])?;
            tx.put("operation", "7", b"held".to_vec())?;
            tx.put("operation", "8", b"pending".to_vec())
        })
        .unwrap();
        let first = db.head().unwrap();
        let full = db.backup(None).unwrap();
        db.transact(|tx| tx.put("requests", "empty-claim", vec![0]))
            .unwrap();
        let second = db.head().unwrap();
        let middle = db.backup(Some(first)).unwrap();
        db.transact(|tx| {
            tx.put("office", "paused", vec![1])?;
            tx.put("operation", "7", b"released".to_vec())?;
            tx.put("operation", "7", b"settled".to_vec())
        })
        .unwrap();
        let tail = db.backup(Some(second)).unwrap();
        (db.head().unwrap(), [full, middle, tail])
    }

    #[test]
    fn stopped_inspection_never_repairs_or_breaks_a_live_lock() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let (tip, _) = sample(&source);
        let inspect =
            || SqliteLedger::inspect_stopped(&source, "one", tip, ("operation", "7", b"settled"));
        let (generation, actual, pending) = inspect().unwrap();
        assert_eq!((actual, pending), (tip, false));
        assert_eq!(
            SqliteLedger::inspect_stopped(&source, "one", tip, ("operation", "7", b"other")),
            Err(Fault::WrongProject)
        );
        let db = SqliteLedger::open(&source, "one").unwrap();
        assert_eq!(inspect(), Err(Fault::Busy));
        drop(db);
        let raw = Connection::open(source.join(format!("ledger-{generation}.sqlite"))).unwrap();
        raw.execute("DELETE FROM kv WHERE bucket='operation'", [])
            .unwrap();
        drop(raw);
        assert_eq!(inspect(), Err(Fault::Corrupt));
        assert_eq!(inspect(), Err(Fault::Corrupt));
    }

    #[test]
    fn read_only_view_matches_the_original_including_non_event_commits() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let (head, parts) = sample(&source);
        let chain = verify_chain("one", head, &parts.each_ref().map(Vec::as_slice)).unwrap();
        drop(parts);
        let original = SqliteLedger::open(&source, "one").unwrap();
        assert_eq!(chain.head(), head);
        assert_eq!(head.revision, 3);
        assert_eq!(chain.snapshot().unwrap(), original.snapshot().unwrap());
        chain
            .transact(|tx| {
                assert_eq!(tx.lineage(), head.lineage);
                assert_eq!(tx.revision(), head.revision);
                assert_eq!(tx.get("operation", "7")?, Some(b"settled".to_vec()));
                assert_eq!(
                    tx.scan("operation", Some("7"), 1)?,
                    [("8".into(), b"pending".to_vec())]
                );
                assert!(tx.scan("operation", None, 0)?.is_empty());
                assert!(tx.scan("missing", None, usize::MAX)?.is_empty());
                assert_eq!(
                    tx.put("office", "paused", vec![0]),
                    Err(Error::NotAuthorized)
                );
                assert_eq!(tx.get("office", "paused")?, Some(vec![1]));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn rejects_missing_reordered_foreign_repeated_and_modified_parts() {
        let temp = tempfile::tempdir().unwrap();
        let (head, [full, mid, tail]) = sample(&temp.path().join("one"));
        let (_, [alien, ..]) = sample(&temp.path().join("other"));
        let all: &[&[u8]] = &[&full, &mid, &tail];
        assert!(verify_chain("another", head, all).is_err());
        let mut wrong = head;
        wrong.digest[31] ^= 1;
        assert!(verify_chain("one", wrong, all).is_err());
        let mut part: Segment = serde_json::from_slice(&mid).unwrap();
        let noop = serde_json::to_vec(&Segment {
            base: part.base,
            entries: vec![],
            tip: part.base,
        })
        .unwrap();
        part.entries[0].1.push(' ');
        let altered = serde_json::to_vec(&part).unwrap();
        for invalid in [
            &[][..],
            &[&full[..], &tail],
            &[&full, &mid],
            &[&mid, &tail],
            &[&full, &tail, &mid],
            &[&full, &mid, &mid, &tail],
            &[&full, &noop, &mid, &tail],
            &[&alien, &mid, &tail],
            &[&full, &altered, &tail],
            &[&full, &mid, &tail[..tail.len() - 1]],
        ] {
            assert!(verify_chain("one", head, invalid).is_err());
        }
    }

    #[test]
    fn cold_rebuild_preserves_original_and_never_creates_a_writer() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let (head, parts) = sample(&source);
        let chain = verify_chain("one", head, &parts.each_ref().map(Vec::as_slice)).unwrap();
        let active = fs::read(source.join("active")).unwrap();
        assert_eq!(chain.rebuild(&source), Err(Fault::AlreadyExists));
        assert_eq!(
            chain.rebuild(Path::new("relative")),
            Err(Fault::UnsafeLocation)
        );
        let new = temp.path().join("cold");
        chain.rebuild(&new).unwrap();
        let database = new.join("recovered.sqlite");
        assert!(fs::metadata(&database).unwrap().permissions().readonly());
        assert_eq!(fs::read_dir(&new).unwrap().count(), 1);
        assert!(matches!(
            SqliteLedger::open(&new, "one"),
            Err(Fault::Uninitialized)
        ));
        assert_eq!(chain.rebuild(&new), Err(Fault::AlreadyExists));
        read_back(&database, chain.zero, head).unwrap();
        assert!(read_back(&database, chain.zero, chain.segments[0].tip).is_err());
        assert_eq!(fs::read(source.join("active")).unwrap(), active);
    }

    #[test]
    fn read_back_rejects_a_damaged_projection_without_repair() {
        let temp = tempfile::tempdir().unwrap();
        let (head, parts) = sample(&temp.path().join("source"));
        let chain = verify_chain("one", head, &parts.each_ref().map(Vec::as_slice)).unwrap();
        let file = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        let mut db = disk::new_database(file.path(), chain.zero).unwrap();
        disk::replay_database(&mut db, chain.zero, head, &chain.segments).unwrap();
        db.execute("DELETE FROM kv WHERE bucket='requests'", [])
            .unwrap();
        drop(db);
        let damaged = fs::read(file.path()).unwrap();
        assert_eq!(
            read_back(file.path(), chain.zero, head),
            Err(Fault::Corrupt)
        );
        assert_eq!(fs::read(file.path()).unwrap(), damaged);
    }

    #[test]
    fn genesis_is_inspectable_but_never_used_as_a_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("source"), "one").unwrap();
        let chain = verify_chain("one", db.head().unwrap(), &[&db.backup(None).unwrap()]).unwrap();
        let new = temp.path().join("cold");
        assert_eq!(chain.rebuild(&new), Err(Fault::Uninitialized));
        assert!(!new.exists());
    }
}
