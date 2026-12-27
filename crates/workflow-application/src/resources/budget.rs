//! 每个仲裁账本一个合成账户窗口。各层余额由同一份调用记录派生，避免父子重复计费。
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Budget {
    Account,
    Project(u64),
    Line(u64, u64),
    Job(u64),
}

impl Budget {
    fn key(self) -> String {
        match self {
            Self::Account => "account".into(),
            Self::Project(p) => format!("project/{p}"),
            Self::Line(p, l) => format!("line/{p}/{l}"),
            Self::Job(j) => format!("job/{j}"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cost {
    pub calls: u64,
    pub tokens: u64,
    pub fee: u64,
}

impl Cost {
    fn subtract(self, c: Self) -> Option<Self> {
        Some(Self {
            calls: self.calls.checked_sub(c.calls)?,
            tokens: self.tokens.checked_sub(c.tokens)?,
            fee: self.fee.checked_sub(c.fee)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub concurrent: u64,
    pub total: Cost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub active: u64,
    pub held: Cost,
    pub spent: Cost,
    pub remaining: Cost,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Call {
    ticket: Ticket,
    line: u64,
    ceiling: Cost,
    actual: Option<Cost>,
}

impl Call {
    fn chain(&self) -> [Budget; 4] {
        let p = self.ticket.project;
        [
            Budget::Account,
            Budget::Project(p),
            Budget::Line(p, self.line),
            Budget::Job(self.ticket.job),
        ]
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub(super) struct Book {
    limits: BTreeMap<String, Limit>,
    calls: BTreeMap<u64, Call>,
}

impl Book {
    pub(super) fn unresolved(&self) -> bool {
        self.calls.values().any(|call| call.actual.is_none())
    }

    pub(super) fn pending(&self, t: Ticket) -> bool {
        self.calls
            .values()
            .any(|c| c.ticket == t && c.actual.is_none())
    }
}

impl Arbiter {
    pub fn limit(&mut self, scope: Budget, limit: Limit) -> Result<()> {
        if limit.concurrent == 0
            || limit.total.calls == 0
            || self.budget.limits.contains_key(&scope.key())
        {
            return Err("不可重复划拨或登记零调用预算".into());
        }
        self.budget.limits.insert(scope.key(), limit);
        Ok(())
    }

    pub fn balance(&self, scope: Budget) -> Result<Balance> {
        let limit = self
            .budget
            .limits
            .get(&scope.key())
            .ok_or("缺少上级或本级预算")?;
        let mut held = limit.total;
        let mut spent = limit.total;
        let mut active = 0;
        for call in self
            .budget
            .calls
            .values()
            .filter(|c| c.chain().contains(&scope))
        {
            if let Some(actual) = call.actual {
                spent = spent.subtract(actual).ok_or("实耗超过上限")?;
            } else {
                held = held.subtract(call.ceiling).ok_or("预留超过上限")?;
                active += 1;
            }
        }
        let held = limit.total.subtract(held).ok_or("预留不符")?;
        let remaining = spent.subtract(held).ok_or("余额不符")?;
        let spent = limit.total.subtract(spent).ok_or("实耗不符")?;
        Ok(Balance {
            active,
            held,
            spent,
            remaining,
        })
    }

    /// 仅首次预留返回 true。调用者必须在提交后才执行。响应不明时查原调用。
    pub fn reserve_call(&mut self, t: Ticket, id: u64, ceiling: Cost) -> Result<bool> {
        if let Some(call) = self.budget.calls.get(&id) {
            return if call.ticket == t && call.ceiling == ceiling {
                Ok(false)
            } else {
                Err("调用号与原申请不符".into())
            };
        }
        if id == 0 || ceiling.calls != 1 || !self.writable(t) {
            return Err("调用未获授权或调用数不符".into());
        }
        let call = Call {
            ticket: t,
            line: self.jobs[&t.job].req.line,
            ceiling,
            actual: None,
        };
        for scope in call.chain() {
            let balance = self.balance(scope)?;
            if balance.active >= self.budget.limits[&scope.key()].concurrent
                || balance.remaining.subtract(ceiling).is_none()
            {
                return Err(format!("预算不足 {}", scope.key()));
            }
        }
        self.budget.calls.insert(id, call);
        Ok(true)
    }

    /// 原号收件独立于当前执行权，撤权及停令后仍可对账。重复回件不重扣。
    pub fn settle(&mut self, t: Ticket, id: u64, actual: Cost) -> Result<bool> {
        let call = self.budget.calls.get_mut(&id).ok_or("未知调用")?;
        if call.ticket != t
            || call.ceiling.subtract(actual).is_none()
            || call.actual.is_some_and(|old| old != actual)
        {
            return Err("调用身份、上限或已核回执不符".into());
        }
        Ok(call.actual.replace(actual).is_none())
    }
}
