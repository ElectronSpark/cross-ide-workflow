//! 可选维护。宿主提供授权、归一范围、资源和核验结果。本模块不启动任务、访问桌面或发布。
use crate::resources::{
    Arbiter, Budget, Checkpoint, Cost, Demand, Gate, Limit, Mode as PoolMode, Phase, Priority,
    Request, Ticket,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod admission;
mod control;
mod scheduling;
pub use admission::{
    Action, Approval, Authority, Change, Eligibility, Grant, Mode, Notice, Origin, Queue, Scope,
};
pub use control::{Control, Failure, Outcome, Recovery};
pub use scheduling::{Desktop, Observation};

type Result<T> = std::result::Result<T, String>;

fn require(ok: bool, message: &str) -> Result<()> {
    ok.then_some(()).ok_or_else(|| message.to_owned())
}

fn digest(value: &impl Serialize) -> Result<[u8; 32]> {
    let raw = serde_json::to_vec(value).map_err(|_| "维护快照不可编码")?;
    Ok(Sha256::digest(raw).into())
}

/// 只使用内存中的合成凭据、受控资源证明和检查时点。返回值不代表权限。
pub fn exercise() -> Result<Vec<String>> {
    let mut log = Vec::new();
    admission::exercise(&mut log)?;
    scheduling::exercise(&mut log)?;
    control::exercise(&mut log)?;
    Ok(log)
}

#[cfg(test)]
mod tests {
    #[test]
    fn six_governance_checks() {
        let report = super::exercise().unwrap();
        assert_eq!(report.len(), 6);
        for (i, row) in report.iter().enumerate() {
            assert!(row.starts_with(&format!("J{}", i + 1)));
        }
    }
}
