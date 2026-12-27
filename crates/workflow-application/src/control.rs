//! 仅供可信离线宿主登记停写、核对原票和交还控制。没有对应的客户端 Action。
use crate::domain::review::ContextId;
use crate::domain::work::{RuleError, Ticket};
use crate::operations::{any_unsettled, unsettled};
use crate::{Caller, Error, Ledger, Role, Service, Tx, check_write, item, key, read, rows, write};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopScope {
    Global,
    Slot(String),
}

impl StopScope {
    fn key(&self) -> Result<String, Error> {
        match self {
            Self::Global => Ok("global".into()),
            Self::Slot(slot) if slot.is_empty() || slot.trim() != slot => {
                Err(RuleError::InvalidInput.into())
            }
            Self::Slot(slot) => Ok(format!("slot:{slot}")),
        }
    }
}

/// 原令标识只在同一账本、同一范围的一次解停中有效。持有标识不授予宿主权限。
#[derive(Clone, PartialEq, Eq)]
pub struct StopToken {
    lineage: [u8; 16],
    scope: StopScope,
    order: u64,
}

impl std::fmt::Debug for StopToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StopToken")
            .field("order", &self.order)
            .finish_non_exhaustive()
    }
}

impl StopToken {
    pub fn scope(&self) -> &StopScope {
        &self.scope
    }

    pub fn order(&self) -> u64 {
        self.order
    }
}

/// 同一范围的多道停令独立生效。全部解除后也保留已分配序号。
#[derive(Serialize, Deserialize)]
struct Stops {
    scope: StopScope,
    last: u64,
    active: BTreeSet<u64>,
}

impl Stops {
    fn validate(&self, key: &str) -> Result<(), Error> {
        if self.scope.key().as_deref() != Ok(key)
            || self.last == 0
            || self.active.contains(&0)
            || self.active.last().is_some_and(|&n| n > self.last)
        {
            return Err(Error::InvalidData);
        }
        Ok(())
    }

    fn load(tx: &dyn Tx, scope: &StopScope) -> Result<Self, Error> {
        let key = scope.key()?;
        match read::<Self>(tx, "stops", &key)? {
            Some(stops) => {
                stops.validate(&key)?;
                Ok(stops)
            }
            None => Ok(Self {
                scope: scope.clone(),
                last: 0,
                active: BTreeSet::new(),
            }),
        }
    }

    fn verify(tx: &dyn Tx, token: &StopToken) -> Result<Self, Error> {
        let stops = Self::load(tx, &token.scope)?;
        if token.lineage != tx.lineage() || !stops.active.contains(&token.order) {
            return Err(Error::NotAuthorized);
        }
        Ok(stops)
    }

    fn check(&self) -> Result<(), Error> {
        if self.active.is_empty() {
            Ok(())
        } else {
            Err(Error::Stopped)
        }
    }
}

/// Shared stop and in-flight checks for the trusted handover transaction.
pub fn check_handover(tx: &dyn Tx) -> Result<(), Error> {
    check_global(tx)?;
    if any_unsettled(tx)? {
        return Err(Error::InvalidData);
    }
    Ok(())
}

pub fn check_global(tx: &dyn Tx) -> Result<(), Error> {
    Stops::load(tx, &StopScope::Global)?.check()
}

pub(crate) fn check_slot(tx: &dyn Tx, slot: &str) -> Result<(), Error> {
    check_global(tx)?;
    Stops::load(tx, &StopScope::Slot(slot.into()))?.check()
}

#[derive(Serialize)]
struct Handoff<'a> {
    scope: &'a StopScope,
    order: u64,
    previous: Ticket,
    successor: Ticket,
    context: Option<ContextId>,
    version: u64,
}

impl<L: Ledger> Service<L> {
    /// 先停写，再核对在途。已有未决或其他停令均不能阻止加停。
    pub fn stop(&self, scope: StopScope) -> Result<StopToken, Error> {
        self.0.transact(|tx| {
            let mut stops = Stops::load(tx, &scope)?;
            let order = stops.last.checked_add(1).ok_or(Error::SequenceExhausted)?;
            stops.last = order;
            stops.active.insert(order);
            write(tx, "stops", &scope.key()?, &stops)?;
            crate::flow::refresh_wait(tx)?;
            Ok(StopToken {
                lineage: tx.lineage(),
                scope,
                order,
            })
        })
    }

    /// 冷启动时供宿主逐令查对。查询本身不改变停写状态。
    pub fn active_stops(&self) -> Result<Vec<StopToken>, Error> {
        self.0.transact(|tx| {
            let mut tokens = Vec::new();
            for (key, stops) in rows::<Stops>(tx, "stops")? {
                stops.validate(&key)?;
                for order in stops.active {
                    tokens.push(StopToken {
                        lineage: tx.lineage(),
                        scope: stops.scope.clone(),
                        order,
                    });
                }
            }
            Ok(tokens)
        })
    }

    /// 单写者事务内重查命中的停令、当前票和原槽全部外部效果。交权后仍停写。
    pub fn takeover(
        &self,
        token: &StopToken,
        expected: Ticket,
        successor: Caller,
        context: Option<ContextId>,
    ) -> Result<Ticket, Error> {
        self.takeover_checked(token, expected, successor, context, None)
    }

    pub fn takeover_checked(
        &self,
        token: &StopToken,
        expected: Ticket,
        successor: Caller,
        context: Option<ContextId>,
        checkpoint: Option<&crate::domain::supervision::Checkpoint>,
    ) -> Result<Ticket, Error> {
        self.0.transact(|tx| {
            if successor.role != Role::Worker {
                return Err(Error::NotAuthorized);
            }
            check_write(tx, successor)?;
            Stops::verify(tx, token)?;
            let mut current = item(tx, expected.task)?;
            let slot = &current.intake().slot;
            if matches!(&token.scope, StopScope::Slot(target) if target != slot) {
                return Err(Error::NotAuthorized);
            }
            if unsettled(tx, slot)? {
                return Err(Error::Pending);
            }
            crate::flow::transfer(tx, expected, context, checkpoint)?;
            let ticket = current.takeover(expected, successor.actor, context)?;
            let key = key(expected.task.0);
            write(tx, "items", &key, &current)?;
            write(tx, "holders", &key, &context)?;
            write(
                tx,
                "handoffs",
                &format!("{key}:{:020}", ticket.owner_epoch.0),
                &Handoff {
                    scope: &token.scope,
                    order: token.order,
                    previous: expected,
                    successor: ticket,
                    context,
                    version: current.version(),
                },
            )?;
            Ok(ticket)
        })
    }

    /// 只解除指明的一道停令，不补发、续领或恢复已撤权限。
    pub fn release_stop(&self, token: &StopToken) -> Result<(), Error> {
        self.0.transact(|tx| {
            let mut stops = Stops::verify(tx, token)?;
            let pending = match &token.scope {
                StopScope::Global => any_unsettled(tx)?,
                StopScope::Slot(slot) => unsettled(tx, slot)?,
            };
            if pending {
                return Err(Error::Pending);
            }
            stops.active.remove(&token.order);
            write(tx, "stops", &token.scope.key()?, &stops)?;
            crate::flow::refresh_wait(tx)
        })
    }
}
