//! 单对象策略按已解析的逻辑范围交集生效。调用方完成身份、真实路径与证据核验。
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Off,
    Observe,
    Diagnose,
    Repair,
    Manage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub project: u64,
    pub object: u64,
    pub baseline: u64,
    pub environment: [u8; 32],
    pub plan: [u8; 32],
}
impl Scope {
    fn valid(self) -> bool {
        ![self.project, self.object, self.baseline].contains(&0)
            && self.environment != [0; 32]
            && self.plan != [0; 32]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub target: u64,
    pub file: u64,
    pub max_bytes: u64,
    pub rollback: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub target: u64,
    pub file: u64,
    pub bytes: u64,
    pub rollback: [u8; 32],
    pub candidate: [u8; 32],
    pub matrix: [u8; 32],
    pub wrapping_only: bool,
    pub independently_verified: bool,
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Read,
    Reproduce,
    Patch,
    Merge(Change),
    Publish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub scope: Scope,
    pub rule: u64,
    pub requested: Mode,
    pub expires: u64,
    pub read: bool,
    pub isolated: bool,
    pub patch: bool,
    pub merge: Option<Approval>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Eligibility {
    pub requested: Mode,
    pub effective: Mode,
    pub reason: Option<&'static str>,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Authority {
    grants: Vec<Grant>,
}
impl Authority {
    /// 同一对象各约束取交集。不同策略版本或能力过期一律禁止沿用旧权限。
    pub fn new(grants: Vec<Grant>) -> Self {
        Self { grants }
    }
    pub fn evaluate(&self, scope: Scope, rule: u64, now: u64) -> Eligibility {
        use Mode::*;
        let matching = self
            .grants
            .iter()
            .filter(|g| g.scope.project == scope.project && g.scope.object == scope.object);
        let Some(requested) = matching.clone().map(|g| g.requested).min() else {
            return Eligibility {
                requested: Off,
                effective: Off,
                reason: Some("未配置"),
            };
        };
        let mut status = Eligibility {
            requested,
            effective: requested,
            reason: None,
        };
        let mut target = None;
        for g in matching {
            let (cap, reason) = if scope != g.scope
                || !scope.valid()
                || rule == 0
                || g.rule != rule
                || now >= g.expires
                || !g.read
            {
                (Off, "策略、范围或读取权不可用")
            } else if !g.isolated {
                (Observe, "隔离不可用")
            } else if !g.patch {
                (Diagnose, "缺少候选写权")
            } else if let Some(a) = g.merge.filter(|a| {
                a.target != 0 && a.file != 0 && a.max_bytes != 0 && a.rollback != [0; 32]
            }) {
                let key = (a.target, a.file, a.rollback);
                if target.replace(key).is_some_and(|old| old != key) {
                    (Repair, "预授权的目标、文件或回退方案不一致")
                } else {
                    (Manage, "")
                }
            } else {
                (Repair, "缺少受限合入预授权")
            };
            if cap < status.effective {
                status.effective = cap;
                status.reason = Some(reason);
            }
        }
        status
    }

    pub fn allows(&self, scope: Scope, rule: u64, now: u64, action: Action) -> bool {
        let actual = self.evaluate(scope, rule, now).effective;
        match action {
            Action::Read => actual >= Mode::Observe,
            Action::Reproduce => actual >= Mode::Diagnose,
            Action::Patch => actual >= Mode::Repair,
            Action::Publish => false,
            Action::Merge(change) => {
                actual == Mode::Manage
                    && change.wrapping_only
                    && change.accepted
                    && change.independently_verified
                    && change.candidate != [0; 32]
                    && change.matrix == scope.plan
                    && change.bytes > 0
                    && self.grants.iter().filter(|g| g.scope == scope).all(|g| {
                        g.merge.is_some_and(|a| {
                            change.target == a.target
                                && change.file == a.file
                                && change.bytes <= a.max_bytes
                                && change.rollback == a.rollback
                        })
                    })
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Origin {
    Save,
    Report,
    Screenshot,
    Fix,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Notice {
    pub sequence: u64,
    pub rule: u64,
    pub scope: Scope,
    pub cause: Option<u64>,
    pub origin: Origin,
}

#[derive(Clone, Serialize, Deserialize)]
struct Run {
    id: u64,
    scope: Scope,
    rule: u64,
    due: u64,
    started: bool,
    result: Option<[u8; 32]>,
    sources: Vec<u64>,
}

/// 一个对象、一条连续的已提交事件流。重建时只恢复意图，不执行探测。
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Queue {
    events: BTreeMap<u64, Notice>,
    runs: Vec<Run>,
    last_seen: u64,
}

impl Queue {
    /// 在宿主账本的同一事务内保存事件、来源和后续意图。拒绝即不写入。
    pub fn transact<T>(
        ledger: &impl crate::Ledger,
        scope: Scope,
        update: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        require(scope.valid(), "无效维护范围")?;
        let key = format!("{}/{}", scope.project, scope.object);
        ledger
            .transact(|tx| {
                let before = tx.get("maintenance", &key)?;
                let mut queue: Self = match &before {
                    Some(data) => {
                        serde_json::from_slice(data).map_err(|_| crate::Error::InvalidData)?
                    }
                    None => Self::default(),
                };
                let result = update(&mut queue);
                if result.is_ok() {
                    if queue
                        .events
                        .values()
                        .any(|e| e.scope.project != scope.project || e.scope.object != scope.object)
                    {
                        return Err(crate::Error::InvalidData);
                    }
                    let bytes =
                        serde_json::to_vec(&queue).map_err(|_| crate::Error::InvalidData)?;
                    if before.as_ref() != Some(&bytes) && !queue.events.is_empty() {
                        tx.put("maintenance", &key, bytes)?;
                    }
                }
                Ok(result)
            })
            .map_err(|e| format!("维护账本未确认，核对原事件 {e:?}"))?
    }

    fn latest(&self) -> Option<&Run> {
        self.runs.last()
    }

    pub fn consume(&mut self, authority: &Authority, n: Notice, now: u64) -> Result<bool> {
        if let Some(old) = self.events.get(&n.sequence) {
            require(*old == n, "重放的事件内容不同")?;
            return Ok(false);
        }
        require(
            n.sequence == self.events.len() as u64 + 1 && now >= self.last_seen,
            "时序不连续",
        )?;
        require(
            self.events.values().next().is_none_or(|first| {
                first.scope.project == n.scope.project && first.scope.object == n.scope.object
            }),
            "事件流范围变更",
        )?;
        require(
            authority.allows(n.scope, n.rule, now, Action::Read),
            "未获观察权",
        )?;
        let mut cursor = n;
        let mut inherited = false;
        while let Some(id) = cursor.cause {
            require(id < cursor.sequence, "事件因果环")?;
            let cause = self.events.get(&id).ok_or("缺少来源事件")?;
            if cause.origin != Origin::Save {
                inherited = true;
                break;
            }
            cursor = *cause;
        }
        let due = now.checked_add(2).ok_or("防抖时钟溢出")?;
        self.events.insert(n.sequence, n);
        self.last_seen = now;
        if inherited
            || n.origin != Origin::Save
            || !authority.allows(n.scope, n.rule, now, Action::Reproduce)
        {
            return Ok(false);
        }
        if let Some(run) = self
            .runs
            .iter_mut()
            .find(|r| r.scope == n.scope && r.rule == n.rule)
        {
            run.sources.push(n.sequence);
            if !run.started {
                run.due = due;
            }
            return Ok(false);
        }
        if self
            .latest()
            .is_some_and(|r| r.scope.baseline > n.scope.baseline)
        {
            return Ok(false);
        }
        self.runs.push(Run {
            id: n.sequence,
            scope: n.scope,
            rule: n.rule,
            due,
            started: false,
            result: None,
            sources: vec![n.sequence],
        });
        Ok(true)
    }

    pub fn take(&mut self, authority: &Authority, now: u64) -> Result<Option<u64>> {
        let Some(r) = self.runs.last_mut() else {
            return Ok(None);
        };
        require(
            now >= self.last_seen && authority.allows(r.scope, r.rule, now, Action::Reproduce),
            "当前不可领诊断",
        )?;
        if r.started || now < r.due {
            return Ok(None);
        }
        r.started = true;
        Ok(Some(r.id))
    }

    pub fn record(&mut self, id: u64, report: [u8; 32]) -> Result<()> {
        let run = self
            .runs
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or("未知检查号")?;
        require(
            run.started && report != [0; 32] && run.result.is_none_or(|d| d == report),
            "检查未领或与原报告不符",
        )?;
        run.result = Some(report);
        Ok(())
    }
    pub fn current_result(&self) -> Option<[u8; 32]> {
        self.latest().and_then(|r| r.result)
    }
}

pub(super) fn fixture() -> (Grant, Change) {
    let scope = Scope {
        project: 1,
        object: 2,
        baseline: 1,
        environment: [3; 32],
        plan: [4; 32],
    };
    let approval = Approval {
        target: 1,
        file: 7,
        max_bytes: 120,
        rollback: [6; 32],
    };
    let grant = Grant {
        scope,
        rule: 3,
        requested: Mode::Manage,
        expires: 40,
        read: true,
        isolated: true,
        patch: true,
        merge: Some(approval),
    };
    let change = Change {
        target: 1,
        file: 7,
        bytes: 80,
        rollback: [6; 32],
        candidate: [7; 32],
        matrix: scope.plan,
        wrapping_only: true,
        independently_verified: true,
        accepted: true,
    };
    (grant, change)
}

pub(super) fn exercise(log: &mut Vec<String>) -> Result<()> {
    use Mode::*;
    let (g, c) = fixture();
    let scope = g.scope;
    require(
        Authority::default().evaluate(scope, 3, 0).effective == Off,
        "无配置未关闭",
    )?;
    for requested in [Off, Observe, Diagnose, Repair, Manage] {
        let a = Authority::new(vec![Grant { requested, ..g }]);
        for (act, min) in [
            (Action::Read, Observe),
            (Action::Reproduce, Diagnose),
            (Action::Patch, Repair),
            (Action::Merge(c), Manage),
        ] {
            require(
                a.allows(scope, 3, 0, act) == (requested >= min),
                "维护模式越界",
            )?;
        }
        require(
            !a.allows(scope, 3, 0, Action::Publish) && !a.allows(scope, 3, 40, Action::Read),
            "过期或发布越权",
        )?;
    }
    let weak = Authority::new(vec![
        g,
        Grant {
            isolated: false,
            ..g
        },
    ])
    .evaluate(scope, 3, 0);
    let manual = Authority::new(vec![Grant { merge: None, ..g }]).evaluate(scope, 3, 0);
    require(
        weak.effective == Observe
            && weak.reason.is_some()
            && manual.effective == Repair
            && manual.reason.is_some(),
        "降级无效",
    )?;
    let auth = Authority::new(vec![g]);
    for delta in [
        Change {
            wrapping_only: false,
            ..c
        },
        Change { target: 2, ..c },
        Change { bytes: 121, ..c },
        Change {
            independently_verified: false,
            ..c
        },
        Change {
            accepted: false,
            ..c
        },
        Change { file: 8, ..c },
    ] {
        require(
            !auth.allows(scope, 3, 0, Action::Merge(delta)),
            "预授权被扩大",
        )?;
    }
    log.push(
        "J1 默认关闭，五种模式逐项核权。隔离缺失降至观察，自动修复待批，所有模式禁止发布".into(),
    );

    let mut q = Queue::default();
    let first = Notice {
        sequence: 1,
        scope,
        rule: g.rule,
        cause: None,
        origin: Origin::Save,
    };
    require(
        q.consume(&auth, first, 0)? && !q.consume(&auth, first, 0)?,
        "同号重放重复排队",
    )?;
    require(
        !q.consume(
            &auth,
            Notice {
                sequence: 2,
                ..first
            },
            1,
        )? && q.take(&auth, 2)?.is_none(),
        "防抖窗口失效",
    )?;
    for (i, origin) in [
        Origin::Report,
        Origin::Screenshot,
        Origin::Fix,
        Origin::Save,
    ]
    .into_iter()
    .enumerate()
    {
        let n = Notice {
            sequence: i as u64 + 3,
            origin,
            cause: Some(i as u64 + 2),
            ..first
        };
        require(!q.consume(&auth, n, 2)?, "维护产物自触发")?;
    }
    require(
        q.take(&auth, 3)? == Some(1) && q.take(&auth, 3)?.is_none(),
        "同版重复领",
    )?;
    let new = Scope {
        baseline: 2,
        ..scope
    };
    let next = Authority::new(vec![Grant { scope: new, ..g }]);
    require(
        q.consume(
            &next,
            Notice {
                sequence: 7,
                scope: new,
                ..first
            },
            4,
        )? && q.take(&next, 6)? == Some(7),
        "新版未独立评估",
    )?;
    q.record(7, [7; 32])?;
    q.record(1, [1; 32])?;
    require(
        q.current_result() == Some([7; 32]) && q.runs.len() == 2,
        "旧报告覆盖新版本",
    )?;
    log.push("J2 七个来源事件归入两版检查。报告、截图和候选不自触发，迟到报告仍归原版".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gaps_same_id_mutation_and_expired_grants_do_not_start_work() {
        let (grant, _) = fixture();
        let auth = Authority::new(vec![grant]);
        let n = Notice {
            scope: grant.scope,
            rule: grant.rule,
            sequence: 1,
            cause: None,
            origin: Origin::Save,
        };
        let mut queue = Queue::default();
        assert!(
            queue
                .consume(&auth, Notice { sequence: 2, ..n }, 0)
                .is_err()
        );
        assert!(queue.consume(&auth, n, 0).unwrap());
        let mut replay: Queue =
            serde_json::from_slice(&serde_json::to_vec(&queue).unwrap()).unwrap();
        assert!(!replay.consume(&auth, n, 3).unwrap());
        assert!(
            replay
                .consume(
                    &auth,
                    Notice {
                        origin: Origin::Fix,
                        ..n
                    },
                    3
                )
                .is_err()
        );
        assert!(replay.take(&auth, grant.expires).is_err());
        assert!(replay.take(&Authority::default(), 3).is_err());
        assert!(replay.current_result().is_none());
    }

    #[test]
    fn overlapping_policy_is_intersection_even_when_order_changes() {
        let (g, change) = fixture();
        let other = Grant {
            merge: Some(Approval {
                target: 17,
                ..g.merge.unwrap()
            }),
            ..g
        };
        assert_eq!(
            Authority::new(vec![g, other])
                .evaluate(g.scope, g.rule, 0)
                .effective,
            Mode::Repair
        );
        let deny = Grant {
            requested: Mode::Observe,
            ..g
        };
        for grants in [vec![g, deny], vec![deny, g]] {
            let auth = Authority::new(grants);
            assert!(auth.allows(g.scope, g.rule, 0, Action::Read));
            assert!(!auth.allows(g.scope, g.rule, 0, Action::Merge(change)));
            assert!(!auth.allows(g.scope, g.rule + 1, 0, Action::Read));
            assert!(!auth.allows(
                Scope {
                    baseline: 2,
                    ..g.scope
                },
                g.rule,
                0,
                Action::Read
            ));
        }
    }

    #[test]
    fn only_maintenance_ancestors_block_cascaded_saves() {
        let (g, _) = fixture();
        for origin in [Origin::Save, Origin::Fix] {
            let mut queue = Queue::default();
            for sequence in 1..=3 {
                let scope = Scope {
                    baseline: sequence,
                    ..g.scope
                };
                let current = Authority::new(vec![Grant { scope, ..g }]);
                let event = Notice {
                    scope,
                    rule: g.rule,
                    sequence,
                    cause: (sequence > 1).then_some(sequence - 1),
                    origin: if sequence == 1 { origin } else { Origin::Save },
                };
                assert_eq!(
                    queue.consume(&current, event, sequence).unwrap(),
                    origin == Origin::Save
                );
            }
        }
    }
}
