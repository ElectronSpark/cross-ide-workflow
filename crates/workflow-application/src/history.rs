//! 显式的历史命令。编号空间独立于工单，权限与事务共用 S2 的同一账本。
//! 不触发调度、重发、工单状态更新或自动维修。
use crate::domain::{
    defect_links::{self, Edge, LinkChange, Target},
    defects::{At, Change, DefectId, Digest, Dossier, Finding, Refusal, Status, clean},
};
use crate::{
    Caller, Error, Ledger, Role, Service, Tx, check_access, check_write, control, counter,
    evidence, item, key, operations, read, rows, write,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeSet;

mod search;
pub(crate) use search::search_at;
pub use search::{Hit, Match, Search};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Report {
        slot: String,
        finding: Finding,
    },
    Revise {
        at: At,
        change: Change,
    },
    Link {
        version: u64,
        edit: LinkChange,
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    pub original: Digest,
    pub binding: Digest,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Envelope {
    project: [u8; 16],
    caller: Caller,
    request: RequestId,
    intent: Digest,
    original: Digest,
}
fn intent(cmd: &Command) -> Result<Digest, Error> {
    Ok(Sha256::digest(serde_json::to_vec(cmd).map_err(|_| Error::InvalidData)?).into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Applied {
    Case { at: At, status: Status, cycle: u64 },
    Relations { version: u64 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub watermark: u64,
    pub result: Result<Applied, Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Commitment {
    caller: Caller,
    command: Command,
    proof: Proof,
    outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkEvent {
    pub watermark: u64,
    pub caller: Caller,
    pub edit: LinkChange,
    pub reason: String,
    pub proof: Digest,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Links {
    pub active: BTreeSet<Edge>,
    pub timeline: Vec<LinkEvent>,
}
impl Links {
    pub fn version(&self) -> u64 {
        self.timeline.len() as u64
    }
    pub fn canonical(&self, id: DefectId) -> Result<DefectId, Error> {
        defect_links::canonical(&self.active, id).map_err(|_| Error::InvalidData)
    }
    pub fn for_target(&self, target: &Target) -> impl Iterator<Item = &Edge> {
        self.active
            .iter()
            .filter(move |e| &e.from == target || &e.to == target)
    }
    pub fn history_of(&self, target: &Target) -> impl Iterator<Item = &LinkEvent> {
        self.timeline
            .iter()
            .filter(move |e| endpoints(&e.edit).contains(&target))
    }
}

fn endpoints(edit: &LinkChange) -> Vec<&Target> {
    match edit {
        LinkChange::Add(e) | LinkChange::Retract(e) => vec![&e.from, &e.to],
        LinkChange::Correct { old, new } => vec![&old.from, &old.to, &new.from, &new.to],
    }
}
fn case(tx: &dyn Tx, id: DefectId) -> Result<Dossier, Error> {
    read(tx, "defects", &key(id.0))?.ok_or(Error::UnknownDefect)
}
fn graph(tx: &dyn Tx) -> Result<Links, Error> {
    Ok(read(tx, "defect_graph", "active")?.unwrap_or_default())
}
fn can_read(tx: &dyn Tx, c: Caller) -> Result<(), Error> {
    check_access(tx, c)?;
    if !matches!(c.role, Role::Coordinator | Role::Acceptor) {
        return Err(Error::NotAuthorized);
    }
    Ok(())
}
fn role(c: Caller, cmd: &Command) -> Result<(), Error> {
    let required = match cmd {
        Command::Revise {
            change: Change::Verified { .. } | Change::Reopened { .. },
            ..
        } => Role::Acceptor,
        _ => Role::Coordinator,
    };
    (c.role == required)
        .then_some(())
        .ok_or(Error::NotAuthorized)
}
fn guard(tx: &dyn Tx, slot: &str) -> Result<(), Error> {
    control::check_slot(tx, slot)?;
    if operations::unsettled(tx, slot)? {
        return Err(Error::Pending);
    }
    Ok(())
}

fn gate(tx: &dyn Tx, c: Caller, cmd: &Command) -> Result<(), Error> {
    role(c, cmd)?;
    check_write(tx, c)?;
    control::check_global(tx)?;
    match cmd {
        Command::Report { slot, .. } => guard(tx, slot)?,
        Command::Revise { at, .. } => guard(tx, &case(tx, at.id)?.slot)?,
        Command::Link { edit, .. } => {
            let links = graph(tx)?;
            for target in endpoints(edit) {
                match target {
                    Target::Task(id) => guard(tx, &item(tx, *id)?.intake().slot)?,
                    Target::Defect(id) => {
                        guard(tx, &case(tx, *id)?.slot)?;
                        let master = links.canonical(*id)?;
                        if master != *id {
                            guard(tx, &case(tx, master)?.slot)?
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}
fn check_proof(
    tx: &dyn Tx,
    caller: Caller,
    request: RequestId,
    cmd: &Command,
    proof: Proof,
) -> Result<(), Error> {
    let bytes = evidence::check(tx, &proof.binding)?;
    let saved: Envelope = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
    if saved
        != (Envelope {
            project: tx.lineage(),
            caller,
            request,
            intent: intent(cmd)?,
            original: proof.original,
        })
    {
        return Err(Error::CommandConflict);
    }
    evidence::check(tx, &proof.original)?;
    Ok(())
}

impl<L: Ledger> Service<L> {
    /// 宿主先核实原件，再将来源、命令和主体绑定。封存本身不等于通过审查。
    pub fn seal_history(
        &self,
        caller: Caller,
        request: RequestId,
        command: &Command,
        bytes: &[u8],
    ) -> Result<Proof, Error> {
        let project = self.0.transact(|tx| {
            gate(tx, caller, command)?;
            Ok(tx.lineage())
        })?;
        let original = self.seal(bytes)?;
        let envelope = Envelope {
            project,
            caller,
            request,
            intent: intent(command)?,
            original,
        };
        let binding = self.seal(&serde_json::to_vec(&envelope).map_err(|_| Error::InvalidData)?)?;
        Ok(Proof { original, binding })
    }

    pub fn submit_history(
        &self,
        caller: Caller,
        request: RequestId,
        command: Command,
        proof: Proof,
    ) -> Result<Outcome, Error> {
        self.0.transact(|tx| {
            can_read(tx, caller)?;
            role(caller, &command)?;
            let k = key(request.0);
            if let Some(old) = read::<Commitment>(tx, "history_commands", &k)? {
                if (old.caller, &old.command, old.proof) != (caller, &command, proof) {
                    return Err(Error::CommandConflict);
                }
                return Ok(old.outcome);
            }
            gate(tx, caller, &command)?;
            check_proof(tx, caller, request, &command, proof)?;
            let watermark = tx
                .revision()
                .checked_add(1)
                .ok_or(Error::SequenceExhausted)?;
            let result = match execute(tx, caller, &command, proof.original, watermark) {
                Ok(v) => Ok(v),
                Err(e @ (Error::StaleVersion | Error::SourceConflict | Error::History(_))) => {
                    Err(e)
                }
                Err(other) => return Err(other),
            };
            let outcome = Outcome { watermark, result };
            write(
                tx,
                "history_commands",
                &k,
                &Commitment {
                    caller,
                    command,
                    proof,
                    outcome,
                },
            )?;
            Ok(outcome)
        })
    }

    pub fn history_receipt(
        &self,
        caller: Caller,
        request: RequestId,
    ) -> Result<Option<Outcome>, Error> {
        self.0.transact(|tx| {
            can_read(tx, caller)?;
            Ok(read::<Commitment>(tx, "history_commands", &key(request.0))?
                .filter(|c| c.caller == caller)
                .map(|c| c.outcome))
        })
    }
    pub fn dossier(&self, caller: Caller, id: DefectId) -> Result<Dossier, Error> {
        self.0.transact(|tx| {
            can_read(tx, caller)?;
            case(tx, id)
        })
    }
    pub fn history_links(&self, caller: Caller) -> Result<Links, Error> {
        self.0.transact(|tx| {
            can_read(tx, caller)?;
            graph(tx)
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Origin {
    slot: String,
    finding: Finding,
    proof: Digest,
    applied: Applied,
}

fn fingerprint(slot: &str, f: &Finding, cause: &str) -> Result<String, Error> {
    let identity = ("defect/v1", slot, f.signal.fingerprint(), cause);
    let serialized = serde_json::to_string(&identity).map_err(|_| Error::InvalidData)?;
    Ok(serialized)
}

fn matched(tx: &dyn Tx, slot: &str, f: &Finding) -> Result<Option<Dossier>, Error> {
    let Some(cause) = &f.cause else {
        return Ok(None);
    };
    let index = fingerprint(slot, f, cause)?;
    let Some(id) = read(tx, "defect_keys", &index)? else {
        return Ok(None);
    };
    let old = case(tx, id)?;
    if !old.matches(slot, f) {
        return Err(Error::InvalidData);
    }
    Ok(Some(old))
}

fn registered(
    tx: &dyn Tx,
    slot: &str,
    f: &Finding,
    proof: Digest,
    id: Option<DefectId>,
) -> Result<Option<Applied>, Error> {
    if let Some(old) = read::<Origin>(tx, "defect_sources", &f.source)? {
        if slot == old.slot
            && *f == old.finding
            && proof == old.proof
            && matches!(old.applied,Applied::Case{at,..} if id.is_none_or(|i|i==at.id))
        {
            return Ok(Some(old.applied));
        }
        return Err(Error::SourceConflict);
    }
    Ok(None)
}

fn require_primary(tx: &dyn Tx, id: DefectId) -> Result<(), Error> {
    if graph(tx)?.canonical(id)? != id {
        return Err(Error::History(Refusal::DuplicateAlias));
    }
    Ok(())
}

fn execute(
    tx: &mut dyn Tx,
    caller: Caller,
    command: &Command,
    proof: Digest,
    watermark: u64,
) -> Result<Applied, Error> {
    let proof_id = format!("{proof:02x?}");
    let finding = match command {
        Command::Report { slot, finding } => {
            if let Some(old) = registered(tx, slot, finding, proof, None)? {
                return Ok(old);
            }
            Some(finding)
        }
        Command::Revise {
            at,
            change: Change::Observed(f),
        } => {
            if let Some(old) = registered(tx, &case(tx, at.id)?.slot, f, proof, Some(at.id))? {
                return Ok(old);
            }
            Some(f)
        }
        _ => None,
    };
    if tx.get("history_proofs", &proof_id)?.is_some() {
        return Err(Error::History(Refusal::ReusedProof));
    }
    // 所有业务拒绝必须在第一次 put 前返回。
    let mut created = false;
    let dossier = match command {
        Command::Report { slot, finding } => {
            if let Some(mut old) = matched(tx, slot, finding)? {
                require_primary(tx, old.id)?;
                old.apply(
                    caller.actor,
                    proof,
                    watermark,
                    Change::Observed(finding.clone()),
                )
                .map_err(Error::History)?;
                old
            } else {
                let id = DefectId(
                    counter(tx, "defects")?
                        .checked_add(1)
                        .ok_or(Error::SequenceExhausted)?,
                );
                created = true;
                Dossier::open(
                    id,
                    slot.clone(),
                    finding.clone(),
                    caller.actor,
                    proof,
                    watermark,
                )
                .map_err(Error::History)?
            }
        }
        Command::Revise { at, change } => {
            let mut old = case(tx, at.id)?;
            require_primary(tx, old.id)?;
            if old.at() != *at {
                return Err(Error::StaleVersion);
            }
            old.apply(caller.actor, proof, watermark, change.clone())
                .map_err(Error::History)?;
            old
        }
        Command::Link {
            version,
            edit,
            reason,
        } => {
            let mut links = graph(tx)?;
            if links.version() != *version {
                return Err(Error::StaleVersion);
            }
            if !clean(&[reason]) {
                return Err(Error::History(Refusal::Invalid));
            }
            let active = defect_links::apply(&links.active, edit)
                .map_err(|e| Error::History(Refusal::InvalidLink(e)))?;
            if active != links.active {
                // B 并入 C 也会改变 A→B 的实际主单。必须把受影响的整条链纳入核权。
                check_masters(tx, &links.active, &active)?;
                links.active = active;
                links.timeline.push(LinkEvent {
                    watermark,
                    caller,
                    edit: edit.clone(),
                    reason: reason.clone(),
                    proof,
                });
                write(tx, "defect_graph", "active", &links)?;
                write(tx, "history_proofs", &proof_id, &watermark)?;
            }
            return Ok(Applied::Relations {
                version: links.version(),
            });
        }
    };
    if let Some(cause) = dossier.cause() {
        let index = fingerprint(&dossier.slot, dossier.original(), cause)?;
        match read::<DefectId>(tx, "defect_keys", &index)? {
            Some(id) if id != dossier.id => return Err(Error::History(Refusal::Conflict)),
            Some(_) => {}
            None => write(tx, "defect_keys", &index, &dossier.id)?,
        }
    }
    let applied = Applied::Case {
        at: dossier.at(),
        status: dossier.status,
        cycle: dossier.cycle,
    };
    if created {
        write(tx, "counters", "defects", &dossier.id.0)?
    }
    if let Some(f) = finding {
        write(
            tx,
            "defect_sources",
            &f.source,
            &Origin {
                slot: dossier.slot.clone(),
                finding: f.clone(),
                proof,
                applied,
            },
        )?;
    }
    write(tx, "defects", &key(dossier.id.0), &dossier)?;
    write(tx, "history_proofs", &proof_id, &watermark)?;
    Ok(applied)
}

fn check_masters(
    tx: &dyn Tx,
    before: &BTreeSet<Edge>,
    after: &BTreeSet<Edge>,
) -> Result<(), Error> {
    let old = defect_links::roots(before).map_err(|_| Error::InvalidData)?;
    let new = defect_links::roots(after).map_err(|_| Error::InvalidData)?;
    let changes = old
        .keys()
        .chain(new.keys())
        .filter(|id| old.get(id) != new.get(id))
        .copied()
        .collect::<BTreeSet<_>>();
    for id in &changes {
        guard(tx, &case(tx, *id)?.slot)?;
        for master in [old.get(id), new.get(id)].into_iter().flatten() {
            guard(tx, &case(tx, *master)?.slot)?;
        }
    }
    for id in changes {
        if let Some(parent) = new.get(&id) {
            let child = case(tx, id)?;
            let root = case(tx, *parent)?;
            if child.cause().is_some()
                && root.cause().is_none()
                && child.slot == root.slot
                && child.original().signal.fingerprint() == root.original().signal.fingerprint()
            {
                // 已确认根因的单保留索引，不能被同指纹、未归因的主单遮蔽。
                return Err(Error::History(Refusal::Conflict));
            }
        }
    }
    Ok(())
}
