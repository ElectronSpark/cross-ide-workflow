//! 跨工程只保留受控映射。整库分支使用真实账本导出的日志，在新建离线投影中验证。
use super::*;
use crate::{
    Head, SqliteLedger,
    journal::{self, Segment, UPSERT},
};
use workflow_application::Ledger;

// 每端独立建库，工程身份只在首次建库时登记。映射报文不能决定当前连接属于哪一端。
fn endpoint(path: &Path, project: &str) -> Check<Connection> {
    let db = open(path, true)?;
    db.execute_batch(
        "CREATE TABLE identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1),project TEXT NOT NULL);
         CREATE TABLE outbound(k TEXT PRIMARY KEY,body BLOB NOT NULL,
            frozen INTEGER NOT NULL DEFAULT 1 CHECK(frozen=1),target_id INTEGER);
         CREATE TABLE inbound(id INTEGER PRIMARY KEY,k TEXT UNIQUE NOT NULL,body BLOB NOT NULL,
            confirmed INTEGER NOT NULL DEFAULT 0);"
    )?;
    db.execute("INSERT INTO identity VALUES (1,?)", [project])?;
    db.execute_batch(
        "CREATE TRIGGER no_identity_change BEFORE UPDATE ON identity BEGIN SELECT RAISE(ABORT,'immutable'); END;
         CREATE TRIGGER no_identity_delete BEFORE DELETE ON identity BEGIN SELECT RAISE(ABORT,'immutable'); END;
         CREATE TRIGGER no_identity_insert BEFORE INSERT ON identity BEGIN SELECT RAISE(ABORT,'immutable'); END;"
    )?;
    Ok(db)
}

fn verify_project(db: &Connection, project: &str) -> Check<()> {
    let actual: String =
        db.query_row("SELECT project FROM identity WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
    if project.is_empty() || actual != project {
        return Err(Fault::WrongProject);
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct Mapping<'a> {
    source: &'a str,
    object: &'a str,
    revision: u64,
    target: &'a str,
    manifest: &'a str,
}

impl Mapping<'_> {
    fn key(&self) -> Check<String> {
        ensure(self.source != self.target && self.revision > 0 && !self.object.is_empty())?;
        Ok(hash(&serde_json::to_vec(&(
            self.source,
            self.object,
            self.revision,
        ))?))
    }

    fn freeze(&self, src: &Connection) -> Check<()> {
        verify_project(src, self.source)?;
        let key = self.key()?;
        let body = serde_json::to_vec(self)?;
        src.execute(
            "INSERT INTO outbound(k,body) VALUES (?,?) ON CONFLICT(k) DO NOTHING",
            params![key, body],
        )?;
        self.frozen(src)
    }
    fn frozen(&self, src: &Connection) -> Check<()> {
        verify_project(src, self.source)?;
        let body: Vec<u8> = src.query_row(
            "SELECT body FROM outbound WHERE k=? AND frozen=1",
            [self.key()?],
            |r| r.get(0),
        )?;
        ensure(body == serde_json::to_vec(self)?)
    }
    fn receive(&self, src: &Connection, dest: &Connection) -> Check<u64> {
        self.frozen(src)?;
        verify_project(dest, self.target)?;
        dest.execute(
            "INSERT INTO inbound(k,body) VALUES (?,?) ON CONFLICT(k) DO NOTHING",
            params![self.key()?, serde_json::to_vec(self)?],
        )?;
        self.target_receipt(dest)
    }
    fn target_receipt(&self, dest: &Connection) -> Check<u64> {
        verify_project(dest, self.target)?;
        Ok(dest.query_row(
            "SELECT id FROM inbound WHERE k=? AND body=?",
            params![self.key()?, serde_json::to_vec(self)?],
            |r| r.get(0),
        )?)
    }

    // 原号查两端，先登记源端签收，再让目标看到接收完成。任一步中断均可原样重核。
    fn reconcile(&self, src: &Connection, dest: &Connection) -> Check<u64> {
        self.frozen(src)?;
        let local = self.target_receipt(dest)?;
        ensure(src.execute(
            "UPDATE outbound SET target_id=?1 WHERE k=?2 AND frozen=1 AND (target_id IS NULL OR target_id=?1) AND body=?3",
            params![local,self.key()?,serde_json::to_vec(self)?])?==1)?;
        ensure(
            dest.execute(
                "UPDATE inbound SET confirmed=1 WHERE id=? AND k=? AND body=?",
                params![local, self.key()?, serde_json::to_vec(self)?],
            )? == 1,
        )?;
        Ok(local)
    }
}

fn cross(root: &Path, digest: &str) -> Check<u64> {
    let a = root.join("out.sqlite");
    let b = root.join("in.sqlite");
    let src = endpoint(&a, "a")?;
    let dest = endpoint(&b, "b")?;
    let third = endpoint(&root.join("third.sqlite"), "c")?;
    let mapping = Mapping {
        source: "a",
        object: "old-24",
        revision: 3,
        target: "b",
        manifest: digest,
    };
    mapping.freeze(&src)?;
    ensure(mapping.freeze(&third) == Err(Fault::WrongProject))?;
    ensure(mapping.receive(&src, &third) == Err(Fault::WrongProject))?;
    // 同一编号及相同正文出现在第三库，仍必须拒绝错连。
    third.execute(
        "INSERT INTO inbound(k,body) VALUES (?,?)",
        params![mapping.key()?, serde_json::to_vec(&mapping)?],
    )?;
    ensure(mapping.reconcile(&src, &third) == Err(Fault::WrongProject))?;
    ensure(mapping.reconcile(&third, &dest) == Err(Fault::WrongProject))?;
    ensure(mapping.reconcile(&src, &dest).is_err())?;
    let id = mapping.receive(&src, &dest)?;
    drop(src);
    drop(dest);
    let src = open(&a, false)?;
    let dest = open(&b, false)?;
    mapping.frozen(&src)?;
    ensure(
        src.query_row("SELECT target_id IS NULL FROM outbound", [], |r| {
            r.get::<_, bool>(0)
        })?,
    )?;
    ensure(!dest.query_row("SELECT confirmed FROM inbound", [], |r| r.get::<_, bool>(0))?)?;
    ensure(
        Mapping {
            target: "other",
            ..mapping
        }
        .freeze(&src)
        .is_err(),
    )?;
    ensure(mapping.reconcile(&src, &dest)? == id)?;
    ensure(mapping.receive(&src, &dest)? == id && mapping.reconcile(&src, &dest)? == id)?;
    ensure(
        dest.query_row("SELECT count(*) FROM inbound WHERE confirmed=1", [], |r| {
            r.get::<_, usize>(0)
        })? == 1,
    )?;
    mapping.frozen(&src)?;
    Ok(id)
}

const PROJECT: &str = "synthetic-S5c";

// 离线候选没有宿主身份文件、可用入口或执行权限。只允许从空路径重建。
// 对旧环境的回退也生成全新副本，基线库不覆盖。
fn materialize(path: &Path, tip: Head, parts: &[&Segment]) -> Check<()> {
    let zero = Head::genesis(PROJECT, tip.lineage);
    let mut db = open(path, true)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE meta(id INTEGER PRIMARY KEY,lineage BLOB NOT NULL,seq INTEGER NOT NULL,digest BLOB NOT NULL);
         CREATE TABLE journal(seq INTEGER PRIMARY KEY,payload TEXT NOT NULL);
         CREATE TABLE kv(bucket TEXT NOT NULL,k TEXT NOT NULL,v BLOB NOT NULL,PRIMARY KEY(bucket,k)) WITHOUT ROWID;"
    )?;
    tx.execute(
        "INSERT INTO meta VALUES (1,?,0,?)",
        params![zero.lineage, zero.digest],
    )?;
    let mut cursor = zero;
    for part in parts {
        cursor = part.replay(cursor, |at, raw, rows| {
            for (b, k, v) in rows {
                tx.execute(UPSERT, params![b, k, v])?;
            }
            journal::record(&tx, at, raw)?;
            Ok(())
        })?;
    }
    ensure(cursor == tip && journal::verify(&tx, zero, tip)? == tip)?;
    tx.commit()?;
    Ok(())
}

// 整库演练只在关闭原账本后向隔离投影追加合成动作。
fn append(path: &Path, base: Head, kind: &str, id: &str, value: &[u8]) -> Check<Head> {
    let mut db = open(path, false)?;
    let tx = db.transaction()?;
    let zero = Head::genesis(PROJECT, base.lineage);
    ensure(journal::verify(&tx, zero, base)? == base)?;
    let payload = serde_json::to_string(&[(kind, id, value)])?;
    let next = base.advance(payload.as_bytes())?;
    tx.execute("INSERT INTO kv VALUES (?,?,?)", params![kind, id, value])?;
    journal::record(&tx, next, &payload)?;
    tx.commit()?;
    Ok(next)
}

fn rollback(path: &Path, dest: &Path, base: &Segment, expected: Head) -> Check<()> {
    let mut db = open(path, false)?;
    let tx = db.transaction()?;
    let zero = Head::genesis(PROJECT, expected.lineage);
    ensure(journal::verify(&tx, zero, expected)? == expected)?;
    let delta = journal::load(&tx, base.tip, expected)?;
    // 旧读者只认识追加的本地回执。未知类别、覆盖既有事实和不可逆动作全部待核。
    let mut known = BTreeSet::new();
    base.replay(zero, |_, _, rows| {
        for (b, k, _) in rows {
            known.insert((b, k));
        }
        Ok(())
    })?;
    delta.replay(base.tip, |_, _, rows| {
        for (b, k, v) in rows {
            if b != "receipts" || k.is_empty() || v.is_empty() || !known.insert((b, k)) {
                return Err(Fault::Gap);
            }
        }
        Ok(())
    })?;
    materialize(dest, expected, &[base, &delta])?;
    let copy = open(dest, false)?;
    ensure(
        journal::load(&copy, zero, expected)?.entries
            == journal::load(&tx, zero, expected)?.entries,
    )?;
    Ok(())
}

pub(super) fn run(root: &Path, digest: &str) -> Check<String> {
    let id = cross(root, digest)?;
    let db = SqliteLedger::init(&root.join("old"), PROJECT)?;
    db.transact(|tx| {
        tx.put("receipts", "previous", digest.as_bytes().to_vec())?;
        tx.put("outbox", "pending", b"unconfirmed".to_vec())
    })
    .map_err(|_| Fault::Gap)?;
    let head = db.head()?;
    let full: Segment = serde_json::from_slice(&db.backup(None)?)?;
    drop(db);
    let new = root.join("candidate.sqlite");
    materialize(&new, head, &[&full])?;
    let after = append(&new, head, "receipts", "following", b"accepted")?;
    let back = root.join("reconciled.sqlite");
    ensure(rollback(&new, &back, &full, head).is_err() && !back.try_exists()?)?;
    rollback(&new, &back, &full, after)?;
    let copy = open(&back, false)?;
    for (bucket, key, expected) in [
        ("receipts", "previous", digest),
        ("receipts", "following", "accepted"),
        ("outbox", "pending", "unconfirmed"),
    ] {
        let actual: Vec<u8> = copy.query_row(
            "SELECT v FROM kv WHERE bucket=? AND k=?",
            [bucket, key],
            |r| r.get(0),
        )?;
        ensure(actual == expected.as_bytes())?;
    }
    drop(copy);
    let irreversible = append(&new, after, "effects", "external", b"not-reversible")?;
    let blocked = root.join("blocked.sqlite");
    ensure(
        rollback(&new, &blocked, &full, irreversible) == Err(Fault::Gap)
            && !blocked.try_exists()?,
    )?;
    Ok(format!(
        "D4 转入映射 {id}，双回执重核后源项仍冻结，候选水位 {}→{}，未决保留，不可逆增量拒绝回退",
        head.revision, after.revision
    ))
}
