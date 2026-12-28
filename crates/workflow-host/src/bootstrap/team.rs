//! 工单视图来自真单；协作人只能读取按席裁剪的收件和决定。
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use workflow_application::team::{Clause, coverage, decisions::Decisions, inbox::Inbox};
mod delivery;
pub(in crate::bootstrap) mod filter;
pub(in crate::bootstrap) mod receipt_query;
mod registry;
mod relations;
pub(in crate::bootstrap) mod retrieval;
mod saved_views;
pub(super) use registry::{Reviewer, reviewer};
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(super) struct Plan {
    pub version: u64,
    pub held: bool,
    pub cancelled: bool,
    iteration: u64,
    lane: String,
    moves: Vec<Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brief: String,
}
impl Default for Plan {
    fn default() -> Self {
        Self {
            version: 1,
            held: false,
            cancelled: false,
            iteration: 1,
            lane: "工程".into(),
            moves: vec![],
            brief: String::new(),
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub(super) struct Board {
    links: Vec<Value>,
    closed: BTreeSet<u64>,
}
fn column(j: &Job) -> &str {
    match j.state.as_str() {
        "queued" if j.plan.cancelled => "cancelled",
        "queued" if j.plan.held => "hold",
        "queued" if j.phase == "work" => "todo",
        "queued" | "reviewing" => "review",
        "running" => "active",
        "acceptance" => "acceptance",
        "done" => "done",
        _ => "hold",
    }
}
fn goal(s: &Office, group: u64) -> Value {
    let jobs: Vec<_> = s.items.iter().filter(|j| j.group == group).collect();
    let expected: BTreeSet<_> = jobs.iter().map(|p| p.id).collect();
    let clauses: Vec<_> = jobs
        .iter()
        .map(|j| Clause {
            id: j.id,
            cancelled: j.plan.cancelled,
            valid_signed: j.state == "done" && j.binding.is_some() && !j.candidate.is_empty(),
        })
        .collect();
    // 旧目标沿用宿主签收口径，不对工作树、发布等外部事实作判断。
    let integrated = !jobs.is_empty() && jobs.iter().all(|j| j.state == "done");
    let (missing, closable) = coverage(&expected, &clauses, integrated);
    let covered: Vec<_> = expected.difference(&missing).collect();
    json!({"group":group,"expected":expected,"covered":covered,"missing":missing,
        "integrated":integrated,"closable":closable,"closed":s.board.closed.contains(&group)})
}
fn project(tx: &dyn Tx, s: &Office, design: &Value) -> Result<Value, Error> {
    let cards: Vec<_> = s
        .items
        .iter()
        .map(|j| {
            json!({"id":j.id,"version":j.plan.version,
        "column":column(j),"group":j.group,"clause":j.id,"iteration":j.plan.iteration,
        "lane":j.plan.lane,"carried":j.plan.iteration>1,"cancelled":j.plan.cancelled,
        "depends":if j.id==j.group{vec![]}else{vec![j.id-1]},"moves":j.plan.moves})
        })
        .collect();
    let goals: Vec<_> = s
        .items
        .iter()
        .filter(|p| p.id == p.group)
        .map(|j| goal(s, j.group))
        .collect();
    let mut board = json!({"cards":cards,"goals":goals,"links":s.board.links});
    delivery::decorate(tx, s, design, &mut board)?;
    Ok(board)
}
pub(super) fn board_view(tx: &dyn Tx, s: &Office) -> Result<Value, Error> {
    project(tx, s, &design::view(tx, s)?)
}
fn close(tx: &dyn Tx, s: &mut Office, b: &Value) -> Result<R<Value>, Error> {
    let Ok(group) = positive(b, "group") else {
        return Ok(Err("请核对目标编号".into()));
    };
    // Recompute the same coverage seen on the board inside the write transaction.
    let mut view = board_view(tx, s)?;
    let Some(goal) = view["goals"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|g| g["group"] == group && g["closable"] == true && g["conflict"] != true)
    else {
        return Ok(Err("目标仍有缺口或证据无效".into()));
    };
    if !s.board.closed.insert(group) {
        return Ok(Err("目标已关闭".into()));
    }
    goal["closed"] = json!(true);
    Ok(Ok(goal.take()))
}
fn positive(v: &Value, k: &str) -> R<u64> {
    v[k].as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("缺少正整数 {k}"))
}
fn short(v: &Value, k: &str) -> R<String> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 500)
        .map(str::to_string)
        .ok_or_else(|| format!("请填写 {k}，不超过 500 字"))
}
fn board(s: &mut Office, b: &Value) -> R<Value> {
    let ordered = s.has_order();
    let op = short(b, "op")?;
    match op.as_str() {
        "link" => {
            let from = positive(b, "from")?;
            let to = positive(b, "to")?;
            let reason = short(b, "reason")?;
            let kind = short(b, "kind")?;
            if from == to
                || ![from, to]
                    .iter()
                    .all(|id| s.items.iter().any(|p| p.id == *id))
                || !matches!(kind.as_str(), "related" | "regression" | "duplicate")
            {
                return Err("工单关系无效".into());
            }
            if s.board.links.iter().any(|v| {
                v["correction"] == ""
                    && v["kind"] == kind
                    && ((v["from"] == from && v["to"] == to)
                        || (v["from"] == to && v["to"] == from))
            }) {
                return Err("关联已存在".into());
            }
            let id = s.board.links.len() + 1;
            s.board.links.push(
                json!({"id":id,"from":from,"to":to,"kind":kind,"reason":reason,"correction":""}),
            );
            Ok(json!({"id":id}))
        }
        "correct" => {
            let id = positive(b, "link")?;
            let l = s
                .board
                .links
                .iter_mut()
                .find(|v| v["id"] == id && v["correction"] == "")
                .ok_or("无可纠正的关联")?;
            l["correction"] = json!(short(b, "reason")?);
            Ok(l.clone())
        }
        _ => {
            let id = positive(b, "id")?;
            let j = s
                .items
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or("找不到原单")?;
            if positive(b, "version")? != j.plan.version {
                return Err(format!("行版本冲突，当前版本 {}", j.plan.version));
            }
            if j.task != 0 || j.state != "queued" {
                return Err("已领取的原单须沿复核和签收路径办理".into());
            }
            let prev = column(j).to_owned();
            // A brief defines the text deliverable, not the goal or a permission.
            // Only an unclaimed, held item can bind it, and only once.
            if let Some(value) = b.get("brief") {
                let brief = value.as_str().ok_or("候选说明必须为文本")?.trim();
                if !brief.is_empty() {
                    if !ordered
                        || op != "move"
                        || b["column"] != "todo"
                        || !j.plan.held
                        || j.plan.cancelled
                        || j.attempt != 0
                        || j.run != 0
                        || !j.plan.brief.is_empty()
                        || brief.chars().count() > 2200
                        || brief.contains('\0')
                    {
                        return Err("只能在新排程中首次恢复未领取的挂起单时，绑定一次候选说明（最多 2200 字）".into());
                    }
                    j.plan.brief = brief.into();
                }
            }
            match op.as_str() {
                "cancel" if !j.plan.cancelled => {
                    j.plan.cancelled = true;
                    j.plan.held = false;
                }
                "restore" if j.plan.cancelled => {
                    j.plan.cancelled = false;
                    j.plan.held = true;
                }
                "move" if !j.plan.cancelled => match b["column"].as_str() {
                    Some("hold") if !j.plan.held => j.plan.held = true,
                    Some("todo") if j.plan.held => j.plan.held = false,
                    _ => return Err("只能暂挂或恢复未领取项。执行与验收由原单办理".into()),
                },
                "carry" if !j.plan.cancelled => {
                    let it = positive(b, "iteration")?;
                    if it <= j.plan.iteration {
                        return Err("仅可带到后续迭代".into());
                    }
                    j.plan.iteration = it;
                }
                "lane" if !j.plan.cancelled => j.plan.lane = short(b, "lane")?,
                _ => return Err("操作与当前阶段不符".into()),
            }
            j.plan.version += 1;
            j.updated = now();
            let col = column(j).to_string();
            j.owner = if j.plan.cancelled {
                "已取消 · 目标仍有缺口"
            } else if j.plan.held {
                "暂停领取"
            } else {
                "等待条件满足"
            }
            .into();
            let record = json!({"op":op,"from":prev,"column":col,"iteration":j.plan.iteration,"version":j.plan.version,"time":j.updated});
            j.plan.moves.push(record.clone());
            Ok(record)
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Team {
    #[serde(default)]
    routes: workflow_application::routes::Routes,
    inbox: Inbox,
    decisions: Decisions,
}
impl Team {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let Some(bytes) = tx.get("team", "v1")? else {
            return Ok(Self::default());
        };
        let mut team: Self = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
        // 旧库可能有未登记岗位的决定。查询只投影，写入随原事务一起核对。
        team.decisions.recheck_roster(&team.inbox, now());
        Ok(team)
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        tx.put(
            "team",
            "v1",
            serde_json::to_vec(self).map_err(|_| Error::InvalidData)?,
        )
    }
    fn apply_inbox(
        &mut self,
        tx: &mut dyn Tx,
        actor: u64,
        body: &Value,
    ) -> Result<R<Value>, Error> {
        let at = now();
        let role = body["role"].as_u64().unwrap_or_default();
        let prior = self.inbox.groups(role).cloned();
        let reply = self.inbox.apply(actor, body, at);
        if reply.is_ok() && body["op"] == "inbox_role" {
            let current = self.inbox.groups(role).ok_or(Error::InvalidData)?;
            let lost = prior.is_some_and(|old| !old.is_subset(current));
            if !self.inbox.active(role) || lost {
                let reason = if self.inbox.active(role) {
                    "岗位离组"
                } else {
                    "岗位停用"
                };
                registry::membership_loss(tx, role, reason)?;
                self.decisions.lose_role(role, at);
            }
            self.decisions.recheck_roster(&self.inbox, at);
        }
        Ok(reply)
    }
    fn view(&self, s: &Office, actor: u64) -> Value {
        let time = now();
        json!({"version":s.revision,"actor":actor,"inbox":self.inbox.view(actor,time),
            "decisions":self.decisions.view(actor,time)})
    }
}
pub(super) fn decisions(tx: &dyn Tx) -> Result<Value, Error> {
    Ok(Team::load(tx)?.decisions.view(1, now()))
}

// Join only authenticated registration metadata. Titles and tags grant no rank.
// This projection includes completed tickets but never invents a last effective rank.
fn attach_advice(v: &mut Value) -> Result<(), Error> {
    let mut hints = serde_json::Map::new();
    for plan in v["portfolio"]["rows"]
        .as_array()
        .ok_or(Error::InvalidData)?
    {
        let Some(items) = plan["registration"]["items"].as_array() else {
            continue;
        };
        for item in items {
            if !matches!(item["status"].as_str(), Some("linked" | "ready"))
                || item["turn"].as_u64().is_none()
            {
                continue;
            }
            let job = item["id"].as_u64().ok_or(Error::InvalidData)?.to_string();
            if hints.insert(job, item["suggested"].clone()).is_some() {
                return Err(Error::InvalidData);
            }
        }
    }
    for row in v["resource_center"]["queue"]
        .as_array_mut()
        .ok_or(Error::InvalidData)?
    {
        let id = row["job"].as_u64().ok_or(Error::InvalidData)?.to_string();
        row["suggested"] = hints.get(&id).cloned().unwrap_or(Value::Null);
    }
    v["resource_center"]["suggestions"] = Value::Object(hints);
    Ok(())
}

pub(super) fn view(db: &SqliteLedger, s: &Office, epoch: &str, cfg: &Config) -> R<Value> {
    db.transact(|tx| {
        let team=Team::load(tx)?;
        let mut v=team.view(s,1);
        v["repair_verifiers"]=json!(registry::available(tx, &team.inbox, epoch)?);
        v["planning"]=planning::view(tx,s,epoch);
        v["escalations"]=escalation::view(tx)?;
        v["design"]=design::view(tx,s)?;
        v["board"]=project(tx,s,&v["design"])?;
        v["validation_gates"]=validation::gates(tx,s)?;
        v["integration"]=batches::view(tx,s)?;
          v["sprint"]=sprint::view(tx,s,&v["board"])?;
        v["portfolio"]=portfolio::view(tx,s,&v["board"],&v["design"],&cfg.mode)?;
        v["resource_center"]=resource_center::view(tx,s,epoch)?;
        attach_advice(&mut v)?;
        v["command_center"]=command_center::project(tx,s,epoch,&v["resource_center"], (&v["board"], &v["integration"]))?;
        let head=v["resource_center"]["queue"].as_array().into_iter().flatten()
            .find(|row|row["selected"]==true).and_then(|row|row["group"].as_u64());
        v["gateway"]=json!({"epoch":epoch,"codex":s.native.view(epoch,s.paused,head),
            "codex_binding_sha256":cfg.codex_digest,
            "routes":team.routes.view_at(now(),epoch,s.paused),
            "surfaces":[
                {"name":"DeepSeek Harness","status":if cfg.mode=="selfhost"{"单工单显式核准"}else{"隔离模拟"},"detail":"deepseek-v4-pro 单次制作 · Codex 自检及独验 · 无自动重发"},
                {"name":"Codex CLI","status":if cfg.mode=="selfhost"{"固定入口"}else{"试验环境"},"detail":format!("受限新进程 · 独验按原号接续 · 绑定摘要 {}",cfg.codex_digest.chars().take(12).collect::<String>())},
                {"name":"MCP stdio","status":"仅按岗摘要","detail":"2025-06-18 · workflow_summary · 不派发"},
                {"name":"Claude Code","status":"未启用","detail":"本轮无外发，未验证真实入口"},
                {"name":"Antigravity","status":"未启用","detail":"仅本机绑定岗位"}
            ]});
        Ok(v)
    })
        .map_err(err)
}
#[derive(Default, Clone)]
pub(super) struct Seats(BTreeMap<u64, String>, BTreeSet<u64>);
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeatChange {
    actor: u64,
    op: String,
    guard: Option<u64>,
}
impl Seats {
    pub fn change(
        &mut self,
        bytes: &[u8],
        link: &mut antigravity::Link,
        db: &SqliteLedger,
        home: &Path,
        cfg: &Config,
        epoch: &str,
    ) -> R<Value> {
        let cmd: SeatChange = serde_json::from_slice(bytes).map_err(err)?;
        if cmd.actor == antigravity::ACTOR {
            let enable = match cmd.op.as_str() {
                "ag_enable" => true,
                "ag_disable" => false,
                _ => return Err("保留席位，请使用 Antigravity 接入管理".into()),
            };
            if enable
                && !db
                    .transact(|tx| Ok(Team::load(tx)?.inbox.active(cmd.actor)))
                    .map_err(err)?
            {
                return Err("请先登记并启用收件岗位 40004".into());
            }
            return link.change(home, cfg, enable, cmd.guard);
        }
        // The Web writer serializes seat changes and role requests. Never
        // expose a replacement key before its invalidations have committed.
        let mut next = self.clone();
        let reply = if cmd.op == "observe_health" {
            filter::strict(bytes)?;
            if cfg.mode != "pilot"
                || !serde_json::from_slice::<Value>(bytes).is_ok_and(|value| value.is_object())
                || cmd.guard.is_none()
            {
                return Err("仅可在 Pilot 按原故障号开立健康观察".into());
            }
            // Reuse ordinary read-only key issuance. The guarded scope is committed
            // separately below, before the Web process makes this key usable.
            let observe = json!({"op":"observe","actor":cmd.actor});
            next.issue(&serde_json::to_vec(&observe).map_err(err)?)?
        } else {
            next.issue(bytes)?
        };
        db.transact(|tx| registry::update(tx, &cmd, epoch, self.0.contains_key(&cmd.actor)))
            .map_err(err)?;
        *self = next;
        Ok(reply)
    }
    pub fn issue(&mut self, bytes: &[u8]) -> R<Value> {
        let cmd: SeatChange = serde_json::from_slice(bytes).map_err(err)?;
        if !registry::is_independent_actor(cmd.actor) || cmd.guard.is_some() {
            return Err("仅可发放独立岗位".into());
        }
        match cmd.op.as_str() {
            "issue" | "observe" => {
                let key = secret()?;
                if cmd.op == "observe" {
                    self.1.insert(cmd.actor);
                } else {
                    self.1.remove(&cmd.actor);
                }
                self.0
                    .insert(cmd.actor, format!("{:x}", Sha256::digest(key.as_bytes())));
                Ok(json!({"ok":true,"seat":key}))
            }
            "revoke" => {
                self.0.remove(&cmd.actor);
                self.1.remove(&cmd.actor);
                Ok(json!({"ok":true}))
            }
            _ => Err("未知岗位操作".into()),
        }
    }
    pub fn read_only(&self, actor: u64) -> bool {
        self.1.contains(&actor)
    }
    pub fn identity(&self, hash: &Option<String>) -> Option<u64> {
        hash.as_ref().map_or(Some(1), |h| {
            self.0
                .iter()
                .find_map(|(actor, v)| (v == h).then_some(*actor))
        })
    }
}
#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Call {
    area: String,
    request: String,
    expected: u64,
    body: Value,
}
pub(super) fn controller_digest(bytes: &[u8]) -> R<String> {
    serde_json::from_slice::<Call>(bytes).map_err(err)?.digest()
}

impl Call {
    fn validate_command(&self) -> R<()> {
        if self.request.len() != 36
            || !self
                .request
                .bytes()
                .all(|b| b == b'-' || b.is_ascii_hexdigit())
            || !self.body.is_object()
            || self.body["op"]
                .as_str()
                .is_none_or(|op| op.trim() != op || op.is_empty())
        {
            return Err("协作请求格式无效".into());
        }
        Ok(())
    }

    fn digest(&self) -> R<String> {
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).map_err(err)?)
        ))
    }
}

#[cfg(test)]
fn command(db: &SqliteLedger, actor: u64, bytes: &[u8]) -> R<Value> {
    handle(db, actor, bytes, "test", true, false, None)
}
pub(super) fn execute(
    db: &SqliteLedger,
    actor: u64,
    bytes: &[u8],
    epoch: &str,
    cfg: &Config,
    read_only: bool,
    home: &Path,
) -> R<Value> {
    handle(
        db,
        actor,
        bytes,
        epoch,
        cfg.mode == "pilot",
        read_only,
        Some(validation::Site { home, cfg }),
    )
}
fn handle(
    db: &SqliteLedger,
    actor: u64,
    bytes: &[u8],
    epoch: &str,
    pilot: bool,
    read_only: bool,
    site: Option<validation::Site<'_>>,
) -> R<Value> {
    let cmd: Call = serde_json::from_slice(bytes).map_err(|error| {
        if actor != 1
            && serde_json::from_slice::<Value>(bytes)
                .is_ok_and(|value| value["area"] == "receipt_query")
        {
            receipt_query::REPAIR_DENIED.into()
        } else {
            err(error)
        }
    })?;
    if matches!(
        cmd.area.as_str(),
        "filter" | "relations" | "waits" | "retrieval_query"
    ) {
        filter::strict(bytes)?;
        let envelope: Value = serde_json::from_slice(bytes).map_err(err)?;
        if envelope.as_object().is_none_or(|fields| fields.len() != 2) || !cmd.body.is_object() {
            return Err("查询只接受类型和查询条件".into());
        }
        let query = match cmd.area.as_str() {
            "relations" => relations::query::<false>,
            "waits" => relations::query::<true>,
            "retrieval_query" => retrieval::query,
            _ => filter::query,
        };
        return db
            .transact(|tx| query(tx, actor, epoch, pilot, read_only, &cmd.body))
            .map_err(err)?;
    }
    if cmd.area == "summary" {
        if actor == 1 || !cmd.request.is_empty() || cmd.expected != 0 {
            return Err("请用岗位身份查询".into());
        }
        return db
            .transact(|tx| {
                let s = Office::get(tx)?;
                let t = Team::load(tx)?;
                let time = now();
                let inbox = t.inbox.view(actor, time);
                let pending = inbox["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|m| {
                        m["expired"] == false
                            && m["recipients"].as_array().is_some_and(|r| {
                                r.iter()
                                    .any(|v| v["eligible"] == true && v["taken"] == false)
                            })
                    })
                    .count();
                let mut summary = gateway::summary(actor, &cmd.body, s.revision, s.paused, pending);
                if actor == antigravity::ACTOR
                    && let Ok(safe) = &mut summary
                {
                    let scoped = t.decisions.view(actor, time);
                    if !t.inbox.active(actor)
                        || !inbox["messages"].is_array()
                        || !scoped["decisions"].is_array()
                        || !scoped["knowledge"].is_array()
                    {
                        return Ok(Err("请核对本岗启用状态和接口".into()));
                    }
                    safe["interfaces"] =
                        json!(["inbox", "decisions", "knowledge", "receipt", "action"]);
                }
                Ok(summary)
            })
            .map_err(err)?;
    }
    if cmd.area == "health_query" {
        filter::strict(bytes)?;
        let envelope: Value = serde_json::from_slice(bytes).map_err(err)?;
        let id = cmd
            .body
            .as_object()
            .filter(|body| body.len() == 1)
            .and_then(|body| body.get("id"))
            .and_then(Value::as_u64)
            .filter(|&id| id != 0);
        if !pilot
            || !read_only
            || !registry::is_independent_actor(actor)
            || envelope.as_object().is_none_or(|fields| fields.len() != 2)
        {
            return Err("健康观察凭据或范围无效".into());
        }
        let id = id.ok_or("健康观察凭据或范围无效")?;
        return db
            .transact(|tx| registry::health_projection(tx, actor, epoch, id))
            .map_err(err)?
            .ok_or_else(|| "健康观察凭据或范围无效".into());
    }
    if cmd.area == "receipt_query" && actor != 1 {
        return receipt_query::query_repair(db, actor, bytes, epoch, pilot && !read_only);
    }
    if read_only {
        return Err("该凭据仅限收件计数".into());
    }
    if cmd.area == "integration_query" {
        if actor != 1 || !pilot {
            return Err("仅 Pilot 主控可查询集成修订清单".into());
        }
        return batches::repair_plan(db, bytes);
    }
    if cmd.area == "defect_query" {
        if actor != 1 {
            return Err("非主控岗位".into());
        }
        return db.transact(|tx| defects::query(tx, bytes)).map_err(err)?;
    }
    if cmd.area == "proposal_query" {
        if actor != 1 {
            return Err("非主控岗位".into());
        }
        let site = site.ok_or("本机运行身份不可用")?;
        return db
            .transact(|tx| validation::proposal::query(tx, site, bytes))
            .map_err(err)?;
    }
    if cmd.area == "validation_query" {
        if actor != 1 {
            return Err("非主控岗位".into());
        }
        let site = site.ok_or("本机运行身份不可用")?;
        return db
            .transact(|tx| validation::query(tx, site, bytes))
            .map_err(err)?;
    }
    if cmd.area == "workflow_query" {
        if actor != 1 {
            return Err("非主控岗位".into());
        }
        return db
            .transact(|tx| workflow::query(tx, epoch, bytes))
            .map_err(err)?;
    }
    if cmd.area == "view_query" {
        return db
            .transact(|tx| saved_views::query(tx, actor, epoch, pilot, bytes))
            .map_err(err)?;
    }
    if cmd.area == "receipt_query" {
        return receipt_query::query(db, actor, bytes);
    }
    if cmd.area == "receipt" {
        if actor == 1
            || cmd.expected != 0
            || !cmd.body.is_null()
            || cmd.request.len() != 36
            || !cmd
                .request
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Err("仅可按本岗原请求号核对回执".into());
        }
        return db.transact(|tx| {
            if actor == antigravity::ACTOR && !Team::load(tx)?.inbox.active(actor) {
                return Ok(Err("请核对本岗启用状态".into()));
            }
            let rec = tx.get("team_receipts", &format!("{actor}-{}", cmd.request))?;
            let accepted = if let Some(raw) = rec {
                let (_, answer): (String, R<Value>) = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
                Some(answer.is_ok())
            } else { None };
            Ok(Ok(json!({"actor":actor,"request":cmd.request,"found":accepted.is_some(),"accepted":accepted})))
        }).map_err(err)?;
    }
    if cmd.area == "view" {
        return db
            .transact(|tx| {
                let t = Team::load(tx)?;
                if actor == antigravity::ACTOR && !t.inbox.active(actor) {
                    return Ok(Err("请核对本岗启用状态".into()));
                }
                let s = Office::get(tx)?;
                let mut data = t.view(&s, actor);
                if actor == 1 {
                    data["board"] = board_view(tx, &s)?;
                }
                let jobs = resource_center::assigned(tx, actor, epoch)?;
                if !jobs.is_empty() {
                    data["repair_checks"] = json!(jobs);
                }
                if pilot && registry::is_independent_actor(actor) {
                    let assignments = resource_center::repair_assignments(tx, &s, actor, epoch)?;
                    if !assignments.is_empty() {
                        data["repair_assignments"] = json!(assignments);
                    }
                }
                Ok(Ok(data))
            })
            .map_err(err)?;
    }
    cmd.validate_command()?;
    let repair_op = (cmd.area == "resource_center")
        .then(|| cmd.body["op"].as_str())
        .flatten();
    let submit_repair = repair_op == Some("submit_repair");
    if submit_repair || matches!(repair_op, Some("delegate_repair" | "withdraw_repair")) {
        filter::strict(bytes)?;
        if !serde_json::from_slice::<Value>(bytes).is_ok_and(|value| value.is_object()) {
            return Err("修订协作请求必须为对象".into());
        }
        if !pilot {
            return Err("修订委派仅可在 Pilot 使用".into());
        }
        if (submit_repair && !registry::is_independent_actor(actor))
            || (!submit_repair && actor != 1)
        {
            return Err("当前岗位无权使用修订委派操作".into());
        }
    }
    if actor != 1
        && !submit_repair
        && repair_op != Some("verify_repair")
        && matches!(
            cmd.area.as_str(),
            "board"
                | "planning"
                | "gateway"
                | "routes"
                | "portfolio"
                | "design"
                | "workflow"
                | "validation"
                | "proposal"
                | "integration"
                | "sprint"
                | "defects"
                | "retrieval"
                | "escalations"
                | "command_center"
                | "resource_center"
        )
    {
        return Err("非主控岗位".into());
    }
    let delivery = cmd.area == "board"
        && cmd.body["op"]
            .as_str()
            .is_some_and(|op| op.starts_with("delivery_"));
    let decomposition =
        cmd.area == "escalations" && matches!(cmd.body["op"].as_str(), Some("plan" | "decompose"));
    let impact = cmd.area == "escalations"
        && matches!(
            cmd.body["op"].as_str(),
            Some("impact" | "check_parts" | "verify")
        );
    let check_parent = cmd.area == "escalations" && cmd.body["op"] == "check_parent";
    if delivery {
        delivery::check_call(bytes)?;
    } else if cmd.area == "planning" {
        planning::check_call(bytes)?;
    } else if cmd.area == "design" {
        design::check_call(bytes)?;
    } else if cmd.area == "portfolio" && cmd.body["op"] == "align" {
        portfolio::check_alignment(bytes)?;
    } else if cmd.area == "portfolio"
        && matches!(
            cmd.body["op"].as_str(),
            Some("trace" | "trace_batch" | "untrace")
        )
    {
        portfolio::trace::check_call(bytes)?;
    } else if cmd.area == "gateway" {
        gateway::check_call(bytes)?;
    } else if cmd.area == "command_center" {
        command_center::check_call(bytes)?;
    } else if cmd.area == "resource_center" {
        resource_center::check_call(bytes)?;
    } else if cmd.area == "saved_views" {
        saved_views::check_call(bytes)?;
    } else if cmd.area == "workflow" {
        workflow::check_call(bytes)?;
    } else if cmd.area == "validation" {
        validation::check_call(bytes)?;
    } else if cmd.area == "integration" {
        batches::check_call(bytes, &cmd.body, pilot)?;
    } else if cmd.area == "proposal" {
        validation::proposal::check_call(bytes)?;
    } else if cmd.area == "sprint" {
        sprint::check_call(bytes)?;
    } else if cmd.area == "defects" {
        defects::check_call(bytes)?;
    } else if cmd.area == "retrieval" {
        retrieval::check_call(bytes)?;
    } else if cmd.area == "escalations" {
        if check_parent {
            escalation::parent::check_call(bytes)?;
        } else if impact {
            escalation::impact::check_call(bytes)?;
        } else if decomposition {
            escalation::plan::check_call(bytes)?;
        } else {
            escalation::decision::check_call(bytes)?;
        }
    }
    let key = format!("{actor}-{}", cmd.request);
    let digest = cmd.digest()?;
    db.transact(|tx| {
        let mut t = Team::load(tx)?;
        if actor == antigravity::ACTOR && !t.inbox.active(actor) {
            return Ok(Err("请核对本岗启用状态".into()));
        }
        let submit_binding = if submit_repair {
            registry::reviewer(tx, actor, epoch)?.binding()
        } else {
            None
        };
        if submit_repair && submit_binding.is_none() {
            return Ok(Err("请核对当前执行岗登记与凭据".into()));
        }
        if let Some(data) = tx.get("team_receipts", &key)? {
            let (prior, reply): (String, R<Value>) =
                serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
            if prior != digest {
                return Ok(Err("请求号冲突".into()));
            }
            // 成功重放仅确认原操作，不重发可能已撤权的正文。
            return Ok(reply.map(|_| json!({"replay":true})));
        }
        let repair_binding =
            if pilot && repair_op == Some("verify_repair") && registry::is_independent_actor(actor)
            {
                registry::reviewer(tx, actor, epoch)?.binding()
            } else {
                submit_binding
            };
        let mut s = Office::get(tx)?;
        let reply = if cmd.expected != s.revision {
            Err(format!("版本冲突，当前版本 {}，请核对最新状态", s.revision))
        } else if s.paused
            && matches!(
                cmd.body["op"].as_str(),
                Some(
                    "inbox_send"
                        | "inbox_take"
                        | "inbox_claim"
                        | "inbox_start"
                        | "inbox_reopen"
                        | "decision_delegate"
                )
            )
        {
            Err("派发已暂停，请先核对停令".into())
        } else {
            match cmd.area.as_str() {
                "planning" => planning::apply(tx, &mut s, &cmd.body, epoch)?,
                "saved_views" => saved_views::apply(tx, actor, epoch, pilot, &cmd.body)?,
                "workflow" => workflow::apply(tx, &mut s, epoch, &cmd.body)?,
                "integration" => batches::apply(tx, &mut s, &cmd.body)?,
                "proposal" => validation::proposal::apply(
                    tx,
                    &mut s,
                    site.ok_or(Error::MissingEvidence)?,
                    &cmd.body,
                )?,
                "validation" => {
                    validation::apply(tx, &mut s, site.ok_or(Error::MissingEvidence)?, &cmd.body)?
                }
                "sprint" => sprint::apply(tx, &s, &cmd.body, actor, &cmd.request)?,
                "defects" => defects::apply(tx, &s, &cmd.body, actor, &cmd.request)?,
                "retrieval" => retrieval::apply(tx, &s, &cmd.body, actor, epoch, &cmd.request)?,
                "escalations" if decomposition => {
                    escalation::plan::apply(tx, &mut s, epoch, &cmd.body)?
                }
                "escalations" if impact => escalation::impact::apply(tx, &mut s, epoch, &cmd.body)?,
                "escalations" if check_parent => {
                    escalation::parent::apply(tx, &s, epoch, &cmd.body)?
                }
                "escalations" => escalation::decision::apply(tx, &mut s, epoch, &cmd.body)?,
                "board" if delivery => delivery::apply(tx, &s, &cmd.body)?,
                "board" if cmd.body["op"] == "close" => close(tx, &mut s, &cmd.body)?,
                "board" => board(&mut s, &cmd.body),
                "portfolio" => portfolio::apply(tx, &s, &cmd.body)?,
                "design" => design::apply(tx, &mut s, &cmd.body)?,
                "command_center" => command_center::apply(tx, &mut s, &cmd.body, epoch)?,
                "resource_center" => {
                    resource_center::apply(tx, &s, &cmd.body, pilot, epoch, actor)?
                }
                "gateway" => command_center::apply(tx, &mut s, &cmd.body, epoch)?,
                "routes" if pilot => t.routes.apply(actor, &cmd.body, now(), epoch, s.paused),
                "inbox" => t.apply_inbox(tx, actor, &cmd.body)?,
                "decisions" => {
                    t.decisions
                        .apply_with_roster(actor, &cmd.body, now(), Some(&t.inbox))
                }
                _ => Err("未知协作区域".into()),
            }
        };
        // Local conversation has its own append-only version. Its receipt is
        // still committed atomically below, under the original expected check.
        if !(cmd.area == "command_center" && command_center::local_input(&cmd.body))
            && reply.as_ref().is_ok_and(|value| {
                !matches!(
                    cmd.area.as_str(),
                    "design"
                        | "command_center"
                        | "resource_center"
                        | "portfolio"
                        | "integration"
                        | "escalations"
                ) || value["unchanged"] != true
            })
        {
            if !matches!(
                cmd.area.as_str(),
                "board"
                    | "portfolio"
                    | "design"
                    | "command_center"
                    | "resource_center"
                    | "saved_views"
                    | "workflow"
                    | "validation"
                    | "proposal"
                    | "integration"
                    | "sprint"
                    | "defects"
                    | "retrieval"
                    | "planning"
                    | "escalations"
            ) {
                // Advance the existing reader floor only with the first durable loss.
                // Office::put retires the untagged serial in this transaction.
                if t.decisions.has_roster_loss()
                    && !s.has_order()
                    && tx.get("office", "resource_schema")?.as_deref() != Some(ROSTER_FLOOR)
                {
                    tx.put("office", "resource_schema", ROSTER_FLOOR.to_vec())?;
                }
                t.save(tx)?;
            }
            s.log(format!(
                "协作 · 岗位 {actor} · {} · {}",
                cmd.area,
                cmd.body["op"].as_str().unwrap_or("")
            ));
            s.put(tx)?;
        }
        let receipt = reply.as_ref().map(|_| Value::Null).map_err(Clone::clone);
        tx.put(
            "team_receipts",
            &key,
            serde_json::to_vec(&(&digest, receipt)).map_err(|_| Error::InvalidData)?,
        )?;
        if let Some(binding) = repair_binding {
            receipt_query::bind_repair(tx, &key, binding, epoch, &digest, reply.is_ok())?;
        }
        Ok(reply)
    })
    .map_err(err)?
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod integration_query_tests {
    use super::*;

    #[test]
    fn repair_plan_query_requires_the_pilot_controller() {
        let home = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&home.path().join("db"), PROJECT).unwrap();
        let body = json!({"area":"integration_query","body":{
            "op":"repair_plan","id":"a".repeat(64),"report_sha256":"b".repeat(64),"issue":7
        }});
        let wire = serde_json::to_vec(&body).unwrap();
        let before = db.head().unwrap();
        for (actor, pilot) in [(2, true), (1, false)] {
            assert_eq!(
                handle(&db, actor, &wire, "isolated", pilot, false, None).unwrap_err(),
                "仅 Pilot 主控可查询集成修订清单"
            );
        }
        assert_eq!(db.head().unwrap(), before);
    }
}
