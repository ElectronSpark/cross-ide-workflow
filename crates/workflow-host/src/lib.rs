//! 离线装配点。冷启动与业务事件可触发接续，没有常驻服务、真实身份或定时器。
pub mod batch;
pub mod bootstrap;
pub mod driver;
pub mod integration;
pub mod remediation;
use workflow_adapters::{Endpoint, Ide};
use workflow_application::domain::{review::ContextId, work::ActorId};
use workflow_application::{Caller, Error, Project, Service};
use workflow_store::MemoryLedger;

pub struct OfflineHost {
    service: Service<MemoryLedger>,
}

impl Default for OfflineHost {
    fn default() -> Self {
        Self {
            service: Service::new(MemoryLedger::synthetic()),
        }
    }
}

impl OfflineHost {
    /// 只用于合成场景，调用方在测试中指定身份。不可直接暴露给外部输入。
    pub fn simulate(&self, ide: Ide, caller: Caller) -> Endpoint<'_, MemoryLedger> {
        Endpoint::bind(&self.service, ide, caller)
    }

    /// 合成已通过预检的上下文。普通 simulate 不能取件或提交独验结论。
    pub fn simulate_checked(
        &self,
        ide: Ide,
        caller: Caller,
        context: ContextId,
    ) -> Endpoint<'_, MemoryLedger> {
        Endpoint::bind_checked(&self.service, ide, caller, context)
    }

    pub fn revoke(&self, actor: ActorId) -> Result<(), Error> {
        self.service.revoke(actor)
    }

    pub fn inspect(&self) -> Result<Project, Error> {
        self.service.inspect()
    }
}
