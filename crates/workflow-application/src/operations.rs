//! 单工程的手动投递、模拟效果对账和离线规则预演。这里没有适配器或自动续办入口。
use crate::domain::work::TaskId;
use crate::query::QueueStage;
use crate::{
    Caller, CommandId, Error, Event, Ledger, Role, Service, Tx, check_access, check_write, control,
    item, key, read, rows, write,
};
use serde::{Deserialize, Serialize};

/// 发件与投影仅含已提交事件的定位和进度，不复制票据、材料和复核意见。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub sequence: u64,
    pub command: CommandId,
    pub task: TaskId,
    pub version: u64,
    pub revision: u64,
    pub stage: QueueStage,
}

impl From<&Event> for Notice {
    fn from(event: &Event) -> Self {
        let receipt = event.receipt;
        Self {
            sequence: receipt.sequence,
            command: event.command,
            task: receipt.task,
            version: receipt.version,
            revision: receipt.revision,
            stage: receipt.stage.into(),
        }
    }
}

fn coordinator(caller: Caller) -> Result<(), Error> {
    (caller.role == Role::Coordinator)
        .then_some(())
        .ok_or(Error::NotAuthorized)
}

pub(crate) fn on_event(tx: &mut dyn Tx, event: &Event) -> Result<(), Error> {
    let notice = Notice::from(event);
    let key = key(notice.sequence);
    if notice.sequence == 0 || read::<Notice>(tx, "outbox", &key)?.is_some() {
        return Err(Error::InvalidData);
    }
    write(tx, "outbox", &key, &notice)
}

pub(crate) fn source(tx: &dyn Tx, sequence: u64) -> Result<(Notice, Caller), Error> {
    let key = key(sequence);
    let event = read::<Event>(tx, "events", &key)?.ok_or(Error::Gap)?;
    let notice = read::<Notice>(tx, "outbox", &key)?.ok_or(Error::Gap)?;
    if sequence == 0 || notice.sequence != sequence || notice != Notice::from(&event) {
        return Err(Error::InvalidData);
    }
    Ok((notice, event.caller))
}

pub(crate) fn position(tx: &dyn Tx, consumer: &str) -> Result<u64, Error> {
    if consumer.is_empty() || consumer.trim() != consumer || consumer.contains('\0') {
        return Err(Error::InvalidData);
    }
    let Some(cursor) = read::<u64>(tx, "cursors", consumer)? else {
        return Ok(0);
    };
    let received = read::<Notice>(tx, "inbox", &format!("{consumer}:{cursor:020}"))?;
    if received != Some(source(tx, cursor)?.0) {
        return Err(Error::Gap);
    }
    Ok(cursor)
}

/// 先核对原件。重复投递不能重写投影；游标、收件和逐单投影一起提交。
pub(crate) fn consume(tx: &mut dyn Tx, consumer: &str, notice: Notice) -> Result<bool, Error> {
    let cursor = position(tx, consumer)?;
    let sequence = notice.sequence;
    let key = format!("{consumer}:{sequence:020}");
    let received = read::<Notice>(tx, "inbox", &key)?;
    if sequence <= cursor {
        return (received == Some(notice))
            .then_some(false)
            .ok_or(Error::Gap);
    }
    if sequence != cursor + 1 || received.is_some() {
        return Err(Error::Gap);
    }
    let projection = format!("{consumer}:{:020}", notice.task.0);
    write(tx, "inbox", &key, &notice)?;
    write(tx, "projection", &projection, &notice)?;
    write(tx, "cursors", consumer, &sequence)?;
    Ok(true)
}

/// 仅描述模拟意图，金额以合成的最小单位计。每个事件至多绑定一项意图。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Intent {
    Send,
    Charge(u64),
    Publish,
}

/// 终局携带模拟端原号回执的摘要。没有回执时只能保持待核。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Effect {
    Pending,
    Applied([u8; 32]),
    NotApplied([u8; 32]),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub origin: Notice,
    pub requested_by: Caller,
    pub intent: Intent,
    pub result: Effect,
    pub confirmed_by: Option<Caller>,
    slot: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Proof {
    lineage: [u8; 16],
    sequence: u64,
    intent: Intent,
    applied: bool,
    original: [u8; 32],
}

fn operation(tx: &dyn Tx, sequence: u64) -> Result<Option<Operation>, Error> {
    let row = read::<Operation>(tx, "operations", &key(sequence))?;
    if let Some(op) = &row
        && (op.origin != source(tx, sequence)?.0
            || (op.result == Effect::Pending) != op.confirmed_by.is_none())
    {
        return Err(Error::InvalidData);
    }
    Ok(row)
}

fn pending(tx: &dyn Tx, slot: &str) -> Result<Option<u64>, Error> {
    Ok(read::<Option<u64>>(tx, "pending", slot)?.flatten())
}

pub(crate) fn unsettled(tx: &dyn Tx, slot: &str) -> Result<bool, Error> {
    Ok(pending(tx, slot)?.is_some())
}

pub(crate) fn any_unsettled(tx: &dyn Tx) -> Result<bool, Error> {
    Ok(rows::<Option<u64>>(tx, "pending")?
        .iter()
        .any(|(_, id)| id.is_some()))
}

impl<L: Ledger> Service<L> {
    /// 由宿主逐条指定序号。补投和重建只更新本消费方的本地投影。
    pub fn consume(&self, caller: Caller, consumer: &str, sequence: u64) -> Result<bool, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_write(tx, caller)?;
            if consumer.starts_with("flow/") {
                return Err(Error::NotAuthorized);
            }
            let notice = source(tx, sequence)?.0;
            consume(tx, consumer, notice)
        })
    }

    pub fn cursor(&self, caller: Caller, consumer: &str) -> Result<u64, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_access(tx, caller)?;
            position(tx, consumer)
        })
    }

    pub fn projection(
        &self,
        caller: Caller,
        consumer: &str,
        task: TaskId,
    ) -> Result<Option<Notice>, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_access(tx, caller)?;
            let cursor = position(tx, consumer)?;
            let last = read::<Notice>(tx, "projection", &format!("{consumer}:{:020}", task.0))?;
            if let Some(notice) = last
                && (notice.task != task
                    || notice.sequence > cursor
                    || source(tx, notice.sequence)?.0 != notice)
            {
                return Err(Error::Gap);
            }
            Ok(last)
        })
    }

    /// 唯一一次 Ok 才准宿主在事务外模拟调用。提交不明、调用无响应或崩溃均查原号。
    /// 工程内用事件号作操作号，改意图、换主体或换消费方都不能重做同一事件。
    pub fn begin_effect(&self, caller: Caller, sequence: u64, intent: Intent) -> Result<(), Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_write(tx, caller)?;
            if let Some(op) = operation(tx, sequence)? {
                return Err(
                    if op.requested_by == caller
                        && op.intent == intent
                        && op.result == Effect::Pending
                    {
                        Error::Pending
                    } else {
                        Error::CommandConflict
                    },
                );
            }
            let (origin, actor) = source(tx, sequence)?;
            check_write(tx, actor)?;
            let current = item(tx, origin.task)?;
            crate::flow::check_effect(tx, origin.task)?;
            if current.task() != origin.task {
                return Err(Error::InvalidData);
            }
            let slot = &current.intake().slot;
            control::check_slot(tx, slot)?;
            if unsettled(tx, slot)? {
                return Err(Error::Pending);
            }
            if current.version() != origin.version {
                return Err(Error::StaleVersion);
            }
            consume(tx, "effects", origin)?;
            let op = Operation {
                origin,
                requested_by: caller,
                intent,
                slot: slot.clone(),
                result: Effect::Pending,
                confirmed_by: None,
            };
            write(tx, "operations", &key(sequence), &op)?;
            write(tx, "pending", slot, &Some(sequence))
        })
    }

    pub fn operation(&self, caller: Caller, sequence: u64) -> Result<Option<Operation>, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_access(tx, caller)?;
            operation(tx, sequence)
        })
    }

    pub fn effect(&self, caller: Caller, sequence: u64) -> Result<Option<Effect>, Error> {
        Ok(self.operation(caller, sequence)?.map(|op| op.result))
    }

    /// 仅供宿主在模拟端查到原号原件后封存。此步骤本身不结清未决。
    pub fn seal_receipt(
        &self,
        sequence: u64,
        intent: Intent,
        applied: bool,
        bytes: &[u8],
    ) -> Result<Effect, Error> {
        let lineage = self.0.transact(|tx| {
            let op = operation(tx, sequence)?.ok_or(Error::CommandConflict)?;
            if op.intent != intent {
                return Err(Error::CommandConflict);
            }
            Ok(tx.lineage())
        })?;
        let original = self.seal(bytes)?;
        let envelope = serde_json::to_vec(&Proof {
            lineage,
            sequence,
            intent,
            applied,
            original,
        })
        .map_err(|_| Error::InvalidData)?;
        let digest = self.seal(&envelope)?;
        Ok(if applied {
            Effect::Applied(digest)
        } else {
            Effect::NotApplied(digest)
        })
    }

    /// 停令期间仍可凭原件对账。原申请主体已撤权时由现任协调岗确认，保留两方身份。
    pub fn reconcile_effect(
        &self,
        caller: Caller,
        sequence: u64,
        intent: Intent,
        result: Effect,
    ) -> Result<bool, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_write(tx, caller)?;
            let mut op = operation(tx, sequence)?.ok_or(Error::CommandConflict)?;
            if op.requested_by != caller {
                match check_write(tx, op.requested_by) {
                    Ok(()) => return Err(Error::NotAuthorized),
                    Err(Error::NotAuthorized) => (),
                    Err(e) => return Err(e),
                }
            }
            if op.intent != intent || result == Effect::Pending {
                return Err(Error::CommandConflict);
            }
            if op.result != Effect::Pending {
                return (op.result == result)
                    .then_some(false)
                    .ok_or(Error::CommandConflict);
            }
            if pending(tx, &op.slot)? != Some(sequence) {
                return Err(Error::InvalidData);
            }
            let digest = match result {
                Effect::Pending => return Err(Error::CommandConflict),
                Effect::Applied(d) | Effect::NotApplied(d) => d,
            };
            let envelope = crate::evidence::check(tx, &digest)?;
            let proof: Proof = serde_json::from_slice(&envelope).map_err(|_| Error::InvalidData)?;
            if (proof.lineage, proof.sequence, proof.intent, proof.applied)
                != (
                    tx.lineage(),
                    sequence,
                    intent,
                    matches!(result, Effect::Applied(_)),
                )
            {
                return Err(Error::CommandConflict);
            }
            crate::evidence::check(tx, &proof.original)?;
            let receipt_key = format!("{:02x?}", proof.original);
            if tx.get("external_receipts", &receipt_key)?.is_some() {
                return Err(Error::CommandConflict);
            }
            write(tx, "external_receipts", &receipt_key, &sequence)?;
            op.result = result;
            op.confirmed_by = Some(caller);
            write(tx, "operations", &key(sequence), &op)?;
            write(tx, "pending", &op.slot, &None::<u64>)?;
            Ok(true)
        })
    }

    /// 仅采集固定水位上的脱敏意图。预演没有写入口、外部端口或真实余额。
    pub fn preview_input(&self, caller: Caller) -> Result<PreviewInput, Error> {
        self.0.transact(|tx| {
            coordinator(caller)?;
            check_access(tx, caller)?;
            let mut intents = Vec::new();
            for (id, op) in rows::<Operation>(tx, "operations")? {
                let seq = op.origin.sequence;
                if id != key(seq) || source(tx, seq)?.0 != op.origin {
                    return Err(Error::InvalidData);
                }
                intents.push((op.origin, op.intent));
            }
            Ok(PreviewInput {
                revision: tx.revision(),
                intents,
            })
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewInput {
    pub revision: u64,
    intents: Vec<(Notice, Intent)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    pub version: u64,
    pub send: bool,
    pub charge_limit: u64,
    pub publish: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub origin: Notice,
    pub intent: Intent,
    pub allowed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub rules: Rules,
    pub remaining: u64,
    pub decisions: Vec<Decision>,
}

fn preview(input: &PreviewInput, rules: Rules, mut remaining: u64) -> Preview {
    let mut decisions = Vec::new();
    for &(origin, intent) in &input.intents {
        let allowed = match intent {
            Intent::Send => rules.send,
            Intent::Charge(amount) if amount <= rules.charge_limit && amount <= remaining => {
                remaining -= amount;
                true
            }
            Intent::Charge(_) => false,
            Intent::Publish => rules.publish,
        };
        decisions.push(Decision {
            origin,
            intent,
            allowed,
        });
    }
    Preview {
        rules,
        remaining,
        decisions,
    }
}

/// 固定同一输入和合成起始余额。逐事件输出两个规则版本的结论，禁止同版异义。
pub fn compare_rules(
    input: &PreviewInput,
    balance: u64,
    old: Rules,
    new: Rules,
) -> Result<(Preview, Preview), Error> {
    if old.version == new.version && old != new {
        return Err(Error::CommandConflict);
    }
    Ok((preview(input, old, balance), preview(input, new, balance)))
}
