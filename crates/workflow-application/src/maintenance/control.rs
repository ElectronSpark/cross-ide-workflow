//! 维护撤权与工程停写分开。只存原请求和收件事实，不执行合入或补偿。
use super::*;
use scheduling::{acquire, release, request};

#[derive(Clone, Copy)]
pub enum Failure {
    Page,
    Executor,
    Writer,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Queued,
    Pending,
    Confirmed([u8; 32]),
    Cancelled,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Intent {
    scope: Scope,
    rule: u64,
    action: Action,
    ticket: Ticket,
    policy_epoch: u64,
    generation: u64,
    state: Outcome,
}

#[derive(Clone, Copy)]
pub struct Recovery {
    pub actor: u64,
    pub generation: u64,
    pub witnessed: [u8; 32],
    pub writer_isolated: bool,
    pub sole_lock: bool,
    pub stops_checked: bool,
    pub effects_checked: bool,
    pub occupancy_checked: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Control {
    authority: Authority,
    policy_epoch: u64,
    generation: u64,
    watermark: u64,
    independent: u64,
    writer_actor: u64,
    executor_actor: u64,
    page: bool,
    executor: bool,
    writer: bool,
    stopped: bool,
    arbiter: Arbiter,
    binding: Option<(Ticket, Scope, u64, Change)>,
    intents: BTreeMap<u64, Intent>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unsent_releases: BTreeMap<u64, [u8; 32]>,
}

impl Control {
    /// 外部身份由受信宿主提供。恢复岗须在故障域外，不能是维护执行岗或当前写者。
    pub fn new(
        arbiter: Arbiter,
        authority: Authority,
        writer_actor: u64,
        executor_actor: u64,
        independent: u64,
    ) -> Result<Self> {
        require(
            ![writer_actor, executor_actor, independent].contains(&0)
                && writer_actor != executor_actor
                && independent != writer_actor
                && independent != executor_actor,
            "恢复岗须独立于故障范围",
        )?;
        Ok(Self {
            authority,
            policy_epoch: 1,
            generation: 1,
            watermark: 0,
            independent,
            writer_actor,
            executor_actor,
            page: true,
            executor: true,
            writer: true,
            stopped: false,
            arbiter,
            binding: None,
            intents: BTreeMap::new(),
            unsent_releases: BTreeMap::new(),
        })
    }

    /// 在专用合入池申请一次独占，业务票不能用作维护票。未获预留时不提交部分变更。
    pub fn reserve_merge(
        &mut self,
        job: u64,
        scope: Scope,
        rule: u64,
        change: Change,
        now: u64,
    ) -> Result<Ticket> {
        require(
            self.writer
                && self.executor
                && !self.stopped
                && self.binding.is_none()
                && self
                    .authority
                    .allows(scope, rule, now, Action::Merge(change)),
            "未获本次合入许可",
        )?;
        let mut a = self.arbiter.clone();
        let mut proposal = request(job, Priority::P3, "merge");
        proposal.project = scope.project;
        proposal.revision = scope.baseline;
        a.submit(proposal, None)?;
        let ticket = acquire(&mut a)?;
        require(ticket.job == job, "本轮未获维护席")?;
        self.binding = Some((ticket, scope, rule, change));
        self.arbiter = a;
        Ok(ticket)
    }

    pub fn inspect(&self, via_page: bool) -> Result<(u64, u64)> {
        require(self.writer && (!via_page || self.page), "该控制入口不可用")?;
        Ok((self.generation, self.watermark))
    }
    fn check(&self, e: Intent, now: u64) -> Result<()> {
        require(
            self.writer
                && self.executor
                && !self.stopped
                && self.generation == e.generation
                && self.policy_epoch == e.policy_epoch
                && self.binding.is_some_and(|(t, scope, rule, change)| {
                    t == e.ticket
                        && e.scope == scope
                        && e.rule == rule
                        && e.action == Action::Merge(change)
                })
                && e.scope.project == e.ticket.project
                && self.arbiter.writable(e.ticket)
                && self.authority.allows(e.scope, e.rule, now, e.action),
            "旧身份、停令、作用域或策略已变",
        )
    }

    pub fn enqueue(
        &mut self,
        id: u64,
        t: Ticket,
        scope: Scope,
        rule: u64,
        action: Action,
        now: u64,
    ) -> Result<()> {
        require(
            id != 0
                && !self.intents.contains_key(&id)
                && !self.intents.values().any(|e| {
                    e.ticket == t
                        && (e.state != Outcome::Queued || e.policy_epoch == self.policy_epoch)
                }),
            "未决操作只可查询原号",
        )?;
        let e = Intent {
            scope,
            rule,
            action,
            ticket: t,
            policy_epoch: self.policy_epoch,
            generation: self.generation,
            state: Outcome::Queued,
        };
        self.check(e, now)?;
        self.intents.insert(id, e);
        Ok(())
    }

    /// 只在首次转入未决时返回 true。宿主须先持久化结果，才能尝试获准的外部操作。
    pub fn prepare(&mut self, id: u64, now: u64) -> Result<bool> {
        let e = *self.intents.get(&id).ok_or("未知操作")?;
        if e.state != Outcome::Queued {
            return Ok(false);
        }
        self.check(e, now)?;
        require(
            !self
                .intents
                .values()
                .any(|i| i.ticket == e.ticket && i.state == Outcome::Pending),
            "有在途",
        )?;
        self.arbiter.gate(e.ticket, Gate::PendingEffect)?;
        self.intents.get_mut(&id).ok_or("原件缺失")?.state = Outcome::Pending;
        Ok(true)
    }

    pub fn status(&self, id: u64) -> Option<Outcome> {
        self.intents.get(&id).map(|e| e.state)
    }

    pub fn reconcile(&mut self, id: u64, receipt: [u8; 32]) -> Result<bool> {
        require(self.writer && receipt != [0; 32], "写者或原件未知")?;
        let e = self.intents.get_mut(&id).ok_or("未知操作")?;
        if e.state == Outcome::Confirmed(receipt) {
            return Ok(false);
        }
        require(e.state == Outcome::Pending, "操作不在途或回执不一致")?;
        self.arbiter.gate(e.ticket, Gate::Safe)?;
        e.state = Outcome::Confirmed(receipt);
        Ok(true)
    }

    /// 只在外部已独立核对释放证明后收束原预留。撤权时不把清理记成正常完工。
    pub fn confirm_release(&mut self, id: u64, ticket: Ticket) -> Result<()> {
        require(
            self.intents
                .get(&id)
                .is_some_and(|e| e.ticket == ticket && matches!(e.state, Outcome::Confirmed(_))),
            "未决或错号的占用不能回收",
        )?;
        self.release_binding(ticket)
    }

    /// 独立岗须在当前快照上核实未发送和实际释放，包含尚未登记任何意图的预留。
    pub fn cancel_unsent(
        &mut self,
        ticket: Ticket,
        actor: u64,
        witnessed: [u8; 32],
        release_receipt: [u8; 32],
    ) -> Result<()> {
        require(
            actor == self.independent
                && actor != self.writer_actor
                && actor != self.executor_actor
                && witnessed == self.fingerprint()?
                && release_receipt != [0; 32]
                && !self.unsent_releases.values().any(|r| *r == release_receipt)
                && self
                    .intents
                    .values()
                    .all(|e| e.ticket != ticket || e.state == Outcome::Queued),
            "缺少独立核准、释放证明或已有发送记录",
        )?;
        self.release_binding(ticket)?;
        self.unsent_releases.insert(ticket.job, release_receipt);
        Ok(())
    }

    fn release_binding(&mut self, ticket: Ticket) -> Result<()> {
        require(
            self.writer
                && self.binding.is_some_and(|(t, ..)| t == ticket)
                && !self
                    .intents
                    .values()
                    .any(|e| e.ticket == ticket && e.state == Outcome::Pending),
            "无当前写权、票据不符或同票仍有在途",
        )?;
        let mut a = self.arbiter.clone();
        a.finish(ticket, false)?;
        release(&mut a, ticket)?;
        self.arbiter = a;
        self.binding = None;
        for e in self
            .intents
            .values_mut()
            .filter(|e| e.ticket == ticket && e.state == Outcome::Queued)
        {
            e.state = Outcome::Cancelled;
        }
        Ok(())
    }

    fn invalidate(&mut self) -> Result<()> {
        self.policy_epoch = self.policy_epoch.checked_add(1).ok_or("策略水位耗尽")?;
        Ok(())
    }
    pub fn stop(&mut self, yes: bool) -> Result<()> {
        require(yes || self.writer, "写入口失效不能解停")?;
        self.invalidate()?;
        self.stopped = yes;
        self.arbiter.stop(yes || !self.writer);
        Ok(())
    }
    pub fn revoke(&mut self) -> Result<()> {
        self.invalidate()?;
        self.authority = Authority::default();
        if let Some((t, ..)) = self.binding {
            self.arbiter.revoke(t.job)?;
        }
        Ok(())
    }

    pub fn fail(&mut self, which: Failure) -> Result<()> {
        match which {
            Failure::Page => self.page = false,
            Failure::Executor => {
                self.invalidate()?;
                self.executor = false;
                if let Some((t, ..)) = self.binding {
                    self.arbiter.disconnect(t)?;
                }
            }
            Failure::Writer => {
                self.invalidate()?;
                self.writer = false;
                self.arbiter.stop(true);
                if let Some((t, ..)) = self.binding {
                    self.arbiter.disconnect(t)?;
                }
            }
        }
        Ok(())
    }

    /// 由故障范围外的岗位提供独立保存的摘要。覆盖水位、授权、持票与未决原件。
    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        digest(self)
    }

    pub fn recover(&mut self, proof: Recovery) -> Result<()> {
        require(
            !self.writer
                && proof.actor == self.independent
                && proof.actor != self.writer_actor
                && proof.actor != self.executor_actor
                && proof.generation == self.generation
                && proof.witnessed == self.fingerprint()?
                && proof.writer_isolated
                && proof.sole_lock
                && proof.stops_checked
                && proof.effects_checked
                && proof.occupancy_checked,
            "恢复身份或核对条件不足",
        )?;
        self.generation = self.generation.checked_add(1).ok_or("代次耗尽")?;
        self.writer = true;
        self.arbiter.stop(self.stopped);
        Ok(())
    }

    // 独立于页面和维护执行器的业务进展，须有实领及释放回执。
    fn business(&mut self, generation: u64, job: u64) -> Result<()> {
        require(
            self.writer && generation == self.generation && !self.stopped,
            "唯一写入口不可用",
        )?;
        let mut a = self.arbiter.clone();
        a.submit(request(job, Priority::P2, "business"), None)?;
        let ticket = acquire(&mut a)?;
        require(ticket.job == job, "未获对应业务票")?;
        a.finish(ticket, true)?;
        release(&mut a, ticket)?;
        require(a.phase(job) == Some(Phase::Done), "未核实业务完成")?;
        self.watermark = self.watermark.checked_add(1).ok_or("业务水位耗尽")?;
        self.arbiter = a;
        Ok(())
    }
}

fn fixture() -> Result<(Control, Ticket, Scope, Action)> {
    let (g, c) = admission::fixture();
    let mut a = Arbiter::default();
    a.pool("business", &[], 1, PoolMode::Logical)?;
    a.pool("merge", &[], 1, PoolMode::Logical)?;
    let mut m = Control::new(a, Authority::new(vec![g]), 1, 2, 9)?;
    let t = m.reserve_merge(1, g.scope, g.rule, c, 0)?;
    Ok((m, t, g.scope, Action::Merge(c)))
}

fn witness(control: &Control) -> Result<Recovery> {
    Ok(Recovery {
        actor: 9,
        generation: control.generation,
        witnessed: control.fingerprint()?,
        writer_isolated: true,
        sole_lock: true,
        stops_checked: true,
        effects_checked: true,
        occupancy_checked: true,
    })
}

pub(super) fn exercise(log: &mut Vec<String>) -> Result<()> {
    let (mut m, t, scope, merge) = fixture()?;
    m.enqueue(1, t, scope, 3, merge, 0)?;
    m.stop(true)?;
    require(m.prepare(1, 1).is_err(), "停令后仍可发送")?;
    m.stop(false)?;
    require(m.prepare(1, 1).is_err(), "旧意图自动补跑")?;
    m.enqueue(2, t, scope, 3, merge, 1)?;
    require(m.prepare(2, 2)?, "首发未决缺失")?;
    m.revoke()?;
    m.stop(true)?;
    m.fail(Failure::Writer)?;
    let backup = serde_json::to_vec(&m).map_err(|_| "快照失败")?;
    let saved = witness(&m)?;
    drop(m);
    let mut m: Control = serde_json::from_slice(&backup).map_err(|_| "重建失败")?;
    m.recover(saved)?;
    require(
        m.stopped
            && m.status(2) == Some(Outcome::Pending)
            && !m.prepare(2, 3)?
            && m.arbiter.finish(t, false).is_err()
            && m.confirm_release(2, t).is_err(),
        "未决丢失或占用被提前释放",
    )?;
    m.stop(false)?;
    require(
        !m.prepare(2, 4)?
            && m.reconcile(2, [8; 32])?
            && !m.reconcile(2, [8; 32])?
            && m.reconcile(2, [9; 32]).is_err()
            && m.enqueue(3, t, scope, 3, merge, 5).is_err(),
        "重发、冲突回执或撤权复活",
    )?;
    m.confirm_release(2, t)?;
    require(
        m.arbiter.phase(t.job) == Some(Phase::Cancelled)
            && !m.arbiter.writable(t)
            && m.authority.evaluate(scope, 3, 5).effective == Mode::Off,
        "撤权后占用未回收或权限复活",
    )?;
    // 历史票据保留供追溯，实际释放以原票失效和同池重新授票为准。
    m.arbiter.submit(request(4, Priority::P2, "merge"), None)?;
    let successor = acquire(&mut m.arbiter)?;
    require(
        successor.job == 4 && successor.fence > t.fence,
        "同池后继未能实领",
    )?;
    log.push(
        "J5 停令拦截旧排队意图。撤权和快照重建后保留未决占用，原号回执仅核销一次，解停未恢复授权"
            .into(),
    );

    let (mut m, t, scope, merge) = fixture()?;
    m.fail(Failure::Page)?;
    require(
        m.inspect(true).is_err() && m.inspect(false)? == (1, 0) && m.executor,
        "页面故障扩大",
    )?;
    m.business(1, 2)?;
    require(m.inspect(false)? == (1, 1), "独立入口未见进展")?;
    m.fail(Failure::Executor)?;
    require(
        m.enqueue(1, t, scope, 3, merge, 1).is_err() && !m.arbiter.writable(t),
        "故障执行器仍可工作",
    )?;
    m.business(1, 3)?;
    require(m.inspect(false)? == (1, 2), "执行器故障后业务未推进")?;
    m.fail(Failure::Writer)?;
    let stale = witness(&m)?;
    require(
        m.business(1, 4).is_err() && !m.arbiter.writable(t),
        "失联后仍可写",
    )?;
    m.stop(true)?;
    require(m.recover(stale).is_err(), "旧水位越过新停令")?;
    let current = witness(&m)?;
    for invalid in [
        Recovery {
            actor: 1,
            ..current
        },
        Recovery {
            actor: 2,
            ..current
        },
        Recovery {
            sole_lock: false,
            ..current
        },
        Recovery {
            writer_isolated: false,
            ..current
        },
        Recovery {
            effects_checked: false,
            ..current
        },
        Recovery {
            stops_checked: false,
            ..current
        },
        Recovery {
            occupancy_checked: false,
            ..current
        },
    ] {
        require(m.recover(invalid).is_err(), "故障方自证或缺凭据恢复")?;
    }
    m.recover(current)?;
    require(m.business(2, 4).is_err(), "恢复自行解停")?;
    m.stop(false)?;
    require(m.business(1, 4).is_err(), "旧写者复活")?;
    m.business(2, 4)?;
    require(m.watermark == 3 && !m.executor, "未实领或维护线自行解禁")?;
    log.push("J6 页面和维护执行器分次失效，业务各完成一次新领取。唯一写入口失联时停写，独立核验换代及另行解停后新代续领".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsent_release_requires_current_independent_approval_and_a_free_ticket() {
        for queued in [false, true] {
            for revoked in [false, true] {
                let (mut m, t, scope, action) = fixture().unwrap();
                if queued {
                    m.enqueue(1, t, scope, 3, action, 0).unwrap();
                }
                let stale = m.fingerprint().unwrap();
                if revoked {
                    m.revoke().unwrap();
                } else {
                    m.fail(Failure::Executor).unwrap();
                }
                assert!(m.prepare(1, 1).is_err());
                let current = m.fingerprint().unwrap();
                assert!(m.cancel_unsent(t, 9, stale, [5; 32]).is_err());
                assert!(m.cancel_unsent(t, 2, current, [5; 32]).is_err());
                assert!(m.cancel_unsent(t, 9, current, [0; 32]).is_err());
                assert_eq!(current, m.fingerprint().unwrap());
                m.cancel_unsent(t, 9, current, [5; 32]).unwrap();
                assert!(m.binding.is_none() && !m.arbiter.writable(t));
                assert!(m.status(1) == queued.then_some(Outcome::Cancelled));
                m.arbiter
                    .submit(request(2, Priority::P2, "merge"), None)
                    .unwrap();
                assert!(acquire(&mut m.arbiter).unwrap().fence > t.fence);
            }
        }
    }

    #[test]
    fn earlier_queued_intent_cannot_release_later_pending_operation() {
        let (mut m, t, scope, action) = fixture().unwrap();
        m.enqueue(1, t, scope, 3, action, 0).unwrap();
        m.stop(true).unwrap();
        m.stop(false).unwrap();
        m.enqueue(2, t, scope, 3, action, 1).unwrap();
        assert!(m.prepare(2, 1).unwrap());
        m.revoke().unwrap();
        let before = m.fingerprint().unwrap();
        assert!(m.cancel_unsent(t, 9, before, [5; 32]).is_err());
        assert!(m.confirm_release(1, t).is_err());
        assert_eq!(before, m.fingerprint().unwrap());
        m.reconcile(2, [6; 32]).unwrap();
        let checked = m.fingerprint().unwrap();
        assert!(m.cancel_unsent(t, 9, checked, [5; 32]).is_err());
        m.confirm_release(2, t).unwrap();
    }

    #[test]
    fn pending_merge_blocks_substitution_and_replay_on_other_number() {
        let (mut m, t, scope, action) = fixture().unwrap();
        let mut other = t;
        other.fence += 1;
        assert!(m.enqueue(1, other, scope, 3, action, 0).is_err());
        let Action::Merge(mut change) = action else {
            panic!()
        };
        change.candidate = [9; 32];
        assert!(m.enqueue(1, t, scope, 3, Action::Merge(change), 0).is_err());
        m.enqueue(1, t, scope, 3, action, 0).unwrap();
        assert!(m.enqueue(2, t, scope, 3, action, 0).is_err());
        assert!(m.prepare(1, 1).unwrap());
        assert!(m.enqueue(2, t, scope, 3, action, 1).is_err());
        assert!(m.reconcile(2, [4; 32]).is_err());
        assert!(m.reconcile(1, [4; 32]).unwrap());
        assert!(m.enqueue(2, t, scope, 3, action, 1).is_err());
        assert!(m.confirm_release(1, other).is_err());
        m.confirm_release(1, t).unwrap();
    }

    #[test]
    fn recovery_is_bound_to_current_snapshot_and_an_independent_actor() {
        for actor in [0, 1, 2] {
            assert!(Control::new(Arbiter::default(), Authority::default(), 1, 2, actor).is_err());
        }
        let (mut m, t, scope, action) = fixture().unwrap();
        m.fail(Failure::Writer).unwrap();
        let old = witness(&m).unwrap();
        m.revoke().unwrap();
        assert!(m.recover(old).is_err());
        let fresh = witness(&m).unwrap();
        m.recover(fresh).unwrap();
        assert!(m.recover(fresh).is_err());
        assert!(m.enqueue(7, t, scope, 3, action, 4).is_err());
    }
}
