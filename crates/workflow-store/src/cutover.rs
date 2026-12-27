//! A fixed SQLite writer with a read-only follower. A trusted host owns the ledger.
//! A generation change grants no provider, filesystem or external resource access.
use crate::{Fault, Head, SqliteLedger, journal::Segment};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use workflow_application::{Error, Ledger, Tx};
type Result<T> = std::result::Result<T, Error>;
const STATE: &str = "cutover";
const RECEIPTS: &str = "cutover_receipts";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authority {
    lineage: [u8; 16],
    pub instance: u64,
    pub generation: u64,
    pub term: u64,
    pub fence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Restart,
    Relocate { manifest: [u8; 32] },
    RollForward,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub operation: u64,
    pub source: Authority,
    pub candidate: u64,
    pub reads_through: u32,
    pub change: Change,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    writer: Authority,
    min_reader: u32,
    max_writer: u32,
    barrier: Option<Plan>,
    stops: std::collections::BTreeSet<u64>,
    mapping: Option<[u8; 32]>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    plan: Plan,
    checkpoint: Head,
    target: Authority,
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::InvalidData)
}
fn decode<T: DeserializeOwned>(v: &[u8]) -> Result<T> {
    serde_json::from_slice(v).map_err(|_| Error::InvalidData)
}
fn read(tx: &dyn Tx) -> Result<State> {
    decode(&tx.get(STATE, "live")?.ok_or(Error::InvalidData)?)
}
fn save(tx: &mut dyn Tx, state: &State) -> Result<()> {
    tx.put(
        STATE,
        "live",
        serde_json::to_vec(state).map_err(|_| Error::InvalidData)?,
    )
}
fn cancelled(tx: &dyn Tx, p: Plan) -> Result<bool> {
    let key = p.operation.to_string();
    let Some(raw) = tx.get("cutover_cancelled", &key)? else {
        return Ok(false);
    };
    require(decode::<Plan>(&raw)? == p)?;
    Ok(true)
}
fn saved(tx: &dyn Tx, plan: Plan) -> Result<Option<Receipt>> {
    require(!cancelled(tx, plan)?)?;
    let row = tx.get(RECEIPTS, &plan.operation.to_string())?;
    let rec: Option<Receipt> = row.as_deref().map(decode).transpose()?;
    require(rec.as_ref().is_none_or(|r| r.plan == plan))?;
    Ok(rec)
}

/// Materialize a validated journal prefix. A failed conversion leaves the last
/// consistent prefix intact. There is no adapter, command handler or write port here.
#[derive(Default)]
pub struct Replica {
    tip: Option<Head>,
    view: BTreeMap<(String, String), Vec<u8>>,
}
impl Replica {
    pub fn follow(&mut self, ledger: &SqliteLedger) -> std::result::Result<Head, Fault> {
        let data = ledger.backup(self.tip)?;
        self.extend(&data, ledger.head()?)
    }
    fn extend(&mut self, data: &[u8], expected: Head) -> std::result::Result<Head, Fault> {
        let part: Segment = serde_json::from_slice(data)?;
        if part.tip != expected || (self.tip.is_none() && part.base.revision != 0) {
            return Err(Fault::Gap);
        }
        let mut view = self.view.clone();
        let head = part.replay(self.tip.unwrap_or(part.base), |_, _, rows| {
            for (bucket, key, bytes) in rows {
                if bucket == STATE {
                    let _: State = serde_json::from_slice(&bytes)?;
                }
                if bucket == RECEIPTS {
                    let _: Receipt = serde_json::from_slice(&bytes)?;
                }
                view.insert((bucket, key), bytes);
            }
            Ok(())
        })?;
        self.view = view;
        self.tip = Some(head);
        Ok(head)
    }
}

#[derive(Clone, Copy)]
pub struct Stop {
    lineage: [u8; 16],
    order: u64,
}
struct Fenced<'a>(&'a Gate<'a>, Authority, u32);
impl Ledger for Fenced<'_> {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T>) -> Result<T> {
        self.0.write(self.1, self.2, op)
    }
}
pub struct Gate<'a>(&'a SqliteLedger);
impl<'a> Gate<'a> {
    pub fn start(ledger: &'a SqliteLedger, instance: u64, readable: u32) -> Result<Self> {
        ledger.transact(|tx| {
            require(instance != 0 && readable >= 1 && tx.get(STATE, "live")?.is_none())?;
            let lineage = tx.lineage();
            save(
                tx,
                &State {
                    writer: Authority {
                        lineage,
                        instance,
                        generation: 1,
                        term: 1,
                        fence: 1,
                    },
                    min_reader: 1,
                    max_writer: readable,
                    barrier: None,
                    stops: Default::default(),
                    mapping: None,
                },
            )
        })?;
        Ok(Self(ledger))
    }
    pub fn open(ledger: &'a SqliteLedger) -> Result<Self> {
        ledger.transact(|tx| read(tx).map(|_| ()))?;
        Ok(Self(ledger))
    }
    pub fn status(&self) -> Result<(Authority, bool, Option<Plan>)> {
        self.0.transact(|tx| {
            let s = read(tx)?;
            Ok((s.writer, !s.stops.is_empty(), s.barrier))
        })
    }
    /// Only for trusted, transactional ledger commands. No external effects.
    pub fn write<T>(
        &self,
        ticket: Authority,
        format: u32,
        op: impl FnOnce(&mut dyn Tx) -> Result<T>,
    ) -> Result<T> {
        self.0.transact(|tx| {
            let mut s = read(tx)?;
            workflow_application::control::check_global(tx)?;
            require(
                s.writer == ticket
                    && s.stops.is_empty()
                    && s.barrier.is_none()
                    && (1..=s.max_writer).contains(&format),
            )?;
            if format > s.min_reader {
                s.min_reader = format;
                save(tx, &s)?
            }
            op(tx)
        })
    }
    /// A stop is always accepted. Only an independently verified control path
    /// may lift it, and never while an earlier handoff remains pending.
    pub fn stop(&self) -> Result<Stop> {
        self.0.transact(|tx| {
            let mut s = read(tx)?;
            let order = tx
                .revision()
                .checked_add(1)
                .ok_or(Error::SequenceExhausted)?;
            require(s.stops.insert(order))?;
            save(tx, &s)?;
            Ok(Stop {
                lineage: tx.lineage(),
                order,
            })
        })
    }
    pub fn resume(&self, stop: Stop, observed: Head) -> Result<()> {
        require(self.0.head().map_err(|_| Error::StoreUnavailable)? == observed)?;
        self.0.transact(|tx| {
            let mut s = read(tx)?;
            require(
                s.barrier.is_none()
                    && observed.revision == tx.revision()
                    && observed.lineage == tx.lineage()
                    && stop.lineage == tx.lineage()
                    && s.stops.remove(&stop.order),
            )?;
            save(tx, &s)
        })
    }
    pub fn port(&self, ticket: Authority, format: u32) -> impl Ledger + '_ {
        Fenced(self, ticket, format)
    }
    pub fn freeze(&self, p: Plan) -> Result<()> {
        self.0.transact(|tx| {
            let mut s = read(tx)?;
            require(
                s.stops.is_empty()
                    && s.writer == p.source
                    && p.operation != 0
                    && p.candidate != 0
                    && p.candidate != s.writer.instance
                    && p.reads_through >= s.min_reader
                    && saved(tx, p)?.is_none(),
            )?;
            if let Change::Relocate { manifest } = p.change {
                require(manifest != [0; 32])?
            }
            if let Some(old) = s.barrier {
                return require(old == p);
            }
            s.barrier = Some(p);
            save(tx, &s)
        })
    }
    pub fn cancel(&self, p: Plan) -> Result<()> {
        self.0.transact(|tx| {
            let mut s = read(tx)?;
            if cancelled(tx, p)? {
                return Ok(());
            }
            require(s.barrier == Some(p) && s.writer == p.source)?;
            tx.put(
                "cutover_cancelled",
                &p.operation.to_string(),
                serde_json::to_vec(&p).map_err(|_| Error::InvalidData)?,
            )?;
            s.barrier = None;
            save(tx, &s)
        })
    }
    pub fn is_cancelled(&self, p: Plan) -> Result<bool> {
        self.0.transact(|tx| cancelled(tx, p))
    }
    pub fn lookup(&self, p: Plan) -> Result<Option<Authority>> {
        self.0.transact(|tx| Ok(saved(tx, p)?.map(|r| r.target)))
    }
    pub fn commit(&self, p: Plan, replica: &Replica) -> Result<Authority> {
        let anchor = self.0.head().map_err(|_| Error::StoreUnavailable)?;
        self.0.transact(|tx| {
            if let Some(r) = saved(tx, p)? {
                return Ok(r.target);
            }
            let mut s = read(tx)?;
            require(
                tx.lineage() == anchor.lineage
                    && tx.revision() == anchor.revision
                    && replica.tip == Some(anchor)
                    && s.barrier == Some(p)
                    && s.writer == p.source
                    && s.stops.is_empty()
                    && s.min_reader <= p.reads_through,
            )?;
            // Compare every bucket, including command-only results and pending effects.
            let mut count = 0;
            for b in tx.buckets()? {
                for (k, v) in tx.scan(&b, None, usize::MAX)? {
                    require(replica.view.get(&(b.clone(), k)) == Some(&v))?;
                    count += 1;
                }
            }
            require(replica.view.len() == count)?;
            workflow_application::control::check_handover(tx)?;
            workflow_application::resources::check_handover(tx)?;
            let inc = |n: u64| n.checked_add(1).ok_or(Error::InvalidData);
            s.writer = Authority {
                lineage: tx.lineage(),
                instance: p.candidate,
                generation: inc(s.writer.generation)?,
                term: inc(s.writer.term)?,
                fence: inc(s.writer.fence)?,
            };
            s.barrier = None;
            s.max_writer = p.reads_through;
            if let Change::Relocate { manifest } = p.change {
                s.mapping = Some(manifest)
            }
            let receipt = Receipt {
                plan: p,
                checkpoint: anchor,
                target: s.writer,
            };
            save(tx, &s)?;
            tx.put(
                RECEIPTS,
                &p.operation.to_string(),
                serde_json::to_vec(&receipt).map_err(|_| Error::InvalidData)?,
            )?;
            Ok(s.writer)
        })
    }
}

fn scenario(ledger: &SqliteLedger, manifest: [u8; 32]) -> Result<Vec<String>> {
    let gate = Gate::start(ledger, 1, 1)?;
    let old = gate.status()?.0;
    let restart = Plan {
        operation: 10,
        source: old,
        candidate: 2,
        reads_through: 2,
        change: Change::Restart,
    };
    let move_plan = Plan {
        operation: 11,
        candidate: 3,
        change: Change::Relocate { manifest },
        ..restart
    };
    let mut copy = Replica::default();
    let sync = |c: &mut Replica| c.follow(ledger).map_err(|_| Error::StoreUnavailable);
    let first = sync(&mut copy)?;
    gate.write(old, 1, |tx| {
        tx.put("commands_demo", "empty-claim", b"no-work".to_vec())
    })?;
    let delta = ledger
        .backup(Some(first))
        .map_err(|_| Error::StoreUnavailable)?;
    let tip = ledger.head().map_err(|_| Error::StoreUnavailable)?;
    require(copy.extend(&delta[..delta.len() / 2], tip).is_err() && copy.tip == Some(first))?;
    sync(&mut copy)?;
    require(
        gate.freeze(Plan {
            reads_through: 0,
            ..restart
        })
        .is_err(),
    )?;
    gate.freeze(restart)?;
    require(gate.freeze(move_plan).is_err() && gate.commit(restart, &copy).is_err())?;
    require(gate.write(old, 1, |_| Ok(())).is_err())?;
    sync(&mut copy)?;
    let stop = gate.stop()?;
    require(gate.commit(restart, &copy).is_err())?;
    let stopped = sync(&mut copy)?;
    require(gate.commit(restart, &copy).is_err() && gate.resume(stop, stopped).is_err())?;
    gate.cancel(restart)?;
    require(gate.resume(stop, stopped).is_err())?;
    gate.resume(stop, sync(&mut copy)?)?;
    require(
        gate.is_cancelled(restart)?
            && gate.freeze(restart).is_err()
            && gate
                .freeze(Plan {
                    candidate: 9,
                    ..restart
                })
                .is_err(),
    )?;
    let restart = Plan {
        operation: 13,
        ..restart
    };
    gate.freeze(restart)?;
    sync(&mut copy)?;
    require(gate.lookup(restart)?.is_none())?;
    let new = gate.commit(restart, &copy)?;
    require(gate.lookup(restart)? == Some(new) && gate.commit(restart, &copy)? == new)?;
    require(
        gate.commit(
            Plan {
                candidate: 8,
                ..restart
            },
            &copy,
        )
        .is_err(),
    )?;
    for stale in [
        old,
        Authority { instance: 1, ..new },
        Authority {
            generation: 1,
            ..new
        },
        Authority { term: 1, ..new },
        Authority { fence: 1, ..new },
    ] {
        require(gate.write(stale, 1, |_| Ok(())).is_err())?;
    }
    gate.write(new, 2, |tx| tx.put("work_demo", "next", b"taken".to_vec()))?;
    let fallback = Plan {
        operation: 12,
        source: new,
        candidate: 1,
        reads_through: 1,
        change: Change::RollForward,
    };
    require(gate.freeze(fallback).is_err())?;
    let compatible = Plan {
        reads_through: 2,
        ..fallback
    };
    gate.freeze(compatible)?;
    require(gate.commit(compatible, &copy).is_err())?;
    sync(&mut copy)?;
    let recovered = gate.commit(compatible, &copy)?;
    require(recovered.generation == 3)?;
    let transfer = Plan {
        source: recovered,
        ..move_plan
    };
    gate.freeze(transfer)?;
    sync(&mut copy)?;
    let after = gate.commit(transfer, &copy)?;
    gate.write(after, 2, |tx| {
        require(
            read(tx)?.mapping == Some(manifest)
                && tx.get("work_demo", "next")?.as_deref() == Some(&b"taken"[..])
                && tx.get("commands_demo", "empty-claim")?.is_some(),
        )?;
        tx.put("work_demo", "next", b"delivered".to_vec())
    })?;
    require(gate.lookup(restart)? == Some(new) && gate.status()?.0 == after)?;
    Ok(vec![
        "E1: command-only advance, interrupted conversion, prefix retry, final replay".into(),
        "E2 E3: original receipt replay, stop during freeze, migration serialized".into(),
        "E5 I6: stale identities refused, compatible forward handback, mapped work delivered"
            .into(),
    ])
}

pub fn exercise() -> std::result::Result<Vec<String>, String> {
    let manifest = crate::relocation::verified_manifest()?;
    let temp = tempfile::tempdir().map_err(|_| "private directory unavailable")?;
    let db =
        SqliteLedger::init(&temp.path().join("ledger"), "lab").map_err(|e| format!("{e:?}"))?;
    scenario(&db, manifest).map_err(|e| format!("S5d {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    fn pending_effect_and_global_stop_prevent_transfer() {
        use workflow_application::{Service, control::StopScope};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ledger");
        let db = SqliteLedger::init(&path, "effects").unwrap();
        let gate = Gate::start(&db, 1, 1).unwrap();
        let source = gate.status().unwrap().0;
        let plan = Plan {
            source,
            operation: 1,
            candidate: 2,
            reads_through: 1,
            change: Change::Restart,
        };
        let mut copy = Replica::default();
        gate.write(source, 1, |tx| tx.put("pending", "example", b"9".to_vec()))
            .unwrap();
        gate.freeze(plan).unwrap();
        copy.follow(&db).unwrap();
        assert!(gate.commit(plan, &copy).is_err());
        gate.cancel(plan).unwrap();
        let plan = Plan {
            operation: 2,
            ..plan
        };
        gate.write(source, 1, |tx| {
            tx.put("pending", "example", b"null".to_vec())
        })
        .unwrap();
        gate.freeze(plan).unwrap();
        drop(db);
        let db = SqliteLedger::open(&path, "effects").unwrap();
        let service = Service::new(db);
        service.stop(StopScope::Global).unwrap();
        drop(service);
        let db = SqliteLedger::open(&path, "effects").unwrap();
        let gate = Gate::open(&db).unwrap();
        copy.follow(&db).unwrap();
        assert!(gate.commit(plan, &copy).is_err());
        assert!(gate.lookup(plan).unwrap().is_none());
        assert!(SqliteLedger::open(&path, "effects").is_err());
        drop(db);
        assert!(SqliteLedger::open(&temp.path().join("unknown"), "effects").is_err());
    }

    #[test]
    fn lineages_and_independent_stops() {
        let root = tempfile::tempdir().unwrap();
        let a = SqliteLedger::init(&root.path().join("a"), "demo").unwrap();
        let b = SqliteLedger::init(&root.path().join("b"), "demo").unwrap();
        let first = Gate::start(&a, 1, 1).unwrap();
        let second = Gate::start(&b, 1, 1).unwrap();
        let ticket = first.status().unwrap().0;
        assert!(second.write(ticket, 1, |_| Ok(())).is_err());
        let s1 = first.stop().unwrap();
        let previous = a.head().unwrap();
        let s2 = first.stop().unwrap();
        assert!(first.resume(s1, previous).is_err());
        first.resume(s1, a.head().unwrap()).unwrap();
        assert!(first.resume(s1, a.head().unwrap()).is_err());
        assert!(first.write(ticket, 1, |_| Ok(())).is_err());
        first.resume(s2, a.head().unwrap()).unwrap();
        first.write(ticket, 1, |_| Ok(())).unwrap();
    }

    #[test]
    fn final_state_and_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&tmp.path().join("a"), "lab").unwrap();
        assert_eq!(scenario(&db, [7; 32]).unwrap().len(), 3);
    }
    #[test]
    fn one_gate_for_both_callers() {
        use std::sync::Barrier;
        let tmp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&tmp.path().join("race"), "lab").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let source = gate.status().unwrap().0;
        let barrier = Barrier::new(2);
        let run = |operation| {
            barrier.wait();
            gate.freeze(Plan {
                operation,
                source,
                candidate: operation,
                reads_through: 2,
                change: if operation == 2 {
                    Change::Restart
                } else {
                    Change::Relocate { manifest: [5; 32] }
                },
            })
        };
        std::thread::scope(|scope| {
            let a = scope.spawn(|| run(2));
            let b = run(3);
            assert_ne!(a.join().unwrap().is_ok(), b.is_ok());
        });
    }
    #[test]
    fn process_boundary() {
        const NAME: &str = "WORKFLOW_TEST_CUTOVER";
        if let Some(dir) = std::env::var_os(NAME) {
            let db = SqliteLedger::open(std::path::Path::new(&dir), "process-test").unwrap();
            let gate = Gate::open(&db).unwrap();
            let plan = gate.status().unwrap().2.unwrap();
            let mut copy = Replica::default();
            copy.follow(&db).unwrap();
            if std::env::var_os("WORKFLOW_TEST_AFTER").is_some() {
                gate.commit(plan, &copy).unwrap();
                std::process::exit(92);
            }
            std::process::exit(91);
        }
        for after in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("db");
            let db = SqliteLedger::init(&dir, "process-test").unwrap();
            let g = Gate::start(&db, 1, 1).unwrap();
            let plan = Plan {
                source: g.status().unwrap().0,
                operation: 4,
                candidate: 2,
                reads_through: 1,
                change: Change::Restart,
            };
            g.freeze(plan).unwrap();
            drop(db);
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "cutover::tests::process_boundary"])
                .env(NAME, &dir)
                .env_remove("WORKFLOW_TEST_AFTER");
            if after {
                cmd.env("WORKFLOW_TEST_AFTER", "yes");
            }
            assert_eq!(
                cmd.status().unwrap().code(),
                Some(if after { 92 } else { 91 })
            );
            let db = SqliteLedger::open(&dir, "process-test").unwrap();
            let gate = Gate::open(&db).unwrap();
            assert_eq!(gate.lookup(plan).unwrap().is_some(), after);
            assert_eq!(
                gate.status().unwrap().0.generation,
                if after { 2 } else { 1 }
            );
            let mut copy = Replica::default();
            copy.follow(&db).unwrap();
            assert_eq!(gate.commit(plan, &copy).unwrap().generation, 2);
            assert_eq!(gate.commit(plan, &copy).unwrap().generation, 2);
        }
    }
}
