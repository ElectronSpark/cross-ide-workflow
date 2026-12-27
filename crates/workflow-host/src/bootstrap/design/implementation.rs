//! Implementation is a separate controller decision per signed card.  All links
//! and the new group are committed together in the caller's office transaction.
use super::*;

#[cfg(test)]
mod tests;

fn implementation_state(
    current: u64,
    signed: Option<u64>,
    approved: Option<u64>,
    withdrawn: bool,
    attached: Option<u64>,
) -> &'static str {
    if current == 0 || signed != Some(current) {
        return "baseline";
    }
    if withdrawn {
        return "withdrawn";
    }
    if approved != Some(current) {
        return "decision";
    }
    match attached {
        None => "ready",
        Some(0) => "invalid",
        Some(_) => "linked",
    }
}

// Deserialize before Value can discard a duplicate op, card or approval number.
// Older design operations retain their existing field rules.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
#[allow(dead_code)]
enum Wire {
    ImplementApprove {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        reason: String,
        until: u64,
    },
    ImplementRevoke {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        approval: u64,
        reason: String,
    },
    ImplementCreate {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        approval: u64,
    },
    #[serde(other)]
    Other,
}

pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Request {
        #[serde(rename = "body")]
        _body: Wire,
    }
    serde_json::from_slice::<Request>(bytes)
        .map(|_| ())
        .map_err(|_| "实施办理字段缺失、重复或无效".into())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revocation {
    actor: u64,
    time: u64,
    reason: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Creation {
    actor: u64,
    time: u64,
    group: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    approval: u64,
    id: u64,
    revision: u64,
    digest: String,
    job: u64,
    card: String,
    card_digest: String,
    actor: u64,
    time: u64,
    until: u64,
    reason: String,
    revoked: Option<Revocation>,
    created: Option<Creation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decisions {
    records: Vec<Decision>,
    digest: String,
    #[serde(skip)]
    tip_matches: bool,
}

// Separately check the last committed digest. Restoring just the earlier
// decisions document must never revive an approval that was withdrawn.
const TIP: &str = "implementation_tip";

pub(super) fn load(tx: &dyn Tx) -> Result<Decisions, Error> {
    let tip = tx.get("office", TIP)?;
    if let Some(bytes) = tx.get("office", "implementation")? {
        let mut data: Decisions = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
        data.tip_matches = tip.as_deref() == Some(data.digest.as_bytes());
        return Ok(data);
    }
    Ok(Decisions {
        records: vec![],
        digest: hash(&Vec::<Decision>::new()).map_err(|_| Error::InvalidData)?,
        tip_matches: tip.is_none(),
    })
}

fn read_only(source: &str) -> bool {
    source.eq_ignore_ascii_case("roadmap/S7d") || source.eq_ignore_ascii_case("S7D")
}

fn title(card: &str) -> String {
    format!("实施 · {card}")
}

fn origin(card: &str, approval: u64) -> String {
    format!("实施 · {card} · 核准 #{approval}")
}

// Serialize the work as data. User supplied newlines and "- " must not become
// extra jobs through the ordinary queue's list syntax.
fn detail(scope: &Value, card: &Value) -> String {
    let data = json!({
        "design":scope["id"], "revision":scope["revision"], "baseline":scope["digest"],
        "job":scope["job"], "exclude":scope["exclude"], "card":card["id"],
        "clause":card["clause"], "criterion":card["criterion"], "work":card["work"],
        "check_id":card["check_id"], "test":card["test"], "expected":card["expected"],
        "evidence":card["evidence"]
    });
    format!("按签认的单条草案实施并保留验收证据，遵守排除项。下行仅为本条数据。\n{data}")
}

fn valid_reason(reason: &str) -> bool {
    !reason.is_empty()
        && reason == reason.trim()
        && !reason.contains('\0')
        && reason.chars().count() <= 500
}

impl Decisions {
    pub(super) fn contains(&self, id: u64, revision: u64) -> bool {
        self.records
            .iter()
            .any(|d| d.id == id && d.revision == revision)
    }

    fn verify(&self, s: &Office) -> R<()> {
        if !self.tip_matches || self.digest != hash(&self.records)? {
            return Err("实施登记摘要不符，请核对原件".into());
        }
        let mut previous = 0;
        let mut groups = BTreeSet::new();
        for d in &self.records {
            if d.approval <= previous
                || d.approval > s.revision
                || d.actor != 1
                || d.id == 0
                || d.revision == 0
                || d.job == 0
                || d.time >= d.until
                || !valid_reason(&d.reason)
                || d.created.is_some() && d.revoked.is_some()
                || d.revoked.as_ref().is_some_and(|r| {
                    r.actor != 1 || r.time < d.time || r.time >= d.until || !valid_reason(&r.reason)
                })
                || d.created.as_ref().is_some_and(|c| {
                    c.actor != 1
                        || c.time < d.time
                        || c.time >= d.until
                        || c.group <= d.job
                        || !groups.insert(c.group)
                })
            {
                return Err("实施批准、撤销或建单原件不完整".into());
            }
            previous = d.approval;
        }
        if s.items
            .iter()
            .any(|j| j.origin.starts_with("实施 · ") && !groups.contains(&j.group))
        {
            return Err("实施工单缺少原登记".into());
        }
        Ok(())
    }

    pub(super) fn scope(&self, r: &Record, v: &Version, s: &Office, at: u64) -> R<Value> {
        self.verify(s)?;
        let requirement = hash(&(
            r.id,
            &r.source,
            v.revision,
            &v.title,
            &v.need,
            &v.exclude,
            &v.criteria,
        ))?;
        // plan::derive verifies the request pinned to the accepted job.  Rebuilding
        // that brief from today's template would invalidate older signed designs.
        if v.digest != requirement || v.job == Some(0) {
            return Err("本版需求或原设计委托已变".into());
        }
        let original = plan::derive(r.id, s, v)?;
        let planned = v.plan.is_some();
        let blocked = read_only(&r.source);
        if v.plan.as_ref().is_some_and(|plan| plan != &original) {
            return Err("旧计划与签认草案不符".into());
        }
        let mut view = json!({
            "id":r.id, "revision":v.revision, "digest":original["baseline"],
            "job":original["job"], "exclude":v.exclude, "read_only":blocked
        });
        let mut cards = original["cards"].as_array().ok_or("缺少签认条款")?.clone();
        let history: Vec<_> = self
            .records
            .iter()
            .filter(|d| d.id == r.id && d.revision == v.revision)
            .collect();
        if history.iter().any(|d| {
            !planned
                || blocked
                || d.digest != view["digest"]
                || d.job != view["job"]
                || !cards.iter().any(|c| c["id"] == d.card)
        }) {
            return Err("实施登记与原版、基线或草案不符".into());
        }
        for card in &mut cards {
            let code = card["id"].as_str().ok_or("原草案编号缺失")?;
            let digest = hash(card)?;
            let rows: Vec<_> = history.iter().copied().filter(|d| d.card == code).collect();
            if rows.iter().any(|d| d.card_digest != digest)
                || rows.windows(2).any(|pair| {
                    let d = pair[0];
                    d.created.is_some()
                        || pair[1].time < d.revoked.as_ref().map_or(d.until, |r| r.time)
                })
            {
                return Err("草案摘要不符或存在重叠核准".into());
            }
            let last = rows.last().copied();
            let group = last.and_then(|d| d.created.as_ref().map(|c| c.group));
            let text = detail(&view, card);
            let prefix = format!("实施 · {code} · ");
            let mut matches = s.items.iter().filter(|j| {
                Some(j.id) == group
                    || Some(j.group) == group
                    || j.detail == text
                    || j.origin.starts_with(&prefix)
            });
            match (group, matches.next()) {
                (None, None) => {}
                (Some(n), Some(j))
                    if j.id == n
                        && j.group == n
                        && j.detail == text
                        && j.title == title(code)
                        && last.is_some_and(|d| j.origin == origin(code, d.approval))
                        && matches.next().is_none() => {}
                _ => return Err(format!("草案 {code} 与执行原单不一致，请核查")),
            }
            let summary = implementation_state(
                v.revision,
                Some(v.revision),
                last.map(|d| d.revision),
                last.is_some_and(|d| d.revoked.is_some()),
                group,
            );
            let state = match summary {
                "decision" if !planned => "unplanned",
                "decision" => "awaiting_approval",
                "withdrawn" => "revoked",
                "linked" => "created",
                "ready" if last.is_some_and(|d| at >= d.until) => "expired",
                "ready" if last.is_some_and(|d| at < d.time) => {
                    return Err("本机时钟早于实施核准".into());
                }
                "ready" => "approved",
                _ => return Err("实施依据无效".into()),
            };
            card["group"] = json!(group);
            card["approval"] = json!(last.map(|d| d.approval));
            card["until"] = json!(last.map(|d| d.until));
            card["history"] = json!(rows);
            card["summary"] = json!(summary);
            card["card_digest"] = json!(digest);
            card["state"] = json!(state);
        }
        view["cards"] = json!(cards);
        Ok(view)
    }

    pub(super) fn view(&self, r: &Record, v: &Version, s: &Office, at: u64) -> Value {
        let current = v.revision == r.versions.len() as u64;
        match self.scope(r, v, s, at) {
            Ok(mut view) => {
                if !current {
                    view["read_only"] = json!(true);
                    if let Some(cards) = view["cards"].as_array_mut() {
                        for card in cards {
                            card["state"] = json!("stale");
                        }
                    }
                }
                view
            }
            Err(issue) => {
                // Keep the historical references visible for reconciliation, even
                // when the original plan is missing. This view never grants rights.
                let mut cards = v
                    .plan
                    .as_ref()
                    .and_then(|p| p["cards"].as_array())
                    .cloned()
                    .unwrap_or_default();
                cards.retain(Value::is_object);
                for d in self
                    .records
                    .iter()
                    .filter(|d| d.id == r.id && d.revision == v.revision)
                {
                    if !cards.iter().any(|c| c["id"] == d.card) {
                        cards.push(json!({"id":d.card}));
                    }
                }
                for card in &mut cards {
                    let history: Vec<_> = self
                        .records
                        .iter()
                        .filter(|d| {
                            d.id == r.id && d.revision == v.revision && card["id"] == d.card
                        })
                        .collect();
                    let last = history.last();
                    card["group"] = json!(
                        history
                            .iter()
                            .find_map(|d| d.created.as_ref().map(|c| c.group))
                    );
                    card["approval"] = json!(last.map(|d| d.approval));
                    card["until"] = json!(last.map(|d| d.until));
                    card["history"] = json!(history);
                    card["state"] = json!("disputed");
                    card["summary"] = json!("invalid");
                }
                json!({"id":r.id,"revision":v.revision,"job":v.job,"read_only":true,
                    "digest":v.baseline.as_ref().map(|b| &b["digest"]),"cards":cards,"error":issue})
            }
        }
    }

    fn change(&mut self, s: &mut Office, b: &Value, scope: &Value, at: u64) -> R<Value> {
        if scope["read_only"] != false || b["digest"] != scope["digest"] {
            return Err("只读样本或设计基线已变".into());
        }
        let card = scope["cards"]
            .as_array()
            .and_then(|cards| cards.iter().find(|c| c["id"] == b["card"]))
            .ok_or("请指定本版的原草案")?;
        let code = card["id"].as_str().ok_or("草案编号无效")?;
        let mut group = None;
        let mut unchanged = false;
        let approval;
        match b["op"].as_str() {
            Some("implement_approve") => {
                if !matches!(
                    card["state"].as_str(),
                    Some("awaiting_approval" | "revoked" | "expired")
                ) {
                    return Err("请先生成草案，已核准或已建单不能重复批准".into());
                }
                if let Some(prior) = self.records.iter().rev().find(|d| d.card == code)
                    && at < prior.revoked.as_ref().map_or(prior.until, |r| r.time)
                {
                    return Err("本机时钟早于上一笔核准的结束时间".into());
                }
                let until = b["until"]
                    .as_u64()
                    .filter(|&n| n > at && n <= 8_640_000_000_000)
                    .ok_or("实施核准截止时间无效或已过期")?;
                approval = s.revision.checked_add(1).ok_or("核准编号耗尽")?;
                self.records.push(Decision {
                    approval,
                    id: scope["id"].as_u64().ok_or("缺少设计号")?,
                    revision: scope["revision"].as_u64().ok_or("缺少版本")?,
                    digest: field(scope, "digest", 64)?,
                    job: scope["job"].as_u64().ok_or("缺少原单号")?,
                    card: code.into(),
                    card_digest: field(card, "card_digest", 64)?,
                    actor: 1,
                    time: at,
                    until,
                    reason: field(b, "reason", 500)?,
                    revoked: None,
                    created: None,
                });
            }
            Some("implement_revoke" | "implement_create") => {
                approval = b["approval"]
                    .as_u64()
                    .filter(|n| card["approval"] == *n)
                    .ok_or("核准原号已变")?;
                let d = self
                    .records
                    .iter_mut()
                    .find(|d| d.approval == approval)
                    .ok_or("缺少实施核准")?;
                if b["op"] == "implement_create"
                    && let Some(created) = &d.created
                {
                    unchanged = true;
                    group = Some(created.group);
                } else if card["state"] != "approved" || at < d.time || at >= d.until {
                    return Err("实施核准已撤销、过期或已使用".into());
                } else if b["op"] == "implement_revoke" {
                    d.revoked = Some(Revocation {
                        actor: 1,
                        time: at,
                        reason: field(b, "reason", 500)?,
                    });
                } else {
                    let next = s.items.len() as u64 + 1;
                    if s.items.iter().any(|j| j.id >= next || j.group >= next)
                        || s.native.scope_groups().contains(&next)
                        || s.native
                            .recorded_scope()
                            .is_some_and(|scope| scope.contains(&next))
                    {
                        return Err("新组编号与已有工单或通道范围冲突".into());
                    }
                    let text = detail(scope, card);
                    if text.chars().count() > 4000 {
                        return Err("原草案与排除项合计超过工单上限，请先修订设计".into());
                    }
                    let id = engine::design_order(s, title(code), &text)?;
                    s.items[id as usize - 1].origin = origin(code, approval);
                    group = Some(id);
                    d.created = Some(Creation {
                        actor: 1,
                        time: at,
                        group: id,
                    });
                }
            }
            _ => return Err("未知实施操作".into()),
        }
        Ok(
            json!({"id":scope["id"],"revision":scope["revision"],"card":code,
            "approval":approval,"group":group,"unchanged":unchanged}),
        )
    }
}

pub(super) fn pending(view: &Value) -> usize {
    view["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|card| {
            matches!(
                card["state"].as_str(),
                Some("awaiting_approval" | "expired" | "revoked")
            )
        })
        .count()
}

pub(super) fn apply(tx: &mut dyn Tx, s: &mut Office, b: &Value) -> Result<R<Value>, Error> {
    if !matches!(serde_json::from_value::<Wire>(b.clone()), Ok(w) if !matches!(w, Wire::Other)) {
        return Ok(Err("实施办理格式无效".into()));
    }
    if b["op"] != "implement_revoke"
        && (s.paused || !s.issue.is_empty() || !command_center::order_audit_ok(tx)?)
    {
        return Ok(Err("请先核对停令、故障或审批审计".into()));
    }
    let (Some(id), Some(revision)) = (b["id"].as_u64(), b["revision"].as_u64()) else {
        return Ok(Err("缺少设计号或版本".into()));
    };
    let scope = match implementation_scope(tx, s, id, revision)? {
        Ok(v) => v,
        Err(issue) => return Ok(Err(issue)),
    };
    let mut data = load(tx)?;
    let reply = data.change(s, b, &scope, now());
    if reply.as_ref().is_ok_and(|v| v["unchanged"] == false) {
        data.digest = hash(&data.records).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, data.digest.as_bytes().to_vec())?;
        tx.put(
            "office",
            "implementation",
            serde_json::to_vec(&data).map_err(|_| Error::InvalidData)?,
        )?;
    }
    Ok(reply)
}
