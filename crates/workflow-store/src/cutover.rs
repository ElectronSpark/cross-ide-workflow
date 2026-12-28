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

impl Plan {
    fn has_valid_transition(self) -> bool {
        self.operation != 0
            && self.candidate != 0
            && self.candidate != self.source.instance
            && match self.change {
                Change::Relocate { manifest } => manifest != [0; 32],
                _ => true,
            }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    Ready,
    /// Historical receipt. The target may no longer have write authority.
    AlreadyCommitted(Authority),
    Blocked(PreviewBlock),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewBlock {
    Cancelled,
    OperationConflict,
    WatermarkChanged,
    SourceChanged,
    FreezeMismatch,
    InvalidPlan,
    Stopped,
    IncompatibleReader,
    ReplicaNotCurrent,
    ReplicaContents,
    GlobalStop,
    /// The original effects are unresolved or their control records are invalid.
    ControlUnverified,
    /// The resource state is unresolved or its records are invalid.
    ResourcesUnverified,
    AuthorityExhausted,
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
fn cancellation(tx: &dyn Tx, operation: u64) -> Result<Option<Plan>> {
    tx.get("cutover_cancelled", &operation.to_string())?
        .as_deref()
        .map(decode)
        .transpose()
}

fn cancelled(tx: &dyn Tx, p: Plan) -> Result<bool> {
    let Some(old) = cancellation(tx, p.operation)? else {
        return Ok(false);
    };
    require(old == p)?;
    Ok(true)
}

enum Operation {
    Open,
    Committed(Authority),
    Blocked(PreviewBlock),
}

fn operation(tx: &dyn Tx, plan: Plan) -> Result<Operation> {
    if let Some(old) = cancellation(tx, plan.operation)? {
        return Ok(Operation::Blocked(if old == plan {
            PreviewBlock::Cancelled
        } else {
            PreviewBlock::OperationConflict
        }));
    }
    let row = tx.get(RECEIPTS, &plan.operation.to_string())?;
    let rec: Option<Receipt> = row.as_deref().map(decode).transpose()?;
    Ok(match rec {
        None => Operation::Open,
        Some(r) if r.plan == plan => Operation::Committed(r.target),
        Some(_) => Operation::Blocked(PreviewBlock::OperationConflict),
    })
}

fn saved(tx: &dyn Tx, plan: Plan) -> Result<Option<Authority>> {
    match operation(tx, plan)? {
        Operation::Open => Ok(None),
        Operation::Committed(target) => Ok(Some(target)),
        Operation::Blocked(_) => Err(Error::InvalidData),
    }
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

enum Checked {
    Ready(State),
    AlreadyCommitted(Authority),
    Blocked(PreviewBlock),
}

/// Check the same journal anchor and inputs used by commit. The next authority
/// is calculated only in memory and is never exposed by a ready preview.
fn check(tx: &dyn Tx, plan: Plan, replica: &Replica, anchor: Head) -> Result<Checked> {
    use PreviewBlock as Block;
    let blocked = |why| Ok(Checked::Blocked(why));
    match operation(tx, plan)? {
        Operation::Open => {}
        Operation::Committed(target) => return Ok(Checked::AlreadyCommitted(target)),
        Operation::Blocked(why) => return blocked(why),
    }
    let mut state = read(tx)?;
    let source = state.writer;
    require(
        source.lineage == tx.lineage()
            && [
                source.instance,
                source.generation,
                source.term,
                source.fence,
            ]
            .into_iter()
            .all(|value| value != 0)
            && state.min_reader != 0
            && state.min_reader <= state.max_writer,
    )?;
    if tx.lineage() != anchor.lineage || tx.revision() != anchor.revision {
        return blocked(Block::WatermarkChanged);
    }
    if source != plan.source {
        return blocked(Block::SourceChanged);
    }
    if state.min_reader > plan.reads_through {
        return blocked(Block::IncompatibleReader);
    }
    if state.barrier != Some(plan) {
        return blocked(Block::FreezeMismatch);
    }
    if !plan.has_valid_transition() {
        return blocked(Block::InvalidPlan);
    }
    if !state.stops.is_empty() {
        return blocked(Block::Stopped);
    }
    if replica.tip != Some(anchor) {
        return blocked(Block::ReplicaNotCurrent);
    }
    // Compare every bucket, including command-only results and pending effects.
    let mut count = 0;
    for bucket in tx.buckets()? {
        for (key, value) in tx.scan(&bucket, None, usize::MAX)? {
            if replica.view.get(&(bucket.clone(), key)) != Some(&value) {
                return blocked(Block::ReplicaContents);
            }
            count += 1;
        }
    }
    if replica.view.len() != count {
        return blocked(Block::ReplicaContents);
    }
    match workflow_application::control::check_handover(tx) {
        Ok(()) => {}
        Err(Error::Stopped) => return blocked(Block::GlobalStop),
        Err(Error::InvalidData) => return blocked(Block::ControlUnverified),
        Err(error) => return Err(error),
    }
    match workflow_application::resources::check_handover(tx) {
        Ok(()) => {}
        Err(Error::InvalidData) => return blocked(Block::ResourcesUnverified),
        Err(error) => return Err(error),
    }
    let (Some(generation), Some(term), Some(fence)) = (
        source.generation.checked_add(1),
        source.term.checked_add(1),
        source.fence.checked_add(1),
    ) else {
        return blocked(Block::AuthorityExhausted);
    };
    state.writer = Authority {
        lineage: tx.lineage(),
        instance: plan.candidate,
        generation,
        term,
        fence,
    };
    Ok(Checked::Ready(state))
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
                    && p.has_valid_transition()
                    && p.reads_through >= s.min_reader
                    && saved(tx, p)?.is_none(),
            )?;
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
        self.0.transact(|tx| saved(tx, p))
    }
    /// Read-only advice at the inspected watermark. Commit rechecks in its own transaction.
    pub fn preview(&self, p: Plan, replica: &Replica) -> Result<Preview> {
        let anchor = self.0.head().map_err(|_| Error::StoreUnavailable)?;
        self.0.transact(|tx| match check(tx, p, replica, anchor)? {
            Checked::Ready(_) => Ok(Preview::Ready),
            Checked::AlreadyCommitted(target) => Ok(Preview::AlreadyCommitted(target)),
            Checked::Blocked(why) => Ok(Preview::Blocked(why)),
        })
    }
    pub fn commit(&self, p: Plan, replica: &Replica) -> Result<Authority> {
        let anchor = self.0.head().map_err(|_| Error::StoreUnavailable)?;
        self.0.transact(|tx| {
            let mut s = match check(tx, p, replica, anchor)? {
                Checked::Ready(state) => state,
                Checked::AlreadyCommitted(target) => return Ok(target),
                Checked::Blocked(PreviewBlock::GlobalStop) => return Err(Error::Stopped),
                Checked::Blocked(_) => return Err(Error::InvalidData),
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

    fn preview_plan(gate: &Gate<'_>) -> Plan {
        Plan {
            operation: 1,
            source: gate.status().unwrap().0,
            candidate: 2,
            reads_through: 2,
            change: Change::Restart,
        }
    }

    #[test]
    fn preview_is_read_only_and_replay_keeps_the_historical_authority() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let plan = preview_plan(&gate);
        let mut replica = Replica::default();
        gate.freeze(plan).unwrap();
        let original_head = replica.follow(&db).unwrap();
        let original_journal = db.backup(None).unwrap();
        for _ in 0..2 {
            assert_eq!(gate.preview(plan, &replica), Ok(Preview::Ready));
            assert_eq!(gate.lookup(plan), Ok(None));
            assert_eq!(gate.status().unwrap().0, plan.source);
            assert_eq!(db.head().unwrap(), original_head);
            assert_eq!(db.backup(None).unwrap(), original_journal);
        }
        let committed = gate.commit(plan, &replica).unwrap();
        assert_eq!(committed.generation, plan.source.generation + 1);
        let later = Plan {
            operation: 2,
            source: committed,
            candidate: 3,
            ..plan
        };
        gate.freeze(later).unwrap();
        replica.follow(&db).unwrap();
        let current = gate.commit(later, &replica).unwrap();
        let head = db.head().unwrap();
        let stale = Replica::default();
        assert_eq!(
            gate.preview(plan, &stale),
            Ok(Preview::AlreadyCommitted(committed))
        );
        assert_eq!(gate.commit(plan, &stale), Ok(committed));
        let conflict = Plan {
            change: Change::RollForward,
            ..plan
        };
        assert_eq!(
            gate.preview(conflict, &stale),
            Ok(Preview::Blocked(PreviewBlock::OperationConflict))
        );
        assert_eq!(gate.commit(conflict, &stale), Err(Error::InvalidData));
        assert_eq!(gate.lookup(plan), Ok(Some(committed)));
        assert_eq!(gate.status().unwrap().0, current);
        assert_eq!(
            gate.write(committed, 1, |_| Ok(())),
            Err(Error::InvalidData)
        );
        assert_eq!(db.head().unwrap(), head);
    }

    #[test]
    fn a_stop_after_ready_blocks_commit_even_with_a_current_replica() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let plan = preview_plan(&gate);
        let mut replica = Replica::default();
        gate.freeze(plan).unwrap();
        replica.follow(&db).unwrap();
        assert_eq!(gate.preview(plan, &replica), Ok(Preview::Ready));
        let _stop = gate.stop().unwrap();
        let stopped_head = replica.follow(&db).unwrap();
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::Stopped))
        );
        assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
        assert_eq!(gate.lookup(plan), Ok(None));
        assert_eq!(gate.status(), Ok((plan.source, true, Some(plan))));
        assert_eq!(db.head().unwrap(), stopped_head);
    }

    #[test]
    fn advancing_the_ledger_after_ready_requires_a_fresh_replica() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let plan = preview_plan(&gate);
        let mut replica = Replica::default();
        gate.freeze(plan).unwrap();
        let inspected = replica.follow(&db).unwrap();
        assert_eq!(gate.preview(plan, &replica), Ok(Preview::Ready));

        db.transact(|tx| tx.put("cutover_test", "unrelated", vec![1]))
            .unwrap();
        let advanced = db.head().unwrap();
        assert_eq!(advanced.revision, inspected.revision + 1);
        assert_eq!(gate.status(), Ok((plan.source, false, Some(plan))));
        assert!(matches!(
            db.transact(|tx| check(tx, plan, &replica, inspected)),
            Ok(Checked::Blocked(PreviewBlock::WatermarkChanged))
        ));
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::ReplicaNotCurrent))
        );
        assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
        assert_eq!(gate.lookup(plan), Ok(None));
        assert_eq!(db.head().unwrap(), advanced);

        assert_eq!(replica.follow(&db).unwrap(), advanced);
        assert_eq!(gate.preview(plan, &replica), Ok(Preview::Ready));
        assert_eq!(
            gate.commit(plan, &replica).unwrap().instance,
            plan.candidate
        );
    }

    #[test]
    fn invalid_frozen_plans_cannot_issue_authority() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let valid = preview_plan(&gate);
        let mut replica = Replica::default();
        for plan in [
            Plan {
                operation: 0,
                ..valid
            },
            Plan {
                candidate: 0,
                ..valid
            },
            Plan {
                candidate: valid.source.instance,
                ..valid
            },
            Plan {
                change: Change::Relocate { manifest: [0; 32] },
                ..valid
            },
        ] {
            assert_eq!(gate.freeze(plan), Err(Error::InvalidData));
            // Simulate a structurally readable but invalid persisted barrier.
            db.transact(|tx| {
                let mut s = read(tx)?;
                s.barrier = Some(plan);
                save(tx, &s)
            })
            .unwrap();
            let frozen = replica.follow(&db).unwrap();
            assert_eq!(
                gate.preview(plan, &replica),
                Ok(Preview::Blocked(PreviewBlock::InvalidPlan))
            );
            assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
            assert_eq!(gate.lookup(plan), Ok(None));
            assert_eq!(gate.status(), Ok((valid.source, false, Some(plan))));
            assert_eq!(db.head().unwrap(), frozen);
            db.transact(|tx| {
                let mut s = read(tx)?;
                s.barrier = None;
                save(tx, &s)
            })
            .unwrap();
        }
    }

    #[test]
    fn exhausted_authority_counters_cannot_issue_authority() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let valid = preview_plan(&gate);
        let mut replica = Replica::default();
        for source in [
            Authority {
                generation: u64::MAX,
                ..valid.source
            },
            Authority {
                term: u64::MAX,
                ..valid.source
            },
            Authority {
                fence: u64::MAX,
                ..valid.source
            },
        ] {
            db.transact(|tx| {
                let mut s = read(tx)?;
                s.writer = source;
                s.barrier = None;
                save(tx, &s)
            })
            .unwrap();
            let plan = Plan { source, ..valid };
            gate.freeze(plan).unwrap();
            let frozen = replica.follow(&db).unwrap();
            assert_eq!(
                gate.preview(plan, &replica),
                Ok(Preview::Blocked(PreviewBlock::AuthorityExhausted))
            );
            assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
            assert_eq!(gate.lookup(plan), Ok(None));
            assert_eq!(gate.status(), Ok((source, false, Some(plan))));
            assert_eq!(db.head().unwrap(), frozen);
        }
    }

    #[test]
    fn preview_distinguishes_conflicting_numbers_and_replica_failures() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let plan = preview_plan(&gate);
        let mut replica = Replica::default();
        gate.write(plan.source, 2, |_| Ok(())).unwrap();
        let old_source = Authority {
            instance: 3,
            ..plan.source
        };
        for (proposal, reason) in [
            (plan, PreviewBlock::FreezeMismatch),
            (
                Plan {
                    source: old_source,
                    ..plan
                },
                PreviewBlock::SourceChanged,
            ),
            (
                Plan {
                    reads_through: 1,
                    ..plan
                },
                PreviewBlock::IncompatibleReader,
            ),
        ] {
            assert_eq!(
                gate.preview(proposal, &replica),
                Ok(Preview::Blocked(reason))
            );
        }
        gate.freeze(plan).unwrap();
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::ReplicaNotCurrent))
        );
        replica.follow(&db).unwrap();
        replica
            .view
            .remove(&(STATE.to_owned(), "live".to_owned()))
            .unwrap();
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::ReplicaContents))
        );
        assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
        gate.cancel(plan).unwrap();
        let head = db.head().unwrap();
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::Cancelled))
        );
        let conflict = Plan {
            candidate: 3,
            ..plan
        };
        assert_eq!(
            gate.preview(conflict, &replica),
            Ok(Preview::Blocked(PreviewBlock::OperationConflict))
        );
        assert_eq!(gate.commit(conflict, &replica), Err(Error::InvalidData));
        assert_eq!(gate.lookup(plan), Err(Error::InvalidData));
        assert_eq!(db.head().unwrap(), head);
    }

    #[test]
    fn preview_fails_closed_with_invalid_resources_or_gate_state() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("preview"), "preview").unwrap();
        let gate = Gate::start(&db, 1, 2).unwrap();
        let plan = preview_plan(&gate);
        let mut replica = Replica::default();
        gate.write(plan.source, 1, |tx| {
            tx.put("resources", "arbiter", b"{".to_vec())
        })
        .unwrap();
        gate.freeze(plan).unwrap();
        let head = replica.follow(&db).unwrap();
        assert_eq!(
            gate.preview(plan, &replica),
            Ok(Preview::Blocked(PreviewBlock::ResourcesUnverified))
        );
        assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
        assert_eq!(db.head().unwrap(), head);

        db.transact(|tx| tx.put(STATE, "live", b"{".to_vec()))
            .unwrap();
        let invalid_head = db.head().unwrap();
        assert_eq!(gate.preview(plan, &replica), Err(Error::InvalidData));
        assert_eq!(gate.commit(plan, &replica), Err(Error::InvalidData));
        assert_eq!(db.head().unwrap(), invalid_head);
    }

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
        assert_eq!(
            gate.preview(plan, &copy),
            Ok(Preview::Blocked(PreviewBlock::ControlUnverified))
        );
        assert_eq!(gate.commit(plan, &copy), Err(Error::InvalidData));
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
        assert_eq!(
            gate.preview(plan, &copy),
            Ok(Preview::Blocked(PreviewBlock::GlobalStop))
        );
        assert_eq!(gate.commit(plan, &copy), Err(Error::Stopped));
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
