//! 限于本工程的咨询与复核。actor 取自认证绑定，岗位、窗口和转述都不产生新票。
//! 这里只记录决定和证据，不取得工单办理权，也不执行或代理外部审批。

use super::inbox::Inbox;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use workflow_domain::collaboration::{
    Advice, Consultation, FrozenRoster, Opinion, Review, ReviewStatus, Route,
};

type Ids = BTreeSet<u64>;
type Choices = BTreeSet<String>;
type Outcome = Result<Value, String>;
const OWNER: u64 = 1;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Decisions {
    // 同一申请保留全部候选和反例。只有最后一版可以继续办理。
    requests: BTreeMap<u64, Vec<Request>>,
    knowledge: BTreeMap<u64, Note>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    id: u64,
    layer: String,
    scope: String,
    summary: String,
    readers: Ids,
    refs: Ids,
    expires: u64,
    revoked: bool,
    replaces: Option<u64>,
    evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Plan {
    question: String,
    candidate: String,
    options: Choices,
    voters: Ids,
    #[serde(default)]
    required: Ids,
    threshold: NonZeroUsize,
    blind: u64,
    operator: u64,
    deadline: u64,
    #[serde(default)]
    consult_until: Option<u64>,
    budget: u64,
    depth: u8,
    #[serde(default)]
    refs: Ids,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Request {
    id: u64,
    revision: u64,
    #[serde(flatten)]
    plan: Plan,
    votes: BTreeMap<u64, Reply>,
    checks: BTreeMap<u64, bool>,
    reviews: BTreeMap<u64, Finding>,
    supplements: BTreeMap<u64, Vec<Supplement>>,
    branches: Vec<Branch>,
    issues: Vec<Issue>,
    revoked: bool,
    accepted: Option<u64>,
    // 失权不删除原票，也不能靠重新启用岗位使旧版通过。
    #[serde(default, skip_serializing_if = "Ids::is_empty")]
    lost_roles: Ids,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Reply {
    choice: String,
    evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Finding {
    result: String,
    evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Supplement {
    missing: String,
    evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Branch {
    id: u64,
    parent: u64,
    to: u64,
    options: Choices,
    deadline: u64,
    budget: u64,
    depth: u8,
    revoked: bool,
    reply: Option<Reply>,
    late: Vec<Reply>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Issue {
    id: u64,
    options: Choices,
    // 键为原分支号。只有直接上级能把问题继续上交。
    reports: BTreeMap<u64, String>,
    answer: Option<Reply>,
}

fn require(test: bool, reason: &str) -> Result<(), String> {
    test.then_some(()).ok_or_else(|| reason.to_owned())
}

fn number(body: &Value, key: &str) -> Result<u64, String> {
    body[key].as_u64().ok_or_else(|| format!("缺少数字 {key}"))
}

fn text(body: &Value, key: &str) -> Result<String, String> {
    body[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("缺少 {key}"))
}

fn field<T: serde::de::DeserializeOwned>(body: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(body[key].clone()).map_err(|_| format!("{key} 格式错误"))
}

fn reply(body: &Value, options: &Choices) -> Result<Reply, String> {
    let choice = text(body, "choice")?;
    require(options.contains(&choice), "超出可选范围")?;
    Ok(Reply {
        choice,
        evidence: text(body, "evidence")?,
    })
}

impl Decisions {
    pub fn has_roster_loss(&self) -> bool {
        self.requests
            .values()
            .flatten()
            .any(|r| !r.lost_roles.is_empty())
    }

    pub fn recheck_roster(&mut self, inbox: &Inbox, now: u64) {
        self.record_losses(now, |role| !inbox.active(role));
    }

    /// A replacement credential cannot inherit an unsigned review or vote.
    pub fn lose_role(&mut self, actor: u64, now: u64) -> bool {
        self.record_losses(now, |role| role == actor)
    }

    pub fn has_unsigned_evidence(&self, actor: u64, now: u64) -> bool {
        self.requests
            .values()
            .filter_map(|history| history.last())
            .any(|r| {
                !r.revoked
                    && r.accepted.is_none()
                    && now < r.plan.deadline
                    && (r.votes.contains_key(&actor)
                        || r.checks.contains_key(&actor)
                        || r.reviews.contains_key(&actor))
            })
    }

    fn record_losses(&mut self, now: u64, lost: impl Fn(u64) -> bool) -> bool {
        let mut changed = false;
        for request in self.requests.values_mut().filter_map(|h| h.last_mut()) {
            if request.revoked || request.accepted.is_some() || now >= request.plan.deadline {
                continue;
            }
            let plan = &request.plan;
            let previous = request.lost_roles.len();
            request.lost_roles.extend(
                plan.voters
                    .iter()
                    .copied()
                    .chain([plan.blind, plan.operator])
                    .filter(|&role| lost(role)),
            );
            changed |= request.lost_roles.len() != previous;
        }
        changed
    }

    // 新条目只能引用已经存在的、更小的编号，按创建顺序单遍核验全部上游。
    // 查询也实时计算，过期不依赖轮询或后台更新，更不会复活已替换的派生条目。
    fn valid_notes(&self, now: u64) -> Ids {
        let mut valid = Ids::new();
        for note in self.knowledge.values() {
            if !note.revoked && now < note.expires && note.refs.is_subset(&valid) {
                valid.insert(note.id);
            }
        }
        valid
    }

    fn knowledge(&mut self, op: &str, body: &Value, now: u64) -> Outcome {
        if op == "knowledge_revoke" {
            let id = number(body, "id")?;
            self.knowledge.get_mut(&id).ok_or("未登记该来源")?.revoked = true;
            return Ok(json!({"id": id, "valid": false}));
        }
        require(
            matches!(op, "knowledge_add" | "knowledge_replace"),
            "未知知识操作",
        )?;
        let id = self.knowledge.len() as u64 + 1;
        let mut note = Note {
            id,
            layer: text(body, "layer")?,
            scope: text(body, "scope")?,
            summary: text(body, "summary")?,
            readers: field(body, "readers")?,
            refs: field(body, "refs")?,
            expires: number(body, "expires")?,
            revoked: false,
            replaces: None,
            evidence: None,
        };
        require(
            matches!(
                note.layer.as_str(),
                "project" | "decision" | "line" | "task" | "temporary"
            ) && note.readers.iter().all(|r| (1..=1_000_000).contains(r))
                && note.expires > now,
            "知识层、可见主体或期限无效",
        )?;
        let valid = self.valid_notes(now);
        require(note.refs.is_subset(&valid), "来源不存在或已经失效")?;
        for key in &note.refs {
            let source = &self.knowledge[key];
            require(
                (source.scope == "*" || source.scope == note.scope)
                    && note.readers.is_subset(&source.readers),
                "派生内容越出来源范围",
            )?;
        }
        if op == "knowledge_replace" {
            let old_id = number(body, "id")?;
            let old = self.knowledge.get(&old_id).ok_or("未登记被替换的来源")?;
            require(
                !self.knowledge.values().any(|v| v.replaces == Some(old_id))
                    && old.scope == note.scope
                    && old.layer == note.layer
                    && note.readers.is_subset(&old.readers),
                "范围不符或已有替代版本",
            )?;
            // 旧依赖逐项沿替代链重验，禁止删去失效来源再把旧摘要当作有效。
            let mut ancestors = note.refs.clone();
            for key in &note.refs {
                let mut predecessor = self.knowledge[key].replaces;
                while let Some(previous) = predecessor {
                    ancestors.insert(previous);
                    predecessor = self.knowledge[&previous].replaces;
                }
            }
            require(old.refs.is_subset(&ancestors), "须逐项重建来源引用")?;
            let mut dependencies = note.refs.clone();
            for source in self.knowledge.values().rev() {
                if dependencies.contains(&source.id) {
                    dependencies.extend(&source.refs);
                }
            }
            require(!dependencies.contains(&old_id), "替代版本不能依赖被替换项")?;
            note.evidence = Some(text(body, "evidence")?);
            note.replaces = Some(old_id);
            self.knowledge.get_mut(&old_id).ok_or("缺少来源")?.revoked = true;
        }
        self.knowledge.insert(id, note);
        Ok(json!({"id": id, "valid": true}))
    }

    fn open(&mut self, body: &Value, now: u64, revise: bool, roster: Option<&Inbox>) -> Outcome {
        let (id, revision, plan) = if revise {
            let id = number(body, "id")?;
            let history = self.requests.get(&id).ok_or("找不到原申请")?;
            let last = history.last().ok_or("缺少原件")?;
            require(
                last.revision == number(body, "revision")?
                    && !last.revoked
                    && last.review_status() == ReviewStatus::Returned,
                "只有当前退回稿可修订",
            )?;
            let mut plan = last.plan.clone();
            plan.candidate = text(body, "candidate")?;
            plan.blind = number(body, "blind")?;
            plan.operator = number(body, "operator")?;
            require(
                history.iter().all(|r| {
                    r.plan.candidate != plan.candidate
                        && !r.reviewers().contains(&plan.blind)
                        && !r.reviewers().contains(&plan.operator)
                }),
                "修订须换稿并另选两位未参审主体",
            )?;
            (id, last.revision + 1, plan)
        } else {
            let mut plan: Plan =
                serde_json::from_value(body.clone()).map_err(|_| "申请字段或门槛无效")?;
            plan.candidate = text(body, "candidate")?;
            (self.requests.len() as u64 + 1, 1, plan)
        };
        let seats = Ids::from([plan.blind, plan.operator]);
        require(
            seats.len() == 2
                && seats.is_disjoint(&plan.voters)
                && seats
                    .union(&plan.voters)
                    .all(|id| (2..=1_000_000).contains(id)),
            "两席必须独立且与主控、咨询主体分离",
        )?;
        require(
            roster.is_none_or(|inbox| seats.union(&plan.voters).all(|&id| inbox.active(id))),
            "咨询或复核岗位未登记或已停用，请核对名册",
        )?;
        require(
            plan.threshold.get() <= plan.voters.len()
                && plan.required.is_subset(&plan.voters)
                && !plan.question.trim().is_empty()
                && !plan.candidate.trim().is_empty()
                && !plan.options.is_empty()
                && plan.options.iter().all(|s| !s.is_empty() && s == s.trim())
                && plan.depth <= 8
                && plan.budget > 0
                && plan.deadline > now
                && plan
                    .consult_until
                    .is_none_or(|end| end > now && end <= plan.deadline),
            "门槛、材料、授权或期限无效",
        )?;
        require(
            plan.refs.is_subset(&self.valid_notes(now))
                && plan.refs.iter().all(|k| {
                    plan.voters.is_subset(&self.knowledge[k].readers)
                        && seats.is_subset(&self.knowledge[k].readers)
                }),
            "依据失效或未覆盖指定主体",
        )?;
        self.requests.entry(id).or_default().push(Request {
            id,
            revision,
            plan,
            votes: BTreeMap::new(),
            checks: BTreeMap::new(),
            reviews: BTreeMap::new(),
            supplements: BTreeMap::new(),
            branches: Vec::new(),
            issues: Vec::new(),
            revoked: false,
            accepted: None,
            lost_roles: Ids::new(),
        });
        Ok(json!({"id": id, "revision": revision}))
    }

    pub fn apply(&mut self, actor: u64, body: &Value, now: u64) -> Outcome {
        self.apply_with_roster(actor, body, now, None)
    }

    pub fn apply_with_roster(
        &mut self,
        actor: u64,
        body: &Value,
        now: u64,
        roster: Option<&Inbox>,
    ) -> Outcome {
        let op = text(body, "op")?;
        if op.starts_with("knowledge_") {
            require(actor == OWNER, "仅主控可登记或撤销知识")?;
            return self.knowledge(&op, body, now);
        }
        if matches!(op.as_str(), "decision_open" | "decision_revise") {
            require(actor == OWNER, "仅主控可提交或修订")?;
            return self.open(body, now, op == "decision_revise", roster);
        }
        require(
            actor == OWNER || roster.is_none_or(|inbox| inbox.active(actor)),
            "本岗未登记或已停用",
        )?;
        let id = number(body, "id")?;
        let valid = self.valid_notes(now);
        let request = self
            .requests
            .get_mut(&id)
            .and_then(|v| v.last_mut())
            .ok_or("无此申请")?;
        require(number(body, "revision")? == request.revision, "修订不匹配")?;
        request.act(&op, actor, body, now, &valid)
    }

    pub fn view(&self, actor: u64, now: u64) -> Value {
        let valid = self.valid_notes(now);
        let mut decisions = Vec::new();
        let mut withheld = Ids::new();
        for history in self.requests.values() {
            if let Some(current) = history.last()
                && let Some(mut row) = current.view(actor, now, &valid)
            {
                if actor == OWNER {
                    row["history"] = json!(&history[..history.len() - 1]);
                } else if current.reviewers().contains(&actor)
                    && current.checks.get(&actor) != Some(&true)
                {
                    withheld.extend(&current.plan.refs);
                }
                if actor != OWNER && !current.lost_roles.is_empty() {
                    continue;
                }
                decisions.push(row);
            }
        }
        // 自检前不得从知识检索旁路取得同一材料及其派生摘要。
        if !withheld.is_empty() {
            for note in self.knowledge.values().rev() {
                if withheld.contains(&note.id) {
                    withheld.extend(&note.refs);
                }
            }
            for note in self.knowledge.values() {
                if !withheld.is_disjoint(&note.refs) {
                    withheld.insert(note.id);
                }
            }
        }
        let knowledge: Vec<_> = self
            .knowledge
            .values()
            .filter_map(|note| {
                let active = valid.contains(&note.id);
                if actor == OWNER {
                    let mut row = json!(note);
                    row["valid"] = json!(active);
                    Some(row)
                } else if active && note.readers.contains(&actor) && !withheld.contains(&note.id) {
                    Some(
                        json!({"id": note.id, "layer": note.layer, "scope": note.scope,
                    "summary": note.summary, "refs": note.refs, "valid": true,
                    "expires": note.expires}),
                    )
                } else {
                    None
                }
            })
            .collect();
        json!({"decisions": decisions, "knowledge": knowledge})
    }
}

impl Request {
    fn reviewers(&self) -> Ids {
        Ids::from([self.plan.blind, self.plan.operator])
    }

    fn review_status(&self) -> ReviewStatus {
        if !self.lost_roles.is_empty() {
            return ReviewStatus::Returned;
        }
        let seats = self.reviewers();
        let results = self.reviews.iter().map(|(&actor, result)| {
            (
                actor,
                match result.result.as_str() {
                    "return" => Review::Return,
                    "pass" => Review::Pass,
                    _ => Review::Abstain,
                },
            )
        });
        FrozenRoster::freeze(
            self.revision,
            Route::Explicit,
            seats.clone(),
            &seats,
            seats.clone(),
        )
        .ok()
        .and_then(|roster| roster.review(results).ok())
        .unwrap_or(ReviewStatus::Pending)
    }

    fn advice(&self, now: u64) -> Advice<String> {
        let plan = &self.plan;
        let Ok(roster) = FrozenRoster::freeze(
            self.revision,
            Route::Explicit,
            plan.voters.clone(),
            &plan.voters,
            plan.required.clone(),
        ) else {
            return Advice::Pending;
        };
        // 同一原件经不同转述返回只记一个支持。相反结论须先查清原件。
        let mut sources = BTreeMap::new();
        let mut opinions = Vec::new();
        // 必需席先计。重复引用不能把必需席的相反意见降成“无异议”。
        for actor in plan
            .required
            .iter()
            .chain(plan.voters.difference(&plan.required))
        {
            let Some(vote) = self.votes.get(actor) else {
                continue;
            };
            let opinion = match sources.insert(&vote.evidence, &vote.choice) {
                Some(previous) if previous != &vote.choice => return Advice::Disputed,
                Some(_) => Opinion::NoObjection,
                None => Opinion::Support(vote.choice.clone()),
            };
            opinions.push((*actor, opinion));
        }
        let closed = now >= plan.consult_until.unwrap_or(plan.deadline);
        Consultation::new(roster, plan.threshold)
            .tally(opinions, closed, false)
            .unwrap_or(Advice::Disputed)
    }

    fn gate(&self, now: u64, valid: &Ids) -> &'static str {
        if self.revoked {
            return "revoked";
        }
        if !self.plan.refs.is_subset(valid) {
            return "invalid";
        }
        if self.accepted.is_some() {
            return "accepted";
        }
        if now >= self.plan.deadline {
            return "expired";
        }
        match self.review_status() {
            ReviewStatus::Returned => "returned",
            ReviewStatus::Pending => "pending",
            ReviewStatus::Passed
                if self.children_done(0) && matches!(self.advice(now), Advice::Recommend(_)) =>
            {
                "passed"
            }
            ReviewStatus::Passed => "pending",
        }
    }

    fn view(&self, actor: u64, now: u64, valid: &Ids) -> Option<Value> {
        if actor == OWNER {
            let mut row = json!(self);
            row["gate"] = json!(self.gate(now, valid));
            row["advice"] = match self.advice(now) {
                _ if !self.plan.refs.is_subset(valid)
                    || self.revoked
                    || !self.lost_roles.is_empty() =>
                {
                    json!("invalid")
                }
                Advice::Pending => json!("pending"),
                Advice::Disputed => json!("disputed"),
                Advice::Recommend(choice) => json!(choice),
            };
            row["issues"] = json!(
                self.issues
                    .iter()
                    .filter(|issue| {
                        issue
                            .reports
                            .keys()
                            .any(|&id| self.branch(id).is_ok_and(|b| b.parent == 0))
                    })
                    .collect::<Vec<_>>()
            );
            return Some(row);
        }
        if self.revoked
            || self.accepted.is_some()
            || now >= self.plan.deadline
            || !self.plan.refs.is_subset(valid)
        {
            return None;
        }
        if self.reviewers().contains(&actor) {
            // 首轮自检前不交材料。始终隐藏其他参与人、发件人、讨论与票数。
            let clean = self.checks.get(&actor);
            let mut row = json!({"id": self.id, "revision": self.revision,
                "seat": if actor == self.plan.blind { "blind" } else { "operator" },
                "clean": clean, "deadline": self.plan.deadline});
            if clean == Some(&true) {
                row["question"] = json!(self.plan.question);
                row["candidate"] = json!(self.plan.candidate);
                row["supplement"] = json!(self.supplements.get(&actor));
                row["review"] = json!(self.reviews.get(&actor));
            }
            return Some(row);
        }
        if !self.plan.voters.contains(&actor) {
            return None;
        }
        let visible = |b: &Branch| {
            !b.revoked
                && now < b.deadline
                && (b.to == actor || self.branch(b.parent).is_ok_and(|p| p.to == actor))
        };
        let branches: Vec<_> = self.branches.iter().filter(|b| visible(b)).collect();
        let mut issues = Vec::new();
        for issue in &self.issues {
            let reports: BTreeMap<_, _> = issue
                .reports
                .iter()
                .filter(|(id, _)| self.branch(**id).is_ok_and(visible))
                .collect();
            if !reports.is_empty() {
                issues.push(
                    json!({"id":issue.id,"reports":reports,"options":issue.options,
                    "answer":issue.answer}),
                );
            }
        }
        Some(
            json!({"id":self.id,"revision":self.revision,"question":self.plan.question,
            "options":self.plan.options,"deadline":self.plan.deadline,
            "vote":self.votes.get(&actor), "branches":branches,"issues":issues}),
        )
    }

    fn branch(&self, id: u64) -> Result<&Branch, String> {
        self.branches
            .get(id.wrapping_sub(1) as usize)
            .filter(|b| b.id == id)
            .ok_or_else(|| "无此委托".to_owned())
    }

    fn children_done(&self, parent: u64) -> bool {
        self.branches
            .iter()
            .filter(|b| b.parent == parent && !b.revoked)
            .all(|b| b.reply.is_some())
    }

    fn delegate(&mut self, actor: u64, body: &Value, now: u64) -> Outcome {
        let parent = number(body, "parent")?;
        let to = number(body, "to")?;
        let deadline = number(body, "deadline")?;
        let budget = number(body, "budget")?;
        let options: Choices = field(body, "options")?;
        let plan = &self.plan;
        let (scope, until, limit, depth) = if parent == 0 {
            require(actor == OWNER, "只有主控可发起根委托")?;
            (&plan.options, plan.deadline, plan.budget, plan.depth)
        } else {
            let p = self.branch(parent)?;
            require(
                p.to == actor && !p.revoked && p.reply.is_none(),
                "不是可转授的当前受托人",
            )?;
            (&p.options, p.deadline, p.budget, p.depth)
        };
        require(
            plan.voters.contains(&to)
                && !options.is_empty()
                && options.is_subset(scope)
                && depth > 0
                && now < deadline
                && deadline <= until,
            "受托主体、选项、期限或层数越权",
        )?;
        let mut ancestor = parent;
        while ancestor != 0 {
            let upper = self.branch(ancestor)?;
            require(upper.to != to, "禁止循环委托")?;
            ancestor = upper.parent;
        }
        // 撤销不代表已退回预算。已分配的额度在本版一直计入。
        let available = self
            .branches
            .iter()
            .filter(|b| b.parent == parent)
            .fold(limit, |left, b| left.saturating_sub(b.budget));
        require(budget > 0 && budget <= available, "超出上级剩余预算")?;
        let id = self.branches.len() as u64 + 1;
        self.branches.push(Branch {
            id,
            parent,
            to,
            options,
            deadline,
            budget,
            depth: depth - 1,
            revoked: false,
            reply: None,
            late: Vec::new(),
        });
        Ok(json!({"branch":id}))
    }

    fn revoke(&mut self, actor: u64, id: u64) -> Outcome {
        if id == 0 {
            require(actor == OWNER, "只有主控可撤销原申请")?;
            self.revoked = true;
        } else {
            let parent = self.branch(id)?.parent;
            require(
                actor == OWNER || self.branch(parent).is_ok_and(|p| p.to == actor),
                "仅上级可撤销",
            )?;
            require(
                parent == 0 || self.branch(parent)?.reply.is_none(),
                "上级已汇总，须先处理上级分支",
            )?;
        }
        let mut stopped = Ids::from([id]);
        for branch in &mut self.branches {
            if branch.id == id || stopped.contains(&branch.parent) {
                branch.revoked = true;
                stopped.insert(branch.id);
            }
        }
        Ok(json!({"revoked":id}))
    }

    fn escalate(&mut self, actor: u64, body: &Value, now: u64) -> Outcome {
        let id = number(body, "branch")?;
        let branch = self.branch(id)?;
        require(
            actor == branch.to
                && !branch.revoked
                && now < branch.deadline
                && branch.reply.is_none(),
            "无有效委托",
        )?;
        let evidence = text(body, "evidence")?;
        let options = if body.get("issue").is_some() {
            let issue = number(body, "issue")?;
            let lower = self
                .issues
                .iter()
                .find(|i| i.id == issue)
                .ok_or("无此下级问题")?;
            require(
                lower.reports.keys().any(|&k| {
                    self.branch(k)
                        .is_ok_and(|b| b.parent == id && !b.revoked && now < b.deadline)
                }),
                "只能继续上报直属分支的问题",
            )?;
            lower.options.clone()
        } else {
            branch.options.clone()
        };
        // 根问题与修订已由 Request 固定，选项集合按值排序。转述、顺序和重试不改变键。
        let existing = self.issues.iter().position(|i| {
            i.options == options
                && i.reports
                    .keys()
                    .any(|&k| self.branch(k).is_ok_and(|b| !b.revoked && now < b.deadline))
        });
        let index = existing.unwrap_or(self.issues.len());
        if existing.is_none() {
            self.issues.push(Issue {
                id: index as u64 + 1,
                options,
                reports: BTreeMap::new(),
                answer: None,
            });
        }
        let issue = &mut self.issues[index];
        issue.reports.entry(id).or_insert(evidence);
        Ok(json!({"issue":issue.id,"answered":issue.answer.is_some()}))
    }

    fn answer(&mut self, body: &Value, now: u64) -> Outcome {
        let id = number(body, "issue")?;
        let index = self
            .issues
            .iter()
            .position(|i| i.id == id)
            .ok_or("无此问题")?;
        let issue = &self.issues[index];
        require(
            issue.answer.is_none()
                && issue.reports.keys().any(|&k| {
                    self.branch(k)
                        .is_ok_and(|b| b.parent == 0 && !b.revoked && now < b.deadline)
                }),
            "问题已答复、已失效或尚未逐级上交",
        )?;
        let answer = reply(body, &issue.options)?;
        self.issues[index].answer = Some(answer);
        Ok(json!({"issue":id, "answered":true}))
    }

    fn record_reply(&mut self, actor: u64, body: &Value, now: u64, valid: &Ids) -> Outcome {
        let id = number(body, "branch")?;
        let b = self.branch(id)?;
        require(actor == b.to, "不是受托人")?;
        let result = reply(body, &b.options)?;
        let late = b.revoked
            || now >= b.deadline
            || self.revoked
            || !self.lost_roles.is_empty()
            || self.accepted.is_some()
            || !self.plan.refs.is_subset(valid);
        if !late {
            require(self.children_done(id), "须先收齐下级回件")?;
            require(
                self.issues
                    .iter()
                    .filter(|i| i.reports.contains_key(&id))
                    .all(|i| i.answer.as_ref().is_some_and(|a| a.choice == result.choice)),
                "须按有效裁决交回",
            )?;
            require(
                b.reply.as_ref().is_none_or(|r| *r == result),
                "已有不同终局回件",
            )?;
        }
        let branch = &mut self.branches[id as usize - 1];
        if late {
            if !branch.late.contains(&result) {
                branch.late.push(result);
            }
        } else {
            branch.reply = Some(result);
        }
        Ok(json!({"branch":id, "late":late, "applied":!late}))
    }

    fn review(&mut self, actor: u64, body: &Value) -> Outcome {
        require(
            self.checks.get(&actor) == Some(&true) && !self.reviews.contains_key(&actor),
            "须先独立自检，每席只收一次结论，缺证时等待补件",
        )?;
        let result = text(body, "result")?;
        let evidence = text(body, "evidence")?;
        require(
            matches!(result.as_str(), "pass" | "missing" | "return"),
            "未知复核结论",
        )?;
        if result == "pass" {
            require(
                !self.reviews.values().any(|v| v.evidence == evidence)
                    && !self.votes.values().any(|v| v.evidence == evidence),
                "不得将同一原件当作独立复核",
            )?;
        }
        self.reviews.insert(actor, Finding { result, evidence });
        Ok(json!({"revision": self.revision, "reviewer": actor}))
    }

    fn act(&mut self, op: &str, actor: u64, body: &Value, now: u64, valid: &Ids) -> Outcome {
        if op == "decision_reply" {
            return self.record_reply(actor, body, now, valid);
        }
        require(!self.revoked && self.accepted.is_none(), "申请已终结")?;
        if op == "decision_revoke" {
            return self.revoke(actor, number(body, "branch")?);
        }
        require(
            self.lost_roles.is_empty(),
            "原版岗位已失权，请核对名册并修订",
        )?;
        require(
            now < self.plan.deadline && self.plan.refs.is_subset(valid),
            "申请过期或依据失效",
        )?;
        match op {
            "decision_delegate" => self.delegate(actor, body, now),
            "decision_escalate" => self.escalate(actor, body, now),
            "decision_answer" if actor == OWNER => self.answer(body, now),
            "decision_vote" if self.plan.voters.contains(&actor) => {
                require(
                    self.plan.consult_until.is_none_or(|end| now < end),
                    "咨询已截止",
                )?;
                let vote = reply(body, &self.plan.options)?;
                require(
                    self.votes.get(&actor).is_none_or(|v| *v == vote)
                        && !self
                            .reviews
                            .values()
                            .any(|r| r.result == "pass" && r.evidence == vote.evidence),
                    "已投不同意见或证据与必需复核重复",
                )?;
                self.votes.insert(actor, vote);
                Ok(json!({"received":true}))
            }
            "decision_check" if self.reviewers().contains(&actor) => {
                require(!self.checks.contains_key(&actor), "本席已有自检记录")?;
                let clean = field::<bool>(body, "clean")?;
                self.checks.insert(actor, clean);
                Ok(json!({"clean": clean}))
            }
            "decision_review" if self.reviewers().contains(&actor) => self.review(actor, body),
            "decision_supplement" if actor == OWNER => {
                let reviewer = number(body, "reviewer")?;
                let request = self
                    .reviews
                    .get(&reviewer)
                    .filter(|r| r.result == "missing")
                    .ok_or("没有对应的待补件请求")?;
                let evidence = text(body, "evidence")?;
                self.supplements
                    .entry(reviewer)
                    .or_default()
                    .push(Supplement {
                        missing: request.evidence.clone(),
                        evidence,
                    });
                self.reviews.remove(&reviewer);
                Ok(json!({"revision":self.revision, "reviewer":reviewer}))
            }
            "decision_accept" if actor == OWNER => {
                require(
                    self.gate(now, valid) == "passed",
                    "缺少必需复核、仍有反例或待汇总",
                )?;
                self.accepted = Some(now);
                Ok(json!({"id":self.id, "revision":self.revision, "gate":"accepted"}))
            }
            _ => Err("无权办理或未知操作".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({"op":"decision_open","question":"选项核对","candidate":"原稿",
            "options":["甲","乙"],"voters":[2,2,3],"required":[2],"threshold":2,
            "blind":4,"operator":5,"deadline":100,"depth":3,"budget":4})
    }

    fn opened() -> Decisions {
        let mut state = Decisions::default();
        state.apply(1, &plan(), 10).unwrap();
        state
    }

    fn cmd(state: &mut Decisions, actor: u64, mut body: Value) -> Outcome {
        if body.get("id").is_none() {
            body["id"] = json!(1);
        }
        if body.get("revision").is_none() {
            body["revision"] = json!(1);
        }
        state.apply(actor, &body, 10)
    }

    fn current(s: &Decisions) -> Value {
        s.view(1, 10)["decisions"][0].clone()
    }

    fn delegate(parent: u64, to: u64, budget: u64) -> Value {
        json!({"op":"decision_delegate","parent":parent,"to":to,
            "deadline":80,"budget":budget,"options":["甲"]})
    }

    fn escalate(branch: u64) -> Value {
        json!({"op":"decision_escalate","branch":branch,"evidence":"需在界内裁决"})
    }

    fn response(branch: u64) -> Value {
        json!({"op":"decision_reply","branch":branch,"choice":"甲","evidence":"分项已核"})
    }

    #[test]
    fn branch_scope_budget_deadline_and_direct_parent_are_checked_before_rollup() {
        let mut s = opened();
        cmd(&mut s, 1, delegate(0, 2, 3)).unwrap();
        let mut child = delegate(1, 3, 2);
        child["options"] = json!(["乙"]);
        assert!(cmd(&mut s, 2, child.clone()).is_err());
        child["options"] = json!(["甲"]);
        child["deadline"] = json!(81);
        assert!(cmd(&mut s, 2, child).is_err());
        assert!(cmd(&mut s, 3, delegate(1, 3, 2)).is_err());
        assert!(cmd(&mut s, 1, delegate(0, 3, 2)).is_err());
        cmd(&mut s, 2, delegate(1, 3, 2)).unwrap();
        assert!(cmd(&mut s, 3, delegate(2, 2, 1)).is_err());
        assert!(cmd(&mut s, 2, response(1)).is_err());
        cmd(&mut s, 3, escalate(2)).unwrap();
        assert_eq!(current(&s)["issues"], json!([]));
        let answer = json!({"op":"decision_answer","issue":1,"choice":"甲","evidence":"已核"});
        assert!(cmd(&mut s, 1, answer.clone()).is_err());
        let mut up = escalate(1);
        up["issue"] = json!(1);
        cmd(&mut s, 2, up).unwrap();
        assert_eq!(cmd(&mut s, 2, escalate(1)).unwrap()["issue"], 1);
        assert_eq!(current(&s)["issues"].as_array().unwrap().len(), 1);
        assert!(cmd(&mut s, 2, answer.clone()).is_err());
        cmd(&mut s, 1, answer.clone()).unwrap();
        assert!(cmd(&mut s, 1, answer).is_err());
        cmd(&mut s, 3, response(2)).unwrap();
        cmd(&mut s, 2, response(1)).unwrap();
        assert_eq!(current(&s)["branches"][0]["reply"]["choice"], "甲");
        assert_eq!(current(&s)["votes"], json!({}));
    }

    #[test]
    fn revoked_parent_quarantines_descendants_and_old_answers_even_after_reload() {
        let mut s = opened();
        cmd(&mut s, 1, delegate(0, 2, 2)).unwrap();
        cmd(&mut s, 2, delegate(1, 3, 1)).unwrap();
        cmd(&mut s, 2, escalate(1)).unwrap();
        cmd(&mut s, 1, json!({"op":"decision_revoke","branch":1})).unwrap();
        let mut s: Decisions = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(cmd(&mut s, 3, response(2)).unwrap()["applied"], false);
        assert!(current(&s)["branches"][1]["reply"].is_null());
        assert_eq!(
            current(&s)["branches"][1]["late"].as_array().unwrap().len(),
            1
        );
        assert!(cmd(&mut s, 2, delegate(1, 3, 1)).is_err());
        cmd(&mut s, 1, delegate(0, 2, 1)).unwrap();
        assert_eq!(cmd(&mut s, 2, escalate(3)).unwrap()["issue"], 2);
        let mut answer = json!({"op":"decision_answer","issue":1,"choice":"甲","evidence":"确认"});
        assert!(cmd(&mut s, 1, answer.clone()).is_err());
        answer["issue"] = json!(2);
        cmd(&mut s, 1, answer).unwrap();
        assert!(current(&s)["issues"][0]["answer"].is_null());
    }

    fn vote(evidence: &str) -> Value {
        json!({"op":"decision_vote","choice":"甲","evidence":evidence})
    }

    fn check() -> Value {
        json!({"op":"decision_check","clean":true})
    }

    fn review(result: &str, evidence: &str) -> Value {
        json!({"op":"decision_review","result":result,"evidence":evidence})
    }

    #[test]
    fn repeated_actors_or_shared_originals_cannot_make_a_majority() {
        let mut s = opened();
        assert!(cmd(&mut s, 2, plan()).is_err());
        assert!(cmd(&mut s, 1, vote("甲")).is_err());
        let mut overlap = plan();
        overlap["operator"] = json!(4);
        assert!(cmd(&mut s, 1, overlap).is_err());
        cmd(&mut s, 2, vote("同一原件")).unwrap();
        cmd(&mut s, 2, vote("同一原件")).unwrap();
        assert!(cmd(&mut s, 2, vote("另一窗口")).is_err());
        assert_eq!(current(&s)["advice"], "pending");
        cmd(&mut s, 3, vote("同一原件")).unwrap();
        assert_eq!(current(&s)["advice"], "disputed");
        assert!(cmd(&mut s, 4, review("pass", "盲审")).is_err());
        assert!(s.view(4, 10)["decisions"][0].get("candidate").is_none());
        cmd(&mut s, 4, json!({"op":"decision_check","clean":false})).unwrap();
        assert!(cmd(&mut s, 4, check()).is_err());
        assert_eq!(s.view(8, 10)["decisions"], json!([]));
    }

    #[test]
    fn mandatory_dissent_survives_duplicate_sources_and_consultation_cutoff() {
        let mut s = Decisions::default();
        let mut request = plan();
        request["voters"] = json!([2, 3, 8, 9, 10]);
        request["required"] = json!([9]);
        request["consult_until"] = json!(12);
        cmd(&mut s, 1, request).unwrap();
        let mut dissent = vote("相反意见的同一原件");
        dissent["choice"] = json!("乙");
        cmd(&mut s, 2, dissent.clone()).unwrap();
        cmd(&mut s, 3, vote("一")).unwrap();
        cmd(&mut s, 8, vote("二")).unwrap();
        cmd(&mut s, 9, dissent).unwrap();
        assert_eq!(current(&s)["advice"], "pending");
        assert_eq!(s.view(1, 12)["decisions"][0]["advice"], "disputed");
    }

    #[test]
    fn advice_never_passes_an_absent_operator_and_a_supplement_requires_recheck() {
        let mut s = opened();
        let accept = json!({"op":"decision_accept"});
        cmd(&mut s, 2, vote("来源二")).unwrap();
        cmd(&mut s, 3, vote("来源三")).unwrap();
        cmd(&mut s, 4, check()).unwrap();
        let packet = &s.view(4, 10)["decisions"][0];
        assert_eq!(packet["candidate"], "原稿");
        assert!(packet.get("votes").is_none());
        cmd(&mut s, 4, review("pass", "盲审记录")).unwrap();
        assert_eq!(current(&s)["advice"], "甲");
        assert_eq!(current(&s)["gate"], "pending");
        assert!(cmd(&mut s, 1, accept.clone()).is_err());
        cmd(&mut s, 5, check()).unwrap();
        cmd(&mut s, 5, review("missing", "缺回放")).unwrap();
        assert!(cmd(&mut s, 5, review("pass", "操作记录")).is_err());
        cmd(
            &mut s,
            1,
            json!({"op":"decision_supplement","reviewer":5,"evidence":"补回放"}),
        )
        .unwrap();
        assert_eq!(current(&s)["revision"], 1);
        assert_eq!(current(&s)["reviews"]["4"]["result"], "pass");
        assert!(cmd(&mut s, 1, accept.clone()).is_err());
        assert!(cmd(&mut s, 5, review("pass", "盲审记录")).is_err());
        cmd(&mut s, 5, review("pass", "操作记录")).unwrap();
        assert_eq!(current(&s)["gate"], "passed");
        assert!(cmd(&mut s, 5, accept.clone()).is_err());
        cmd(&mut s, 1, accept).unwrap();
        assert_eq!(current(&s)["gate"], "accepted");
    }

    #[test]
    fn a_return_needs_a_counterexample_and_new_candidate_starts_both_seats_afresh() {
        let mut s = opened();
        cmd(&mut s, 2, vote("来源二")).unwrap();
        cmd(&mut s, 3, vote("来源三")).unwrap();
        cmd(&mut s, 5, check()).unwrap();
        assert!(cmd(&mut s, 5, review("return", " ")).is_err());
        cmd(&mut s, 5, review("return", "重开后丢回件")).unwrap();
        assert_eq!(current(&s)["gate"], "returned");
        assert!(cmd(&mut s, 1, json!({"op":"decision_accept"})).is_err());
        let mut revise = json!({"op":"decision_revise","candidate":"原稿","blind":6,"operator":7});
        assert!(cmd(&mut s, 1, revise.clone()).is_err());
        revise["candidate"] = json!("新稿");
        revise["operator"] = json!(4);
        assert!(cmd(&mut s, 1, revise.clone()).is_err());
        revise["operator"] = json!(7);
        cmd(&mut s, 1, revise).unwrap();
        assert!(cmd(&mut s, 5, review("pass", "旧稿")).is_err());
        let row = current(&s);
        assert_eq!(
            row["history"][0]["reviews"]["5"]["evidence"],
            "重开后丢回件"
        );
        assert_eq!(row["revision"], 2);
        assert_eq!(row["reviews"], json!({}));
        assert_eq!(row["gate"], "pending");
        assert_eq!(row["advice"], "pending");
    }

    fn note(layer: &str, refs: &[u64]) -> Value {
        json!({"op":"knowledge_add","layer":layer,"refs":refs,"scope":"线甲",
            "readers":[2,3,4,5],"summary":"核验后的来源","expires":80})
    }

    #[test]
    fn each_layer_invalidates_downstream_conclusions_but_preserves_other_lines() {
        for layer in ["project", "decision", "line", "task", "temporary"] {
            for cause in ["expired", "revised", "revoked"] {
                let mut s = Decisions::default();
                let mut source = note(layer, &[]);
                source["expires"] = json!(20);
                cmd(&mut s, 1, source.clone()).unwrap();
                cmd(&mut s, 1, note("line", &[1])).unwrap();
                cmd(&mut s, 1, note("task", &[2])).unwrap();
                let mut extra = note("project", &[]);
                extra["scope"] = json!("线乙");
                cmd(&mut s, 1, extra).unwrap();
                let mut request = plan();
                request["refs"] = json!([3]);
                cmd(&mut s, 1, request).unwrap();
                assert_eq!(s.view(4, 10)["knowledge"].as_array().unwrap().len(), 1);
                assert_eq!(s.view(2, 10)["knowledge"].as_array().unwrap().len(), 4);
                if cause == "revised" {
                    source["op"] = json!("knowledge_replace");
                    source["evidence"] = json!("修订来源");
                    source["expires"] = json!(80);
                    cmd(&mut s, 1, source).unwrap();
                } else if cause == "revoked" {
                    cmd(&mut s, 1, json!({"op":"knowledge_revoke"})).unwrap();
                }
                let at = if cause == "expired" { 20 } else { 10 };
                let root = s.view(1, at);
                for i in 0..3 {
                    assert_eq!(root["knowledge"][i]["valid"], false);
                }
                assert_eq!(root["knowledge"][3]["valid"], true);
                assert_eq!(root["decisions"][0]["gate"], "invalid");
                assert_eq!(s.view(2, at)["decisions"], json!([]));
                assert!(
                    s.apply(
                        2,
                        &json!({"op":"decision_vote","id":1,"revision":1,
                    "choice":"甲","evidence":"过期取件"}),
                        at
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn restored_material_requires_fresh_evidence_and_cannot_expand_readership_or_scope() {
        let mut s = Decisions::default();
        assert!(cmd(&mut s, 2, note("project", &[])).is_err());
        cmd(&mut s, 1, note("project", &[])).unwrap();
        let mut derived = note("line", &[1]);
        derived["scope"] = json!("其他线");
        assert!(cmd(&mut s, 1, derived.clone()).is_err());
        derived["scope"] = json!("线甲");
        derived["readers"] = json!([7]);
        assert!(cmd(&mut s, 1, derived).is_err());
        cmd(&mut s, 1, note("line", &[1])).unwrap();
        cmd(&mut s, 1, json!({"op":"knowledge_revoke"})).unwrap();
        let mut replace = note("project", &[]);
        replace["op"] = json!("knowledge_replace");
        assert!(cmd(&mut s, 1, replace.clone()).is_err());
        replace["evidence"] = json!("新原件对照");
        cmd(&mut s, 1, replace.clone()).unwrap();
        replace["id"] = json!(2);
        replace["layer"] = json!("line");
        assert!(cmd(&mut s, 1, replace.clone()).is_err());
        replace["refs"] = json!([3]);
        cmd(&mut s, 1, replace).unwrap();
        assert_eq!(s.view(1, 10)["knowledge"][1]["valid"], false);
        assert_eq!(s.view(1, 10)["knowledge"][3]["valid"], true);
        assert_eq!(s.view(7, 10)["knowledge"], json!([]));
    }
}
