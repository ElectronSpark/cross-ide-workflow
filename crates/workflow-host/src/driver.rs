//! 单目标事件驱动器。模拟端仅给业务回复，不在测试端生成续领指令。
use workflow_adapters::Ide;
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Outcome, Service,
    domain::{goals::Goal, review::ContextId},
    flow::{Lane, Report, Revision, Run},
};

pub struct Driver<'a, L> {
    pub service: &'a Service<L>,
    pub coordinator: Caller,
    pub roster: &'a [Lane],
}
#[derive(Debug, PartialEq, Eq)]
pub enum Trigger {
    ColdStart,
    /// 逻辑容量、停令、审批、交接或人工接管有变化。
    ConditionsChanged,
    /// 历史回放只投影，不当作新动作。
    HistoryReplay,
}
impl<L: Ledger> Driver<'_, L> {
    pub fn notify(&self, trigger: Trigger, now: u64) -> Result<Run, Error> {
        if trigger == Trigger::HistoryReplay {
            self.status()?;
            return Ok(Run::default());
        }
        self.service.advance(self.coordinator, now, self.roster)
    }
    pub fn start(&self, request: u64, goal: Goal, now: u64) -> Result<Run, Error> {
        match self
            .service
            .start_goal(self.coordinator, request, goal, now)?
        {
            (Revision::Conflict { .. }, _) => Err(Error::StaleVersion),
            (Revision::Committed(_), false) => Ok(Run::default()),
            (Revision::Committed(_), true) => self.notify(Trigger::ConditionsChanged, now),
        }
    }
    /// 提交边界与消费边界有意分开。派生失败时保留原命令终局，可由冷启动继续消费。
    pub fn reply(
        &self,
        origin: (Ide, Caller, ContextId),
        id: CommandId,
        action: Action,
        now: u64,
    ) -> Result<(Outcome, Result<Run, Error>), Error> {
        if matches!(action, Action::ClaimNext | Action::Register(_)) {
            return Err(Error::NotAuthorized);
        }
        let (_ide, caller, ctx) = origin;
        let (reply, fresh) = self.service.reply_at(caller, ctx, id, action, now)?;
        let next = if fresh && reply.result.is_ok() {
            self.notify(Trigger::ConditionsChanged, now)
        } else {
            Ok(Run::default())
        };
        Ok((reply, next))
    }
    pub fn status(&self) -> Result<Report, Error> {
        self.service.progress(self.coordinator)
    }
}
