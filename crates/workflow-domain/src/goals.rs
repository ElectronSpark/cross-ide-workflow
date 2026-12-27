//! S3 的输入是带验收条件的结构化目标。范围编号稳定，不依赖派单顺序。
use crate::{scheduling::Priority, work::RuleError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub id: u64,
    pub clause: u64,
    pub criterion: String,
    pub slot: String,
    pub priority: Priority,
    pub operation_required: bool,
    pub needs: BTreeSet<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub id: u64,
    pub scopes: Vec<Scope>,
}

impl Goal {
    /// 先验证整份输入，再按依赖顺序派生。相同层内保留用户的顺序。
    pub fn plan(&self) -> Result<Vec<&Scope>, RuleError> {
        let mut seen = BTreeSet::new();
        let valid = |s: &str| !s.is_empty() && s.trim() == s && !s.contains('\0');
        if self.id == 0
            || self.scopes.is_empty()
            || self.scopes.iter().any(|s| {
                s.id == 0
                    || s.clause == 0
                    || !valid(&s.criterion)
                    || !valid(&s.slot)
                    || !seen.insert(s.id)
                    || s.priority == Priority::P0
            })
        {
            return Err(RuleError::InvalidInput);
        }
        let mut done = BTreeSet::new();
        let mut plan = Vec::new();
        while plan.len() < self.scopes.len() {
            let before = plan.len();
            for scope in &self.scopes {
                if !done.contains(&scope.id) && scope.needs.is_subset(&done) {
                    plan.push(scope);
                    done.insert(scope.id);
                }
            }
            if plan.len() == before {
                return Err(RuleError::InvalidInput);
            }
        }
        Ok(plan)
    }

    pub fn differences(&self, other: &Self) -> BTreeSet<u64> {
        let a: BTreeMap<_, _> = self.scopes.iter().map(|s| (s.id, s)).collect();
        let b: BTreeMap<_, _> = other.scopes.iter().map(|s| (s.id, s)).collect();
        a.keys()
            .chain(b.keys())
            .filter(|id| a.get(id) != b.get(id))
            .copied()
            .collect()
    }
}
