//! 隔离仲裁。宿主提供已核验的原件和实测结果，本模块不调用设备或重放业务。
use super::*;
use sha2::{Digest, Sha256};

// 工作台 #43。已完成步骤按依赖顺序排列，失效只传给实际后继。
fn invalidated_steps(parents: &[Vec<usize>], invalid: &[usize]) -> Option<Vec<usize>> {
    let mut affected = vec![false; parents.len()];
    for &step in invalid {
        *affected.get_mut(step)? = true;
    }

    let mut result = Vec::new();
    for (step, prerequisites) in parents.iter().enumerate() {
        let mut marked = *affected.get(step)?;
        for &parent in prerequisites {
            if parent >= step {
                return None;
            }
            marked |= *affected.get(parent)?;
        }
        if marked {
            *affected.get_mut(step)? = true;
            result.push(step);
        }
    }
    Some(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEvidence {
    pub input: [u8; 32],
    pub version: u64,
    pub output: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryMode {
    Reuse,
    Reconfigure {
        parameters: [u8; 32],
    },
    /// 只允许重建已批准的本地结果，不授予外部调用或重放权限。
    Rebuild,
    NonPreemptible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryStep {
    pub name: String,
    /// 已完成步骤按完成顺序排列，只引用更早的下标。
    pub parents: Vec<usize>,
    pub evidence: StepEvidence,
    pub mode: RecoveryMode,
}

/// 未取得实测时不得填 Lost。它只表示宿主已核实本地结果丢失。
#[derive(Debug, Clone, Copy)]
pub enum StepReading {
    Present(StepEvidence),
    Reconfigured {
        parameters: [u8; 32],
        measured: StepEvidence,
    },
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPlan {
    pub reuse: Vec<String>,
    pub reconfigured: Vec<String>,
    /// 按依赖顺序重建这些本地步骤，随后继续 next。
    pub redo: Vec<String>,
    pub next: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Recovery {
    origin: Ticket,
    steps: Vec<RecoveryStep>,
    next: String,
    verified: Option<(Ticket, RecoveryPlan)>,
}

impl Recovery {
    fn proof(&self, req: &Request) -> Result<Checkpoint> {
        let original = ("recovery-v1", req, self.origin, &self.steps, &self.next);
        let bytes = serde_json::to_vec(&original).map_err(|_| "检查点序列化失败")?;
        Ok(Checkpoint {
            ticket: self.origin,
            digest: Sha256::digest(bytes).into(),
            next: self.next.clone(),
        })
    }

    fn parents(&self) -> Vec<Vec<usize>> {
        self.steps.iter().map(|s| s.parents.clone()).collect()
    }

    fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        if self.next.trim().is_empty() || self.steps.is_empty() {
            return Err("缺少已完成步骤或下一步".into());
        }
        invalidated_steps(&self.parents(), &[]).ok_or("步骤依赖有误")?;
        for s in &self.steps {
            if s.name.trim().is_empty()
                || s.name.trim() != s.name
                || !names.insert(&s.name)
                || s.evidence.input == [0; 32]
                || s.evidence.version == 0
                || s.evidence.output == [0; 32]
                || matches!(s.mode, RecoveryMode::Reconfigure { parameters } if parameters == [0; 32])
            {
                return Err("步骤名称、依赖或核验依据无效".into());
            }
        }
        Ok(())
    }

    fn plan(&self, readings: &BTreeMap<String, StepReading>) -> Result<RecoveryPlan> {
        if readings.len() != self.steps.len() {
            return Err("实测项与原检查点不符".into());
        }
        let mut invalid = Vec::new();
        let mut plan = RecoveryPlan {
            reuse: Vec::new(),
            reconfigured: Vec::new(),
            redo: Vec::new(),
            next: self.next.clone(),
        };
        for (index, step) in self.steps.iter().enumerate() {
            let expected = step.evidence;
            match (step.mode, *readings.get(&step.name).ok_or("缺少步骤实测")?) {
                (RecoveryMode::NonPreemptible, _) => return Err("不可抢占步骤".into()),
                (_, StepReading::Present(found)) if found == expected => {}
                (
                    RecoveryMode::Reconfigure { parameters },
                    StepReading::Reconfigured {
                        parameters: applied,
                        measured,
                    },
                ) if applied == parameters && measured == expected => {
                    plan.reconfigured.push(step.name.clone());
                }
                (RecoveryMode::Rebuild, StepReading::Lost) => invalid.push(index),
                (RecoveryMode::Rebuild, StepReading::Present(found))
                    if found.input == expected.input
                        && found.version == expected.version
                        && found.output != [0; 32] =>
                {
                    invalid.push(index)
                }
                _ => return Err(format!("{} 的输入、版本或实测结果待核", step.name)),
            }
        }
        let redo = invalidated_steps(&self.parents(), &invalid).ok_or("步骤依赖不明")?;
        for (index, step) in self.steps.iter().enumerate() {
            if redo.binary_search(&index).is_ok() {
                if step.mode != RecoveryMode::Rebuild {
                    return Err(format!("{} 依赖失效，未批准重建", step.name));
                }
                plan.redo.push(step.name.clone());
            } else if matches!(readings[&step.name], StepReading::Present(_)) {
                plan.reuse.push(step.name.clone());
            }
        }
        Ok(plan)
    }
}

impl Job {
    pub(super) fn awaiting_restore(&self) -> bool {
        self.recovery.as_ref().is_some_and(|r| {
            self.ticket != Some(r.origin)
                && r.verified
                    .as_ref()
                    .is_none_or(|(t, _)| Some(*t) != self.ticket)
        })
    }

    pub(super) fn can_checkpoint(&self) -> bool {
        self.recovery.as_ref().is_none_or(|r| {
            self.ticket == Some(r.origin)
                && r.steps
                    .iter()
                    .all(|s| s.mode != RecoveryMode::NonPreemptible)
        })
    }

    pub(super) fn matches_recovery(&self, proof: &Checkpoint) -> Result<bool> {
        let Some(r) = &self.recovery else {
            return Ok(true);
        };
        Ok(r.proof(&self.req)? == *proof)
    }
}

impl Arbiter {
    /// 在安全点显式启用详细检查点。答复时必须提供宿主另行回读的原件。
    pub fn prepare_recovery(
        &mut self,
        t: Ticket,
        steps: Vec<RecoveryStep>,
        next: &str,
    ) -> Result<Checkpoint> {
        let j = self.holder(t)?;
        if !self.writable(t)
            || j.gate != Gate::Safe
            || j.requested_by.is_some()
            || self.budget.pending(t)
        {
            return Err("非当前安全点或已有让出请求".into());
        }
        let recovery = Recovery {
            origin: t,
            steps,
            next: next.into(),
            verified: None,
        };
        recovery.validate()?;
        let proof = recovery.proof(&j.req)?;
        self.jobs.get_mut(&t.job).unwrap().recovery = Some(recovery);
        Ok(proof)
    }

    /// 整组重新实领后按新票核验。未通过时保留占用，禁止继续写入或结案。
    pub fn restore(
        &mut self,
        t: Ticket,
        proof: &Checkpoint,
        readings: &BTreeMap<String, StepReading>,
    ) -> Result<RecoveryPlan> {
        let j = self.holder(t)?;
        if j.phase != Phase::Running
            || j.gate != Gate::Safe
            || j.uncertain
            || !self.admissible(j)
            || !j.awaiting_restore()
            || j.checkpoint.as_ref() != Some(proof)
            || !j.matches_recovery(proof)?
            || proof.ticket.issuer != t.issuer
            || proof.ticket.attempt.checked_add(1) != Some(t.attempt)
            || proof.ticket.fence >= t.fence
            || self.budget.pending(proof.ticket)
            || self.budget.pending(t)
        {
            return Err("恢复票据、原件、效果或整组资源未核清".into());
        }
        let recovery = self
            .jobs
            .get_mut(&t.job)
            .unwrap()
            .recovery
            .as_mut()
            .unwrap();
        let plan = recovery.plan(readings)?;
        recovery.verified = Some((t, plan.clone()));
        Ok(plan)
    }

    /// 冷开或回执丢失时查原票，不重新办理恢复。
    pub fn recovery_plan(&self, t: Ticket) -> Option<&RecoveryPlan> {
        let (ticket, plan) = self
            .jobs
            .get(&t.job)?
            .recovery
            .as_ref()?
            .verified
            .as_ref()?;
        (*ticket == t).then_some(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::invalidated_steps;

    #[test]
    fn s78b_invalidation_deduplicates_and_rejects_even_unaffected_bad_edges() {
        let parents = [vec![], vec![], vec![0], vec![1, 2], vec![1]];
        assert_eq!(invalidated_steps(&parents, &[2, 0, 2]), Some(vec![0, 2, 3]));
        assert_eq!(invalidated_steps(&parents, &[parents.len()]), None);
        assert_eq!(invalidated_steps(&[vec![], vec![1]], &[0]), None);
        assert_eq!(invalidated_steps(&[vec![1], vec![]], &[]), None);
        assert_eq!(invalidated_steps(&[], &[]), Some(Vec::new()));
    }
}
