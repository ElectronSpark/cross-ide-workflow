//! 三库各取独立水位。历史只导入可追溯索引，不把旧持票人和旧授权变成当前写者。
use super::*;
use crate::{
    SqliteLedger,
    legacy::{self, SYNTHETIC_ID},
};
use serde_json::json;
use std::{sync::Barrier, thread};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Role, Service,
    domain::{
        scheduling::Priority,
        work::{ActorId, Change, Intake},
    },
};

const FILES: &[&str] = &[
    "ops/project.json",
    "state/tasks.sqlite3",
    "runtime/continuous-v1/program/line.sqlite3",
    "runtime/continuous-v1/content/line.sqlite3",
    "checkpoint",
    "defect.json",
    "proof",
];

fn fixture(src: &Path) -> Check<()> {
    for dir in [
        "ops",
        "state",
        "runtime/continuous-v1/program",
        "runtime/continuous-v1/content",
    ] {
        fs::create_dir_all(src.join(dir))?;
    }
    fs::write(
        src.join(FILES[0]),
        json!({
            "synthetic":true, "project_id":SYNTHETIC_ID,"schema":1,"format":"workflow-local-v1"
        })
        .to_string(),
    )?;
    let db = open(&src.join(FILES[1]), true)?;
    db.execute_batch(
        "CREATE TABLE identity(id TEXT PRIMARY KEY,schema_version INTEGER);
         CREATE TABLE tasks(id TEXT PRIMARY KEY,body TEXT);
         CREATE TABLE events(seq INTEGER PRIMARY KEY);
         CREATE TABLE resources(task_id TEXT);
         INSERT INTO tasks VALUES ('T1','{\"task_id\":\"T1\",\"state\":\"open\"}');
         INSERT INTO events VALUES (1);",
    )?;
    db.execute("INSERT INTO identity VALUES (?1,1)", [SYNTHETIC_ID])?;
    let base = src.join("runtime").join("continuous-v1");
    for (i, lane) in ["program", "content"].into_iter().enumerate() {
        let db = open(&src.join(FILES[2 + i]), true)?;
        db.execute_batch(
            "CREATE TABLE meta(lane TEXT,root TEXT,version INTEGER,origin TEXT,stop TEXT);
             CREATE TABLE jobs(key TEXT PRIMARY KEY,prior TEXT,state TEXT,proof TEXT);
             CREATE TABLE log(seq INTEGER PRIMARY KEY,op TEXT,key TEXT,detail TEXT);
             INSERT INTO jobs VALUES ('R1',NULL,'ready',NULL);
             INSERT INTO log VALUES (1,'opened',NULL,NULL),(2,'ready','R1',NULL);",
        )?;
        db.execute(
            "INSERT INTO meta VALUES (?1,?2,1,?3,NULL)",
            params![
                lane,
                base.to_str().ok_or(Fault::UnsafeLocation)?,
                SYNTHETIC_ID
            ],
        )?;
        if i == 1 {
            db.execute("INSERT INTO log VALUES (3,'checked','R1',NULL)", [])?;
        }
    }
    fs::write(src.join("checkpoint"), b"content/R1@3")?;
    fs::write(src.join("proof"), b"regression")?;
    fs::write(
        src.join("defect.json"),
        json!({
            "id":"D1","alias":"old-D1","from":"hub/T1","to":"program/R1","proof":hash(b"regression")
        })
        .to_string(),
    )?;
    Ok(())
}

fn fingerprints(src: &Path) -> Check<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![src.to_owned()];
    while let Some(dir) = dirs.pop() {
        regular(&dir, true)?;
        for row in fs::read_dir(dir)? {
            let p = row?.path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                regular(&p, false)?;
                let id = p
                    .strip_prefix(src)
                    .map_err(|_| Fault::UnsafeLocation)?
                    .to_str()
                    .ok_or(Fault::UnsafeLocation)?
                    .replace('\\', "/");
                ensure(FILES.contains(&id.as_str()))?;
                files.insert(id, hash(&fs::read(p)?));
            }
        }
    }
    ensure(files.len() == FILES.len())?;
    Ok(files)
}

fn import(src: &Path, db: &SqliteLedger) -> Check<usize> {
    let before = fingerprints(src)?;
    let report = legacy::compare(src, &BTreeSet::new())?;
    ensure(
        report.stops.is_empty()
            && report.in_flight.is_empty()
            && report.source_conflicts.is_empty()
            && report.missing_proofs.is_empty(),
    )?;
    let defect: serde_json::Value = serde_json::from_slice(&fs::read(src.join("defect.json"))?)?;
    for field in ["from", "to"] {
        ensure(
            report
                .unmapped
                .contains(defect[field].as_str().ok_or(Fault::Corrupt)?),
        )?;
    }
    ensure(
        defect["proof"] == before["proof"]
            && defect["alias"].as_str().is_some_and(|a| !a.is_empty()),
    )?;
    let mark = fs::read_to_string(src.join("checkpoint"))?;
    let (id, seq) = mark.split_once('@').ok_or(Fault::Corrupt)?;
    ensure(
        report.unmapped.contains(id)
            && report.next["content"].as_deref() == Some(id)
            && seq.parse().ok() == Some(report.watermarks["content"]),
    )?;
    let mut index = BTreeMap::new();
    index.insert(
        "snapshot".to_owned(),
        serde_json::to_vec(&(&before, &report.watermarks, &report.next))?,
    );
    index.insert("checkpoint".to_owned(), mark.into_bytes());
    index.insert("defect".to_owned(), serde_json::to_vec(&defect)?);
    for object in &report.unmapped {
        let (lane, _) = object.split_once('/').ok_or(Fault::Corrupt)?;
        index.insert(
            object.clone(),
            serde_json::to_vec(&(SYNTHETIC_ID, object, report.watermarks[lane]))?,
        );
    }
    ensure(before == fingerprints(src)?)?;
    db.transact(|tx| {
        let old: BTreeMap<_, _> = tx.scan("v1", None, usize::MAX)?.into_iter().collect();
        if !old.is_empty() {
            return (old == index).then_some(0).ok_or(Error::InvalidData);
        }
        for (id, value) in index {
            tx.put("v1", &id, value)?;
        }
        Ok(report.unmapped.len())
    })
    .map_err(|_| Fault::Gap)
}

// 两类旧报文统一到原工程、原线和业务来源。连接号不进新幂等键。
enum Legacy<'a> {
    Route { lane: &'a str, reference: &'a str },
    Hub { key: &'a str },
}
impl Legacy<'_> {
    fn register(self) -> Check<Action> {
        let (lane, id) = match self {
            Self::Route { lane, reference } => (lane, reference),
            Self::Hub { key } => key.split_once('/').ok_or(Fault::Corrupt)?,
        };
        ensure(
            matches!(lane, "program" | "content")
                && !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        )?;
        Ok(Action::Register(Intake {
            source: format!("{SYNTHETIC_ID}/{lane}/{id}"),
            slot: lane.into(),
            priority: if id == "busy" {
                Priority::P3
            } else {
                Priority::P1
            },
            operation_required: true,
        }))
    }
}

fn race<T: Send>(f: impl Fn(u64) -> T + Sync) -> Check<[T; 2]> {
    let gate = Barrier::new(2);
    thread::scope(|scope| {
        let one = scope.spawn(|| {
            gate.wait();
            f(0)
        });
        gate.wait();
        let two = f(1);
        Ok([one.join().map_err(|_| Fault::Corrupt)?, two])
    })
}

pub(super) fn run(root: &Path) -> Check<String> {
    let src = root.join("v1");
    fixture(&src)?;
    let db = SqliteLedger::init(&root.join("v2"), "fixture")?;
    let count = import(&src, &db)?;
    let head = db.head()?;
    ensure(count == 3 && import(&src, &db)? == 0 && db.head()? == head)?;
    let records = db
        .transact(|tx| tx.scan("v1", None, usize::MAX))
        .map_err(|_| Fault::Gap)?;
    let mapped = records
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| id.contains('/'))
        .collect();
    let report = legacy::compare(&src, &mapped)?;
    ensure(report.unmapped.is_empty() && report.absent.is_empty())?;

    let service = Service::new(&db);
    let coord = Caller {
        actor: ActorId(1),
        role: Role::Coordinator,
    };
    let worker = |id| Caller {
        actor: ActorId(id),
        role: Role::Worker,
    };
    let register = |id, msg: Legacy<'_>| {
        service
            .execute(coord, CommandId(id), msg.register()?)
            .map_err(|_| Fault::Gap)
    };
    register(
        1,
        Legacy::Hub {
            key: "program/busy",
        },
    )?;
    let held = service
        .execute(worker(2), CommandId(2), Action::ClaimNext)
        .map_err(|_| Fault::Gap)?;
    let [one, two] = race(|i| {
        register(
            3 + i,
            if i == 0 {
                Legacy::Route {
                    lane: "program",
                    reference: "ref",
                }
            } else {
                Legacy::Hub { key: "program/ref" }
            },
        )
    })?;
    let first = one?;
    ensure(first == two?)?;
    ensure(service.execute(worker(3), CommandId(5), Action::ClaimNext) == Err(Error::NoReadyItem))?;
    let independent = register(
        6,
        Legacy::Hub {
            key: "content/next",
        },
    )?;
    ensure(
        service
            .execute(worker(4), CommandId(7), Action::ClaimNext)
            .map_err(|_| Fault::Gap)?
            .task
            == independent.task,
    )?;
    service
        .execute(
            worker(2),
            CommandId(8),
            Action::Update {
                task: held.task,
                expected_version: held.version,
                change: Change::Release(held.ticket.ok_or(Fault::Gap)?),
            },
        )
        .map_err(|_| Fault::Gap)?;
    let claims = race(|i| service.execute(worker(5 + i), CommandId(9 + i), Action::ClaimNext))?;
    ensure(
        claims
            .iter()
            .filter(|v| v.is_ok_and(|r| r.task == first.task && r.ticket.is_some()))
            .count()
            == 1
            && claims.contains(&Err(Error::NoReadyItem)),
    )?;
    Ok(format!(
        "A1 三库水位 {}/{}/{}，索引 {count} 项，重导新增 0，同源并发领取 1 票，独立线已领",
        report.watermarks["hub"], report.watermarks["program"], report.watermarks["content"]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_watermarks_do_not_excuse_changed_evidence_stops_or_unknown_files() {
        for (name, content) in [
            ("proof", "changed"),
            ("runtime/continuous-v1/STOP", ""),
            ("checkpoint", "content/R1@2"),
            ("unknown", ""),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("old");
            fixture(&src).unwrap();
            let db = SqliteLedger::init(&dir.path().join("new"), "fixture").unwrap();
            import(&src, &db).unwrap();
            let old = db.head().unwrap();
            fs::write(src.join(name), content).unwrap();
            assert!(import(&src, &db).is_err());
            assert_eq!(db.head().unwrap(), old);
        }
    }
}
