//! 只核对静止的合成 v1 夹具。依据 ops/kmhub/storage.py、dispatch.py 和 route.py。
//! 不读取真实工程，不迁移，不申请写锁，不执行旧入口。三库各有自己的事件水位。
use crate::{
    Fault,
    disk::{private, regular},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

/// 限定合成工程，另需在 ops/project.json 中明确标注 synthetic=true。
pub const SYNTHETIC_ID: &str = "km-000000000000000000000000";

#[derive(Default, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    pub watermarks: BTreeMap<String, u64>,
    pub unmapped: BTreeSet<String>,
    pub absent: BTreeSet<String>,
    pub source_conflicts: BTreeSet<String>,
    pub missing_proofs: BTreeSet<String>,
    pub stops: BTreeSet<String>,
    pub in_flight: BTreeSet<String>,
    /// 仅模拟旧 dispatch.claim 的两线候选顺序。空值表示停令、忙碌或没有合格项。
    /// 不作新工程的准入依据。旧协作库按指定任务领取，没有自动选取顺序。
    pub next: BTreeMap<String, Option<String>>,
}

fn present(path: &Path) -> Result<bool, Fault> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn database(folder: &Path, name: &str) -> Result<Connection, Fault> {
    regular(folder, true)?;
    let path = folder.join(name);
    regular(&path, false)?;
    // SQLite 即使只读打开 WAL 库也可能创建共享内存。只接受已关闭的回滚日志库。
    for suffix in ["-wal", "-shm", "-journal"] {
        if present(&folder.join(format!("{name}{suffix}")))? {
            return Err(Fault::Busy);
        }
    }
    let mut header = [0; 20];
    fs::File::open(&path)?
        .read_exact(&mut header)
        .map_err(|_| Fault::Corrupt)?;
    if &header[..16] != b"SQLite format 3\0" || header[18..] != [1, 1] {
        return Err(Fault::Corrupt);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN;")?;
    Ok(db)
}

fn simple(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// 只沿老格式的指定子目录查找。摘要、长度、缺件或不安全的路径均按缺证列出。
fn proof(folder: &Path, path: &str, sha: &Value, size: Option<u64>) -> Result<bool, Fault> {
    let mut file = folder.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if !simple(part) {
            return Ok(false);
        }
        file.push(part);
        regular(&file, parts.peek().is_some())?;
    }
    let len = fs::metadata(&file)?.len();
    if !(1..=64 * 1024 * 1024).contains(&len) || size.is_some_and(|s| s != len) {
        return Ok(false);
    }
    let mut digest = Sha256::new();
    std::io::copy(&mut fs::File::open(file)?.take(len + 1), &mut digest)?;
    Ok(sha == &format!("{:x}", digest.finalize()))
}

fn hub(root: &Path, report: &mut Report) -> Result<(), Fault> {
    let db = database(&root.join("state"), "tasks.sqlite3")?;
    let ok: bool = db.query_row(
        "SELECT count(*)=1 AND count(*) FILTER(WHERE id=?1 AND schema_version=1)=1 FROM identity",
        [SYNTHETIC_ID],
        |r| r.get(0),
    )?;
    if !ok {
        return Err(Fault::WrongProject);
    }
    report.watermarks.insert(
        "hub".into(),
        db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?,
    );
    let mut stmt = db.prepare(
        "SELECT id,body,EXISTS(SELECT 1 FROM resources WHERE task_id=tasks.id) FROM tasks",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let task: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
        if !simple(&id) || task["task_id"] != id {
            return Err(Fault::Corrupt);
        }
        let key = format!("hub/{id}");
        report.unmapped.insert(key.clone());
        let state = task["state"].as_str().ok_or(Fault::Corrupt)?;
        if !matches!(
            state,
            "open" | "active" | "offered" | "stopping" | "paused" | "blocked" | "review" | "done"
        ) {
            return Err(Fault::Corrupt);
        }
        if matches!(state, "paused" | "stopping") {
            report.stops.insert(key.clone());
        }
        if matches!(state, "active" | "offered" | "stopping" | "review") || row.get::<_, bool>(2)? {
            report.in_flight.insert(key.clone());
        }
        for (field, required) in [
            ("submission", matches!(state, "review" | "done")),
            ("last_review", state == "done"),
        ] {
            if required || !task[field].is_null() {
                let p = &task[field]["proof"];
                let valid =
                    p["ref"]
                        .as_str()
                        .zip(p["bytes"].as_u64())
                        .is_some_and(|(path, size)| {
                            proof(
                                root,
                                &format!("evidence/{id}/{path}"),
                                &p["sha256"],
                                Some(size),
                            )
                            .unwrap_or(false)
                        });
                if !valid {
                    report.missing_proofs.insert(key.clone());
                }
            }
        }
    }
    Ok(())
}

fn lane_proof(folder: &Path, id: &str, done: bool, raw: Option<String>) -> bool {
    let Some(raw) = raw else { return !done };
    let Ok(p) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let valid = |field: &str, digest: &str, dir: &str| {
        p[field].as_str().is_some_and(|path| {
            path.starts_with(&format!("{dir}/{id}/"))
                && proof(folder, path, &p[digest], None).unwrap_or(false)
        })
    };
    valid("file", "sha256", "work") && (!done || valid("check", "check_sha", "review"))
}

// route.py 的 ref 已含工作线。跨库也按原 ref 核对，不能给错误复制的登记另造来源。
type Routes = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

fn lane(
    base: &Path,
    lane: &str,
    global: bool,
    report: &mut Report,
    routes: &mut Routes,
) -> Result<(), Fault> {
    let folder = base.join(lane);
    let db = database(&folder, "line.sqlite3")?;
    let (ok, stopped): (bool, bool) = db.query_row(
        "SELECT count(*)=1 AND count(*) FILTER(WHERE lane=?1 AND root=?2 AND version=1 AND origin=?3)=1,
         count(*) FILTER(WHERE stop IS NOT NULL AND stop<>'')>0 FROM meta",
        [lane, base.to_str().ok_or(Fault::UnsafeLocation)?, SYNTHETIC_ID],
        |r| Ok((r.get(0)?, r.get(1)?)))?;
    if !ok {
        return Err(Fault::WrongProject);
    }
    if stopped {
        report.stops.insert(format!("{lane}/meta"));
    }
    let marker = present(&folder.join("STOP"))?;
    if marker {
        report.stops.insert(format!("{lane}/STOP"));
    }
    report.watermarks.insert(
        lane.into(),
        db.query_row("SELECT coalesce(max(seq),0) FROM log", [], |r| r.get(0))?,
    );
    let mut stmt = db.prepare(
        "SELECT j.key,j.state,j.proof,j.prior IS NULL OR p.state='done'
        FROM jobs j LEFT JOIN jobs p ON j.prior=p.key ORDER BY j.rowid",
    )?;
    let mut rows = stmt.query([])?;
    let mut busy = false;
    let mut next = None;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let state: String = row.get(1)?;
        if !simple(&id) {
            return Err(Fault::Corrupt);
        }
        let key = format!("{lane}/{id}");
        report.unmapped.insert(key.clone());
        let valid = lane_proof(&folder, &id, state == "done", row.get(2)?);
        if !valid {
            report.missing_proofs.insert(key.clone());
        }
        match state.as_str() {
            "active" if !busy => {
                busy = true;
                report.in_flight.insert(key);
            }
            "ready" if next.is_none() && valid && row.get::<_, bool>(3)? => next = Some(key),
            "blocked" | "ready" | "done" => (),
            _ => return Err(Fault::Corrupt),
        }
    }
    report.next.insert(
        lane.into(),
        next.filter(|_| !global && !stopped && !marker && !busy),
    );
    let mut routed = db.prepare(
        "SELECT key,json_extract(detail,'$.ref'),json_extract(detail,'$.value') FROM log WHERE op='routed'")?;
    let mut records = routed.query([])?;
    while let Some(row) = records.next()? {
        let id = format!("{lane}/{}", row.get::<_, String>(0)?);
        let source: String = row.get(1)?;
        let value: String = row.get(2)?;
        if !report.unmapped.contains(&id)
            || [&source, &value]
                .iter()
                .any(|s| s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(Fault::Corrupt);
        }
        routes
            .entry(source)
            .or_default()
            .entry(value)
            .or_default()
            .insert(id);
    }
    Ok(())
}

/// mapped 为外部已核对的源对象清单，例如 hub/T1、program/P-001、content/C-001。
/// 双向比较可以识别总数相同但对象被替换的情况。只接受临时目录中的冻结夹具。
pub fn compare(root: &Path, mapped: &BTreeSet<String>) -> Result<Report, Fault> {
    private(root)?;
    regular(root, true)?;
    if !root
        .canonicalize()?
        .starts_with(std::env::temp_dir().canonicalize()?)
    {
        return Err(Fault::UnsafeLocation);
    }
    let marker = root.join("ops/project.json");
    regular(&root.join("ops"), true)?;
    regular(&marker, false)?;
    let project: Value = serde_json::from_slice(&fs::read(marker)?)?;
    if project["synthetic"] != true
        || project["project_id"] != SYNTHETIC_ID
        || project["schema"] != 1
        || project["format"] != "workflow-local-v1"
    {
        return Err(Fault::WrongProject);
    }
    let mut report = Report::default();
    hub(root, &mut report)?;
    regular(&root.join("runtime"), true)?;
    let base = root.join("runtime").join("continuous-v1");
    regular(&base, true)?;
    let global = present(&base.join("STOP"))?;
    if global {
        report.stops.insert("continuous-v1/STOP".into());
    }
    let mut routes = Routes::new();
    for name in ["program", "content"] {
        lane(&base, name, global, &mut report, &mut routes)?;
    }
    for variants in routes.into_values().filter(|m| m.len() > 1) {
        report
            .source_conflicts
            .extend(variants.into_values().flatten());
    }
    report.absent = mapped.difference(&report.unmapped).cloned().collect();
    report.unmapped.retain(|id| !mapped.contains(id));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const CONTENT: &str = "runtime/continuous-v1/content";
    const PROGRAM: &str = "runtime/continuous-v1/program";

    fn hash(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn fixture() -> TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in ["ops", "state", "evidence/T2", PROGRAM, CONTENT] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("ops/project.json"), json!({
            "synthetic":true, "project_id":SYNTHETIC_ID, "schema":1, "format":"workflow-local-v1"
        }).to_string()).unwrap();
        let hub = Connection::open(root.join("state/tasks.sqlite3")).unwrap();
        hub.execute_batch(
            "CREATE TABLE identity(id TEXT PRIMARY KEY,schema_version INTEGER);
            CREATE TABLE tasks(id TEXT PRIMARY KEY COLLATE NOCASE,body TEXT);
            CREATE TABLE events(seq INTEGER PRIMARY KEY,task_id TEXT);
            CREATE TABLE resources(resource TEXT PRIMARY KEY,task_id TEXT,owner TEXT,ticket TEXT);
            INSERT INTO events VALUES(1,'T1'),(2,'T2');
            INSERT INTO resources VALUES('device','T1','run','secret-ticket');",
        )
        .unwrap();
        hub.execute("INSERT INTO identity VALUES(?1,1)", [SYNTHETIC_ID])
            .unwrap();
        for task in [
            json!({"task_id":"T1","state":"stopping"}),
            json!({"task_id":"T2","state":"review","submission":{
                "proof":{"ref":"proof.txt","sha256":hash(b"abc"),"bytes":3}
            }}),
        ] {
            hub.execute(
                "INSERT INTO tasks VALUES(?1,?2)",
                rusqlite::params![task["task_id"].as_str(), task.to_string()],
            )
            .unwrap();
        }
        fs::write(root.join("evidence/T2/proof.txt"), b"abc").unwrap();
        let base = root.join("runtime").join("continuous-v1");
        for lane in ["program", "content"] {
            let area = base.join(lane);
            let db = Connection::open(area.join("line.sqlite3")).unwrap();
            db.execute_batch("CREATE TABLE meta(lane TEXT PRIMARY KEY,root TEXT,version INTEGER,origin TEXT,stop TEXT);
                CREATE TABLE jobs(key TEXT PRIMARY KEY,prior TEXT,state TEXT,proof TEXT);
                CREATE TABLE log(seq INTEGER PRIMARY KEY,op TEXT,key TEXT,detail TEXT);
                INSERT INTO log VALUES(1,'start',NULL,'{}');").unwrap();
            db.execute(
                "INSERT INTO meta VALUES(?1,?2,1,?3,NULL)",
                [lane, base.to_str().unwrap(), SYNTHETIC_ID],
            )
            .unwrap();
            if lane == "program" {
                db.execute_batch("UPDATE meta SET stop='private reason';
                    INSERT INTO jobs VALUES('P-001',NULL,'active',NULL),('P-002',NULL,'ready',NULL);").unwrap();
                for (id, value) in [("P-001", "first"), ("P-002", "second")] {
                    db.execute(
                        "INSERT INTO log(op,key,detail) VALUES('routed',?1,?2)",
                        [
                            id,
                            &json!({"ref":hash(b"program/order"),"value":hash(value.as_bytes())})
                                .to_string(),
                        ],
                    )
                    .unwrap();
                }
                fs::write(area.join("STOP"), b"manual").unwrap();
            } else {
                db.execute_batch(
                    "INSERT INTO jobs VALUES
                    ('C-001',NULL,'blocked',NULL),('C-002','C-001','ready',NULL),
                    ('C-003',NULL,'ready',NULL),('C-004',NULL,'ready',NULL);",
                )
                .unwrap();
                db.execute(
                    "UPDATE jobs SET proof=?1 WHERE key='C-003'",
                    [json!({"file":"work/C-003/point.txt","sha256":hash(b"ok")}).to_string()],
                )
                .unwrap();
            }
        }
        tmp
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn manifest(root: &Path) -> BTreeMap<std::path::PathBuf, String> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(manifest(&path));
            } else {
                files.insert(path.clone(), hash(&fs::read(path).unwrap()));
            }
        }
        files
    }

    #[test]
    fn compares_by_identity_without_mutating_any_fixture() {
        let tmp = fixture();
        let root = tmp.path();
        let before = manifest(root);
        let mapped = set(&[
            "hub/T1",
            "hub/T2",
            "program/P-001",
            "program/P-002",
            "content/C-001",
            "content/C-002",
            "content/C-003",
            "content/C-005",
        ]);
        let report = compare(root, &mapped).unwrap();
        assert_eq!(report.unmapped, set(&["content/C-004"]));
        assert_eq!(report.absent, set(&["content/C-005"]));
        assert_eq!(
            report.source_conflicts,
            set(&["program/P-001", "program/P-002"])
        );
        assert_eq!(
            report.in_flight,
            set(&["hub/T1", "hub/T2", "program/P-001"])
        );
        assert_eq!(
            report.stops,
            set(&["hub/T1", "program/meta", "program/STOP"])
        );
        assert_eq!(report.missing_proofs, set(&["content/C-003"]));
        assert_eq!(report.next["program"], None);
        assert_eq!(report.next["content"].as_deref(), Some("content/C-004"));
        assert_eq!(
            report.watermarks,
            BTreeMap::from([
                ("hub".into(), 2),
                ("program".into(), 3),
                ("content".into(), 1)
            ])
        );
        let public = serde_json::to_string(&report).unwrap();
        assert!(!public.contains("secret-ticket") && !public.contains("private reason"));
        assert_eq!(manifest(root), before);
    }

    #[test]
    fn file_changes_alone_can_change_eligibility_without_advancing_watermarks() {
        let tmp = fixture();
        let root = tmp.path();
        let report = || compare(root, &BTreeSet::new()).unwrap();
        let before = report();
        let dir = root.join(CONTENT).join("work/C-003");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("point.txt"), b"ok").unwrap();
        fs::write(root.join("evidence/T2/proof.txt"), b"xyz").unwrap();
        let after = report();
        assert_eq!(before.watermarks, after.watermarks);
        assert_eq!(after.missing_proofs, set(&["hub/T2"]));
        assert_eq!(after.next["content"].as_deref(), Some("content/C-003"));
        fs::write(root.join("runtime/continuous-v1/STOP"), b"").unwrap();
        let stopped = report();
        assert!(stopped.stops.contains("continuous-v1/STOP"));
        assert!(stopped.next.values().all(Option::is_none));
    }

    #[test]
    fn incomplete_foreign_or_live_sources_never_create_an_empty_database() {
        let tmp = fixture();
        let root = tmp.path();
        let report = || compare(root, &BTreeSet::new());
        let area = root.join(CONTENT);
        let wal = area.join("line.sqlite3-wal");
        fs::write(&wal, b"").unwrap();
        assert_eq!(report(), Err(Fault::Busy));
        fs::remove_file(wal).unwrap();
        let path = area.join("line.sqlite3");
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE meta SET origin='foreign'", [])
            .unwrap();
        assert_eq!(report(), Err(Fault::WrongProject));
        fs::remove_file(&path).unwrap();
        assert_eq!(report(), Err(Fault::Missing));
        assert!(!path.exists());
    }

    #[test]
    fn cross_lane_conflicts_and_changed_review_files_are_reported_by_id_only() {
        let tmp = fixture();
        let root = tmp.path();
        let area = root.join(CONTENT);
        let db = Connection::open(area.join("line.sqlite3")).unwrap();
        db.execute(
            "INSERT INTO log(op,key,detail) VALUES('routed','C-001',?1)",
            [json!({"ref":hash(b"program/order"),"value":hash(b"third")}).to_string()],
        )
        .unwrap();
        let artifact = "work/C-001/result.txt";
        let check = "review/C-001/review.json";
        fs::create_dir_all(area.join("work/C-001")).unwrap();
        fs::create_dir_all(area.join("review/C-001")).unwrap();
        fs::write(area.join(artifact), b"ok").unwrap();
        let review = json!({"id":"C-001","sha256":hash(b"ok"),"verdict":"pass"}).to_string();
        fs::write(area.join(check), &review).unwrap();
        db.execute("UPDATE jobs SET state='done', proof=?1 WHERE key='C-001'",[
            json!({"file":artifact,"sha256":hash(b"ok"),"check":check,"check_sha":hash(review.as_bytes())}).to_string()
        ]).unwrap();
        drop(db);
        let report = || compare(root, &BTreeSet::new());
        let before = report().unwrap();
        assert_eq!(
            before.source_conflicts,
            set(&["program/P-001", "program/P-002", "content/C-001"])
        );
        assert!(!before.missing_proofs.contains("content/C-001"));
        assert_eq!(before.next["content"].as_deref(), Some("content/C-002"));
        fs::write(area.join(check), b"changed").unwrap();
        assert!(report().unwrap().missing_proofs.contains("content/C-001"));
        fs::write(
            root.join("ops/project.json"),
            json!({
                "project_id":SYNTHETIC_ID,"schema":1,"format":"workflow-local-v1"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(report(), Err(Fault::WrongProject));
    }
}
