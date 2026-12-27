//! 进程内适配器契约。没有连接真实 IDE，也不接受由消息正文传入的角色。
pub mod port;

use workflow_application::domain::review::{BranchId, ContextId, ReviewBinding};
use workflow_application::domain::work::TaskId;
use workflow_application::query::{Cursor, Page};
use workflow_application::{Action, Caller, CommandId, Error, Ledger, Outcome, Receipt, Service};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ide {
    Codex,
    ClaudeCode,
    Antigravity,
}

/// 宿主绑定入口，端侧发送命令时只提交动作和稳定编号。
pub struct Endpoint<'a, L> {
    pub ide: Ide,
    caller: Caller,
    context: Option<ContextId>,
    service: &'a Service<L>,
}

impl<'a, L: Ledger> Endpoint<'a, L> {
    pub fn bind(service: &'a Service<L>, ide: Ide, caller: Caller) -> Self {
        Self {
            ide,
            caller,
            context: None,
            service,
        }
    }

    pub fn bind_checked(
        service: &'a Service<L>,
        ide: Ide,
        caller: Caller,
        context: ContextId,
    ) -> Self {
        Self {
            ide,
            caller,
            context: Some(context),
            service,
        }
    }

    /// 外层错误表示没有确定业务回执，提交未明时须查询原号。
    pub fn issue(&self, id: CommandId, action: Action) -> Result<Outcome, Error> {
        self.service
            .issue_bound(self.caller, self.context, id, action)
    }

    pub fn lookup(&self, id: CommandId) -> Result<Option<Outcome>, Error> {
        self.service.lookup_bound(self.caller, self.context, id)
    }

    pub fn query(&self, cursor: Option<Cursor>, limit: usize) -> Result<Page, Error> {
        self.service
            .query_bound(self.caller, self.context, cursor, limit)
    }

    pub fn packet(&self, task: TaskId, branch: BranchId) -> Result<ReviewBinding, Error> {
        self.service.packet(self.caller, self.context, task, branch)
    }

    pub fn send(&self, id: CommandId, action: Action) -> Result<Receipt, Error> {
        self.issue(id, action)?.result
    }
}
