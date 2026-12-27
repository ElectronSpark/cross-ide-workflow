//! 预留 queue.summary 的 request / framework / read 契约。
//! 仅有进程内类型，未加载插件、解释 Skill、协商能力或注册真实端。
use workflow_application::domain::review::ContextId;
use workflow_application::query::{Cursor, Page};
use workflow_application::{Caller, Error, Ledger, Service};

/// 开放的端标识。与三端模拟枚举、主体、岗位和上下文均独立。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdapterId<'a>(&'a str);

impl<'a> AdapterId<'a> {
    pub fn new(id: &'a str) -> Result<Self, Error> {
        if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(Error::InvalidData);
        }
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &'a str {
        self.0
    }
}

/// 仅作来源标记，不传入路径、脚本、身份或预检结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Artifact<'a> {
    pub source: &'a str,
    pub id: &'a str,
    pub version: &'a str,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin<'a> {
    Ide,
    Plugin(Artifact<'a>),
    Skill(Artifact<'a>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Description<'a> {
    pub adapter: AdapterId<'a>,
    pub origin: Origin<'a>,
    pub protocol: (u16, u16),
    pub contract: u16,
}

/// 宿主只将此接口交给只读调用方。没有写入、取件或重新绑定身份的入口。
///
/// ```compile_fail
/// use workflow_adapters::port::QueueSummary;
/// use workflow_application::{Action, CommandId};
/// fn claim(port: &dyn QueueSummary) {
///     port.issue(CommandId(1), Action::ClaimNext);
/// }
/// ```
///
/// 历史档案仅供获准的宿主岗位查阅，扩展接口也不能列出关联边。
/// ```compile_fail
/// use workflow_adapters::port::QueueSummary;
/// use workflow_application::Caller;
/// fn history(port: &dyn QueueSummary, caller: Caller) {
///     port.history_links(caller);
/// }
/// ```
pub trait QueueSummary {
    fn describe(&self) -> Description<'_>;
    fn query(&self, cursor: Option<Cursor>, limit: usize) -> Result<Page, Error>;
}

struct BoundSummary<'a, L> {
    description: Description<'a>,
    service: &'a Service<L>,
    caller: Caller,
    context: Option<ContextId>,
}

/// 只接受宿主已经选定的协议 1.0、摘要契约 1。静态来源说明不授予读取权限。
pub fn bind_summary<'a, L: Ledger>(
    service: &'a Service<L>,
    caller: Caller,
    context: Option<ContextId>,
    description: Description<'a>,
) -> Result<impl QueueSummary + 'a, Error> {
    if description.protocol != (1, 0) || description.contract != 1 {
        return Err(Error::InvalidData);
    }
    if let Origin::Plugin(a) | Origin::Skill(a) = description.origin
        && [a.source, a.id, a.version]
            .iter()
            .any(|s| s.is_empty() || s.trim() != *s || s.chars().any(char::is_control))
    {
        return Err(Error::InvalidData);
    }
    Ok(BoundSummary {
        description,
        service,
        caller,
        context,
    })
}

impl<L: Ledger> QueueSummary for BoundSummary<'_, L> {
    fn describe(&self) -> Description<'_> {
        self.description
    }

    fn query(&self, cursor: Option<Cursor>, limit: usize) -> Result<Page, Error> {
        self.service
            .query_bound(self.caller, self.context, cursor, limit)
    }
}
