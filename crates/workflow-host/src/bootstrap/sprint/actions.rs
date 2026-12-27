use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    name: String,
    goal: String,
    owner: String,
    zone: String,
    unit: String,
    jobs: Vec<u64>,
    references: Vec<u64>,
    deadline: Option<u64>,
    budget: Option<u64>,
    target: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    id: u64,
    version: u64,
    approved: bool,
    reason: String,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Draft(Draft),
    Freeze(Step),
    Start(Step),
    Pause(Step),
    Resume(Step),
    Stop(Step),
    Amend {
        id: u64,
        version: u64,
        approved: bool,
        reason: String,
        add: Vec<u64>,
        remove: Vec<u64>,
    },
    Close {
        id: u64,
        version: u64,
        approved: bool,
        reason: String,
        backlog: Vec<u64>,
        carry: Vec<u64>,
    },
    Classify {
        jobs: Vec<u64>,
        line: Line,
        approved: bool,
        reason: String,
    },
}

pub(in crate::bootstrap) fn check_call(bytes: &[u8]) -> R<()> {
    team::filter::strict(bytes)?;
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "Sprint 操作字段缺失或无效".into())
}

fn ids(list: &[u64]) -> R<BTreeSet<u64>> {
    let set = BTreeSet::from_iter(list.iter().copied());
    if set.len() != list.len() || set.contains(&0) {
        return Err("请核对原号，不能为零或重复".into());
    }
    Ok(set)
}
fn text(v: &str, max: usize) -> bool {
    !v.trim().is_empty() && v.chars().count() <= max && !team::filter::sensitive(v)
}
fn zone(v: &str) -> bool {
    let [sign @ (b'+' | b'-'), a, b, b':', c, d] = v.as_bytes() else {
        return false;
    };
    if ![a, b, c, d].iter().all(|n| n.is_ascii_digit()) {
        return false;
    }
    let h = (a - b'0') * 10 + (b - b'0');
    let m = (c - b'0') * 10 + (d - b'0');
    (h < 14 && m < 60 || h == 14 && m == 0) && (*sign != b'-' || h != 0 || m != 0)
}
fn movable(s: &Office, id: u64) -> R<()> {
    let j = s.items.iter().find(|j| j.id == id).ok_or("找不到原单")?;
    if j.plan.cancelled || !matches!(j.state.as_str(), "queued" | "returned" | "blocked") {
        return Err(format!(
            "原单 #{id} 不可变更执行范围，先核对在途、签收和取消状态"
        ));
    }
    Ok(())
}
fn approve(approved: bool, reason: &str) -> R<()> {
    if !approved || !text(reason, 500) {
        return Err("需要主控明确核准及有效理由".into());
    }
    Ok(())
}

pub(super) struct Context<'a> {
    pub s: &'a Office,
    pub c: report::Coverage,
    pub at: u64,
    pub floor: gates::Floor,
    pub request: &'a str,
}

impl Context<'_> {
    fn entries(&self, list: &BTreeSet<u64>) -> R<BTreeMap<u64, String>> {
        list.iter()
            .map(|&id| {
                movable(self.s, id)?;
                Ok((
                    id,
                    self.c.keys.get(&id).ok_or("原单缺少当前条款依据")?.clone(),
                ))
            })
            .collect()
    }
    fn return_to(&self, line: Line) -> Mapping {
        Mapping {
            line,
            sprint: None,
            renew: Some(self.floor.clone()),
        }
    }
}

fn enter(mapping: &mut BTreeMap<u64, Mapping>, job: u64, id: u64, floor: &gates::Floor) -> R<()> {
    let prior = mapping.get(&job);
    if prior.is_some_and(|m| m.sprint.is_some()) {
        return Err(format!("原单 #{job} 已有执行范围，可作只读引用"));
    }
    let renew = prior
        .is_some_and(|m| m.renew.is_some())
        .then(|| floor.clone());
    mapping.insert(
        job,
        Mapping {
            line: Line::Member,
            sprint: Some(id),
            renew,
        },
    );
    Ok(())
}

impl Book {
    fn draft(&mut self, d: Draft, ctx: &Context<'_>) -> R<u64> {
        if !text(&d.name, 120)
            || !text(&d.owner, 120)
            || !text(&d.goal, 500)
            || !zone(&d.zone)
            || d.unit != "dispatch"
            || d.budget == Some(0)
            || d.deadline
                .is_some_and(|t| t <= ctx.at || t > 253_402_300_799)
            || (d.deadline.is_none() && d.budget.is_none() && !d.target)
        {
            return Err("核对名称、目标、负责人、时区、预算单位与至少一项有效停止条件".into());
        }
        let jobs = ctx.entries(&ids(&d.jobs)?)?;
        let references = ids(&d.references)?;
        if jobs.is_empty()
            || jobs.keys().any(|id| self.owner(*id).is_some())
            || references
                .iter()
                .any(|id| jobs.contains_key(id) || !ctx.s.items.iter().any(|j| j.id == *id))
        {
            return Err("执行范围不能为空、重复占用或与只读引用重叠".into());
        }
        let id = self.rows.len() as u64 + 1;
        self.rows.push(Sprint {
            id,
            version: 1,
            name: d.name,
            goal: d.goal,
            owner: d.owner,
            zone: d.zone,
            unit: d.unit,
            target: d.target,
            deadline: d.deadline,
            budget: d.budget,
            state: State::Draft,
            created_at: ctx.at,
            started_at: None,
            stopped_at: None,
            closed_at: None,
            reasons: vec![],
            initial: jobs.clone(),
            jobs,
            references,
            backlog: BTreeSet::new(),
            carry: BTreeSet::new(),
            operations: vec![],
            blocked_since: None,
            blocked_seconds: 0,
            archived: None,
        });
        Ok(id)
    }
    pub(super) fn execute(&mut self, b: &Value, ctx: &Context<'_>) -> R<Value> {
        let change: Change =
            serde_json::from_value(b.clone()).map_err(|_| "请核对 Sprint 操作字段")?;
        let op = b["op"].as_str().ok_or("缺少操作")?;
        let mut add = Vec::new();
        let mut remove = Vec::new();
        let (id, version) = match change {
            Change::Draft(d) => {
                add = d.jobs.clone();
                (Some(self.draft(d, ctx)?), 1)
            }
            Change::Classify {
                jobs,
                line,
                approved,
                reason,
            } => {
                approve(approved, &reason)?;
                if jobs.is_empty() || !matches!(line, Line::Continuous | Line::Backlog) {
                    return Err("只能显式安排积压池或连续线".into());
                }
                for id in ids(&jobs)? {
                    movable(ctx.s, id)?;
                    if self.owner(id).is_some() {
                        return Err("请先在原 Sprint 核准范围变更".into());
                    }
                    let prior = self.mapping.get(&id);
                    if prior.is_some_and(|m| m.line == line) {
                        return Err("原单所属范围未变化".into());
                    }
                    let renew = prior
                        .is_some_and(|m| m.renew.is_some())
                        .then(|| ctx.floor.clone());
                    self.mapping.insert(
                        id,
                        Mapping {
                            line,
                            sprint: None,
                            renew,
                        },
                    );
                }
                add = jobs;
                (None, self.version + 1)
            }
            action => {
                let (id, version, approved, reason) = match &action {
                    Change::Freeze(a)
                    | Change::Start(a)
                    | Change::Pause(a)
                    | Change::Resume(a)
                    | Change::Stop(a) => (a.id, a.version, a.approved, &a.reason),
                    Change::Amend {
                        id,
                        version,
                        approved,
                        reason,
                        ..
                    }
                    | Change::Close {
                        id,
                        version,
                        approved,
                        reason,
                        ..
                    } => (*id, *version, *approved, reason),
                    _ => unreachable!(),
                };
                approve(approved, reason)?;
                let r = self
                    .rows
                    .iter_mut()
                    .find(|r| r.id == id && r.version == version)
                    .ok_or("Sprint 不存在或版本已变化")?;
                let covered = ctx.c.covered(r);
                r.observe(ctx.at, covered.len() == r.jobs.len());
                match action {
                    Change::Freeze(_) if r.state == State::Draft => {
                        if r.deadline.is_some_and(|d| d <= ctx.at)
                            || ctx.entries(&r.jobs.keys().copied().collect())? != r.jobs
                        {
                            return Err("已过截止时间或条款版本发生变化".into());
                        }
                        for &job in r.jobs.keys() {
                            enter(&mut self.mapping, job, r.id, &ctx.floor)?;
                        }
                        r.state = State::Frozen;
                    }
                    Change::Start(_) if r.state == State::Frozen => {
                        if ctx.s.paused
                            || r.deadline.is_some_and(|d| d <= ctx.at)
                            || ctx.entries(&r.jobs.keys().copied().collect())? != r.jobs
                        {
                            return Err("请核对停令、截止时间和冻结条款".into());
                        }
                        r.started_at = Some(ctx.at);
                        r.state = State::Active;
                    }
                    Change::Pause(_) if r.state == State::Active => r.state = State::Paused,
                    Change::Resume(_) if r.state == State::Paused && !ctx.s.paused => {
                        r.state = State::Active
                    }
                    Change::Stop(_) if r.live() || r.state == State::Frozen => {
                        r.stop(ctx.at, vec!["manual"])
                    }
                    Change::Amend {
                        add: inbound,
                        remove: outbound,
                        ..
                    } if r.live() => {
                        let plus = ids(&inbound)?;
                        let minus = ids(&outbound)?;
                        if (plus.is_empty() && minus.is_empty())
                            || !plus.is_disjoint(&minus)
                            || !plus.is_disjoint(&r.references)
                            || plus.iter().any(|id| r.jobs.contains_key(id))
                            || minus.iter().any(|id| !r.jobs.contains_key(id))
                        {
                            return Err("请核对新增、移除、引用和原范围".into());
                        }
                        for (job, key) in ctx.entries(&plus)? {
                            enter(&mut self.mapping, job, r.id, &ctx.floor)?;
                            r.jobs.insert(job, key);
                        }
                        for &job in &minus {
                            movable(ctx.s, job)?;
                            if r.operations
                                .iter()
                                .any(|o| o.job == job && o.settled_at.is_none())
                            {
                                return Err("仍有预扣待核".into());
                            }
                            r.jobs.remove(&job);
                            self.mapping.insert(job, ctx.return_to(Line::Backlog));
                        }
                        if r.jobs.is_empty() {
                            return Err("执行范围不能清空，请停止后复盘".into());
                        }
                        add = inbound;
                        remove = outbound;
                    }
                    Change::Close { backlog, carry, .. } if r.state == State::Stopped => {
                        let back = ids(&backlog)?;
                        let forward = ids(&carry)?;
                        let missing = r
                            .jobs
                            .keys()
                            .filter(|id| !covered.contains(*id))
                            .copied()
                            .collect::<BTreeSet<_>>();
                        if !back.is_disjoint(&forward)
                            || !back.union(&forward).copied().eq(missing.iter().copied())
                        {
                            return Err("须逐单选择退回积压池或提议结转，不能遗漏或重复".into());
                        }
                        if r.operations.iter().any(|o| o.settled_at.is_none())
                            || ctx.s.items.iter().any(|j| {
                                r.jobs.contains_key(&j.id)
                                    && matches!(
                                        j.state.as_str(),
                                        "running" | "reviewing" | "uncertain" | "acceptance"
                                    )
                            })
                        {
                            return Err("请先核对原操作的在途、未决和签收".into());
                        }
                        for &job in r.jobs.keys() {
                            if covered.contains(&job) {
                                self.mapping.insert(
                                    job,
                                    Mapping {
                                        line: Line::Delivered,
                                        sprint: None,
                                        renew: None,
                                    },
                                );
                            } else {
                                self.mapping.insert(
                                    job,
                                    ctx.return_to(if back.contains(&job) {
                                        Line::Backlog
                                    } else {
                                        Line::Carry
                                    }),
                                );
                            }
                        }
                        r.state = State::Closed;
                        r.archived = Some(covered);
                        r.closed_at = Some(ctx.at);
                        r.backlog = back;
                        r.carry = forward;
                    }
                    _ => return Err("当前阶段或边界不允许这一动作".into()),
                }
                r.version = r.version.checked_add(1).ok_or("版本已耗尽")?;
                (Some(id), r.version)
            }
        };
        let event = self.events.len() + 1;
        self.events.push(
            json!({"id":event,"sprint":id,"version":version,"request":ctx.request,
            "op":op,"at":ctx.at,"actor":1,"reason":b["reason"],"approved":b["approved"],
            "line":b["line"],"add":add,"remove":remove,"backlog":b["backlog"],"carry":b["carry"]}),
        );
        Ok(json!({"id":id,"version":version,"event":event}))
    }
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    b: &Value,
    actor: u64,
    request: &str,
) -> Result<R<Value>, Error> {
    if actor != 1 {
        return Ok(Err("Sprint 仅限主控核定".into()));
    }
    let mut book = Book::load(tx)?;
    if !book.reconciled(tx)? {
        return Ok(Err("原操作与预扣不一致，请先核对".into()));
    }
    let ctx = Context {
        s,
        c: report::Coverage::from(s, &team::board_view(tx, s)?),
        at: now(),
        floor: gates::Floor::capture(tx)?,
        request,
    };
    let result = book.execute(b, &ctx);
    if result.is_ok() {
        book.save(tx)?;
    }
    Ok(result)
}
