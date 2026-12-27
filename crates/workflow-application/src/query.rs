//! 直接从同一事务内的工单读取摘要。只读游标不能代替宿主绑定或办理凭证。
use crate::domain::{
    review::ContextId,
    work::{Item, Stage, TaskId},
};
use crate::{Caller, Error, Ledger, Principal, Role, Service, Tx, check_access, counter, read};

pub const MAX_PAGE_SIZE: usize = 100;

/// 只在进程内传递，调试输出也不披露主体、上下文或工程标识。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    lineage: [u8; 16],
    watermark: u64,
    caller: Caller,
    context: Option<ContextId>,
    after: TaskId,
}

impl std::fmt::Debug for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cursor(..)")
    }
}

/// 与领域状态分离，避免把 Active 中的持票人带出查询边界。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStage {
    Ready,
    Active,
    Reviewing,
    Returned,
    AwaitingAcceptance,
    Delivered,
    Cancelled,
}

impl From<Stage> for QueueStage {
    fn from(stage: Stage) -> Self {
        match stage {
            Stage::Ready => Self::Ready,
            Stage::Active(_) => Self::Active,
            Stage::Reviewing => Self::Reviewing,
            Stage::Returned => Self::Returned,
            Stage::AwaitingAcceptance => Self::AwaitingAcceptance,
            Stage::Delivered => Self::Delivered,
            Stage::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub task: TaskId,
    pub stage: QueueStage,
    pub revision: u64,
    /// 复核按分支回件，隐藏其他席位引起的行版本变化。
    pub version: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<Summary>,
    pub next: Option<Cursor>,
    /// 包括撤权等不产生业务事件的提交。
    pub watermark: u64,
    pub event_watermark: u64,
    /// 当前直接读权威工单，未使用异步投影。
    pub lag: u64,
}

fn visible(tx: &dyn Tx, principal: Principal, item: &Item, key: &str) -> Result<bool, Error> {
    Ok(match principal.caller.role {
        Role::Coordinator => true,
        Role::Acceptor => item.stage() == Stage::AwaitingAcceptance,
        Role::Worker => {
            item.stage() == Stage::Active(principal.caller.actor)
                && item.ticket().is_some_and(|ticket| {
                    ticket.owner == principal.caller.actor && ticket.task == item.task()
                })
                && read::<Option<ContextId>>(tx, "holders", key)? == Some(principal.context)
        }
        Role::Reviewer(_) => {
            item.stage() == Stage::Reviewing
                && item.history().last().is_some_and(|candidate| {
                    candidate
                        .reviews
                        .iter()
                        .any(|r| r.open() && principal.owns(r.binding))
                })
        }
    })
}

impl<L: Ledger> Service<L> {
    /// 调用身份和预检上下文由宿主注入。水位改变后客户端须从第一页重读。
    pub fn query_bound(
        &self,
        caller: Caller,
        context: Option<ContextId>,
        cursor: Option<Cursor>,
        limit: usize,
    ) -> Result<Page, Error> {
        self.0.transact(|tx| {
            check_access(tx, caller)?;
            let principal = Principal { caller, context };
            let reviewer = matches!(caller.role, Role::Reviewer(_));
            if reviewer {
                principal.review_identity()?;
            }
            let lineage = tx.lineage();
            let watermark = tx.revision();
            if let Some(c) = cursor {
                if (c.lineage, c.caller, c.context) != (lineage, caller, context) {
                    return Err(Error::NotAuthorized);
                }
                if c.watermark != watermark {
                    return Err(Error::StaleVersion);
                }
            }
            if !(1..=MAX_PAGE_SIZE).contains(&limit) {
                return Err(Error::InvalidData);
            }
            let mut page = Page {
                items: Vec::with_capacity(limit),
                next: None,
                watermark,
                event_watermark: counter(tx, "events")?,
                lag: 0,
            };
            // 先裁剪再分页。多找到一条可见记录才发游标，不暴露尾部隐藏工单。
            let mut after = cursor.map(|c| crate::key(c.after.0));
            loop {
                let batch = tx.scan("items", after.as_deref(), MAX_PAGE_SIZE)?;
                if batch.is_empty() {
                    return Ok(page);
                }
                for (key, raw) in batch {
                    let item: Item =
                        serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
                    if key != crate::key(item.task().0)
                        || after.as_ref().is_some_and(|prev| prev >= &key)
                    {
                        return Err(Error::InvalidData);
                    }
                    let show = visible(tx, principal, &item, &key)?;
                    after = Some(key);
                    if !show {
                        continue;
                    }
                    if page.items.len() == limit {
                        page.next = Some(Cursor {
                            lineage,
                            watermark,
                            caller,
                            context,
                            after: page.items[limit - 1].task,
                        });
                        return Ok(page);
                    }
                    page.items.push(Summary {
                        task: item.task(),
                        stage: item.stage().into(),
                        revision: item.revision(),
                        version: (!reviewer).then_some(item.version()),
                    });
                }
            }
        })
    }
}
