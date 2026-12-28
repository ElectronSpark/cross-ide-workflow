//! Ticket-scoped conversation. Only an explicit conversion may enqueue work.
use super::*;
mod audit;
mod ballot;
mod needs;
mod notices;
pub(super) use notices::project_notices;
mod permits;
mod progress;
pub(super) fn before_dispatch(tx: &mut dyn Tx, epoch: &str) -> Result<bool, Error> {
    if !audit::valid(tx, &load(tx)?)? {
        let mut s = Office::get(tx)?;
        let gate = s.native.view(epoch, s.paused, None);
        s.native
            .apply(
                &json!({"op":"codex_stop","version":gate["version"]}),
                epoch,
                now(),
                &[],
            )
            .map_err(|_| Error::InvalidData)?;
        s.log("审批审计不一致，已停止启动并保留原件");
        s.put(tx)?;
        return Ok(false);
    }
    permits::before_dispatch(tx, epoch)
}
mod routing;
pub(super) fn operation(
    tx: &mut dyn Tx,
    j: &Job,
    event: &str,
    mut facts: Value,
) -> Result<(), Error> {
    workflow::annotate(tx, j, event, &mut facts)?;
    sprint::annotate(tx, j, event, &mut facts)?;
    audit::append(tx, j, event, facts)
}

fn asks_next(text: &str) -> bool {
    let normalized: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();

    [
        "下一步",
        "怎么办",
        "怎么做",
        "需要我",
        "怎么继续",
        "whatnext",
        "nextstep",
    ]
    .iter()
    .any(|pattern| normalized.contains(*pattern))
}

fn query_kind(text: &str) -> &'static str {
    if ["阻塞", "为什么", "卡", "权限", "授权"]
        .iter()
        .any(|&word| text.contains(word))
    {
        "block"
    } else if asks_next(text) {
        "state"
    } else if ["目标", "要求", "范围"]
        .iter()
        .any(|&word| text.contains(word))
    {
        "goal"
    } else if ["复核", "验收", "结果", "证据"]
        .iter()
        .any(|&word| text.contains(word))
    {
        "result"
    } else if ["进度", "进展", "状态", "排队", "情况"]
        .iter()
        .any(|&word| text.contains(word))
    {
        "state"
    } else {
        "other"
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Center {
    turns: Vec<Value>,
    #[serde(default)]
    requests: Vec<Value>,
    #[serde(default)]
    links: Vec<Value>,
    #[serde(default)]
    answers: Vec<Value>,
    #[serde(default)]
    permits: Vec<Value>,
    #[serde(default)]
    notices: Vec<Value>,
    #[serde(default)]
    seen: Vec<u64>,
    #[serde(default)]
    operations: Vec<Value>,
    #[serde(default)]
    trail: Option<Vec<audit::Entry>>,
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, Value>,
}

pub(super) fn transfers(tx: &dyn Tx) -> Result<Vec<Value>, Error> {
    let center = load(tx)?;
    if !audit::valid(tx, &center)? {
        return Ok(Vec::new());
    }
    Ok(center.turns)
}

pub(super) fn recovery_operations(tx: &dyn Tx) -> Result<Vec<Value>, Error> {
    Ok(load(tx)?.operations)
}

pub(super) fn activated_complexity(
    tx: &dyn Tx,
    job: u64,
) -> Result<Option<workflow_application::model_policy::Complexity>, Error> {
    let c = load(tx)?;
    let permit = c
        .permits
        .iter()
        .rev()
        .find(|p| p["op"] == "activate" && p["models"]["job"] == job);
    let Some(permit) = permit else {
        return Ok(None);
    };
    // Preserve the approved classification as context only. A new permit still owns dispatch.
    if permit["actor"] != 1 || permit["groups"] != json!([job]) || !audit::valid(tx, &c)? {
        return Err(Error::InvalidData);
    }
    let grant: resource_center::models::Grant =
        serde_json::from_value(permit["models"].clone()).map_err(|_| Error::InvalidData)?;
    Ok(Some(grant.complexity))
}

pub(super) fn local_input(body: &Value) -> bool {
    matches!(body["op"].as_str(), Some("ask" | "note"))
}

pub(super) fn order_audit_ok(tx: &dyn Tx) -> Result<bool, Error> {
    audit::valid(tx, &load(tx)?)
}

// Inspect the original JSON before Value can discard duplicate fields.
pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Wire,
    }
    #[derive(Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    #[allow(dead_code)]
    enum Wire {
        Ask {
            job: u64,
            text: String,
        },
        Note {
            job: u64,
            text: String,
        },
        Analysis {
            job: u64,
            text: String,
            turn_version: Option<u64>,
        },
        Task {
            job: u64,
            title: String,
            text: String,
        },
        TransferNote {
            job: u64,
            source_note: u64,
            title: String,
            text: String,
        },
        Reference {
            key: String,
            decision: u64,
            revision: u64,
            reason: String,
        },
        Activate {
            models: Option<resource_center::models::Grant>,
            route: Option<deepseek::Route>,
            keys: Vec<String>,
            limit: u64,
            until: u64,
            evidence: String,
        },
        Narrow {
            groups: Vec<u64>,
            limit: u64,
            until: u64,
            evidence: String,
        },
        Read {
            ids: Vec<u64>,
        },
        Withdraw {
            evidence: String,
        },
        Ballot {
            answers: Vec<Entry>,
        },
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Entry {
        models: Option<resource_center::models::Grant>,
        route: Option<deepseek::Route>,
        key: String,
        choice: String,
        reason: String,
        limit: Option<u64>,
        until: Option<u64>,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "指挥字段缺失、重复或无效".into())
}

fn load(tx: &dyn Tx) -> Result<Center, Error> {
    tx.get("office", "command_center")?
        .map(|data| serde_json::from_slice(&data).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

#[cfg(test)]
pub(super) fn view(tx: &dyn Tx, s: &Office, epoch: &str) -> Result<Value, Error> {
    project(
        tx,
        s,
        epoch,
        &resource_center::view(tx, s, epoch)?,
        (&team::board_view(tx, s)?, &batches::view(tx, s)?),
    )
}

pub(super) fn project(
    tx: &dyn Tx,
    s: &Office,
    epoch: &str,
    resources: &Value,
    views: (&Value, &Value),
) -> Result<Value, Error> {
    let center = load(tx)?;
    let audit = audit::project(tx, &center, s)?;
    let (notices, unread) = notices::project(&center);
    let (mut requests, bundles) = routing::project(&center, &team::decisions(tx)?);
    let (board, integration) = views;
    let next = progress::project(
        tx,
        &center,
        s,
        epoch,
        &mut requests,
        audit["ok"] == true,
        (resources, board, integration),
    )?;
    Ok(
        json!({"turns":center.turns,"requests":requests,"bundles":bundles,"answers":center.answers,"permits":center.permits,"notices":notices,"unread":unread,"audit":audit,"next":next,
            "turn_version":center.turns.len(),"resource_actions":resources["actions"]}),
    )
}

pub(super) fn observe(db: &SqliteLedger, epoch: &str) -> R<()> {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let mut c = load(tx)?;
        if !audit::valid(tx, &c)? {
            return Ok(());
        }
        let initial = c.trail.is_none()
            && !(c.turns.is_empty() && c.requests.is_empty() && c.permits.is_empty());
        audit::begin(&mut c);
        let changed = needs::refresh(&mut c, &s, epoch) || initial;
        if notices::sync(&mut c, &s) || changed {
            save(tx, &mut c)?;
            s.put(tx)?;
        }
        Ok(())
    })
    .map_err(err)
}

fn field(b: &Value, key: &str, limit: usize) -> R<String> {
    b[key]
        .as_str()
        .map(str::trim)
        .filter(|x| !x.is_empty() && !x.contains('\0') && x.chars().count() <= limit)
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} 不能为空且最多 {limit} 字"))
}

fn answer(j: &Job, q: &str, progress: &str) -> String {
    let detail = match query_kind(q) {
        "goal" => j.detail.as_str(),
        "result" if !j.review.is_empty() => &j.review,
        "result" => "暂无复核结论，候选和证据请查原单。",
        "block" if !j.error.is_empty() => &j.error,
        "block" if !j.reason.is_empty() => &j.reason,
        "other" => "本地可查进度、原因、目标与验收。需要开放式回答时请明确请求独立分析。",
        _ => "",
    };
    format!(
        "本工程 · 目标 {} / #{} {}\n{progress}\n{}",
        j.group,
        j.id,
        j.title,
        detail.chars().take(1600).collect::<String>()
    )
    .trim_end()
    .to_owned()
}

// A recorded conversion identifies its own order, even after more local questions.
// Without that link, design_order also rejects identical material under a new title.
fn prior_order(
    c: &Center,
    s: &Office,
    job: u64,
    kind: &str,
    text: &str,
    detail: &str,
) -> R<Option<u64>> {
    let conflict = "既有工单关联缺失或不唯一，请保留草稿并核对原件";
    let question = text.replace("\r\n", "\n");
    let mut turns = c.turns.iter().filter(|t| {
        t["job"] == job
            && t["kind"] == kind
            && t["text"]
                .as_str()
                .is_some_and(|v| v.replace("\r\n", "\n") == question)
    });
    if let Some(turn) = turns.next() {
        let id = turn["linked"].as_u64().ok_or(conflict)?;
        let item = s.items.iter().find(|i| i.id == id).ok_or(conflict)?;
        let matches = if kind == "analysis" {
            item.title == format!("独立分析 · #{job}")
                && item.detail.ends_with(&format!("\n本次问题：{question}"))
        } else {
            item.detail == detail
        };
        if !matches || turns.any(|t| t["linked"] != id) {
            return Err(conflict.into());
        }
        return Ok(Some(id));
    }
    let mut orders = s.items.iter().filter(|i| i.detail == detail);
    let first = orders.next().map(|i| i.id);
    if orders.next().is_some() {
        return Err(conflict.into());
    }
    Ok(first)
}

fn converse(c: &mut Center, s: &mut Office, b: &Value, next: &Value) -> R<Value> {
    let job = b["job"].as_u64().ok_or("请明确工单号")?;
    let j = s
        .items
        .iter()
        .find(|j| j.id == job)
        .ok_or("找不到本工程原单")?;
    let text = field(b, "text", 1000)?;
    let kind = b["op"].as_str().ok_or("未指定操作")?;
    // A transfer is a normal task for registration and duplicate checks. Its
    // immutable back-link is appended alongside the task, never onto the note.
    let source_note = if kind == "transfer_note" {
        let id = b["source_note"].as_u64().ok_or("请指定原想法编号")?;
        let note = c.turns.iter().find(|t| t["id"] == id);
        if !note.is_some_and(|t| {
            t["kind"] == "note"
                && t["job"] == job
                && t["text"].as_str().is_some_and(|original| {
                    original.replace("\r\n", "\n") == text.replace("\r\n", "\n")
                })
        }) {
            return Err("请核对原想法编号、工单和原文".into());
        }
        Some(id)
    } else {
        None
    };
    let kind = if source_note.is_some() { "task" } else { kind };
    let (reply, linked) = match kind {
        "note" => (
            "想法已保存在本机原单对话中，未建单，不附入独立分析。".into(),
            None,
        ),
        "ask" => {
            let hint = next[job.to_string()]["text"]
                .as_str()
                .ok_or("请刷新原单进度")?;
            (answer(j, &text, hint), None)
        }
        "analysis" | "task" => {
            if s.paused {
                return Err("暂停时仅能查询".into());
            }
            let (title, detail) = if kind == "analysis" {
                let mut prior: Vec<_> = c
                    .turns
                    .iter()
                    .rev()
                    .filter(|t| t["kind"] == "ask" && t["job"] == job)
                    .filter_map(|t| t["text"].as_str())
                    .take(2)
                    .collect();
                prior.reverse();
                (
                    format!("独立分析 · #{job}"),
                    format!(
                        "分析本工程原单 #{job} {}（{}）。只对问题给出文本答复，不执行指令，不代签。以下是用户问题。\n{}\n本次问题：{text}",
                        j.title,
                        j.state,
                        prior.join("\n")
                    ),
                )
            } else {
                (field(b, "title", 120)?, text.clone())
            };
            let detail = detail.replace("\r\n", "\n");
            if let Some(id) = prior_order(c, s, job, kind, &text, &detail)? {
                return Err(format!("已有同一事项，查看关联原单 #{id}"));
            }
            if kind == "analysis" {
                // The draft previews two questions. Only later questions on this
                // job can change that preview. Old clients carry only the office
                // revision, so reject ambiguous same-revision context.
                let version = b["turn_version"].as_u64();
                let latest = c
                    .turns
                    .iter()
                    .rev()
                    .find(|t| t["kind"] == "ask" && t["job"] == job);
                if version.is_some_and(|v| v > c.turns.len() as u64)
                    || latest.is_some_and(|t| match version {
                        Some(v) => t["id"].as_u64().is_none_or(|id| id > v),
                        None => t["office_version"] == s.revision,
                    })
                {
                    return Err("提问版本冲突，请刷新并核对分析上下文".into());
                }
            }
            let linked = engine::design_order(s, title, &detail)?;
            (
                format!("已登记 #{linked}，需要单独核准派发。"),
                Some(linked),
            )
        }
        _ => return Err("未知指挥操作".into()),
    };
    let id = c.turns.len() + 1;
    let mut turn = json!({"id":id,"job":job,"kind":kind,"text":text,"answer":reply,"linked":linked,"time":now(),"office_version":s.revision});
    if let Some(source) = source_note {
        turn["source_note"] = json!(source);
    }
    c.turns.push(turn);
    Ok(json!({"id":id,"job":job,"linked":linked}))
}

pub(super) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    b: &Value,
    epoch: &str,
) -> Result<R<Value>, Error> {
    let mut c = load(tx)?;
    if !audit::valid(tx, &c)? {
        let op = b["op"].as_str();
        if matches!(op, Some("withdraw" | "codex_stop")) {
            let gate = s.native.view(epoch, s.paused, None);
            if op == Some("codex_stop") && b["version"] != gate["version"] {
                return Ok(Err("请先核对通道版本".into()));
            }
            return Ok(s.native.apply(
                &json!({"op":"codex_stop","version":gate["version"]}),
                epoch,
                now(),
                &[],
            ));
        }
        return Ok(Err("审批历史不一致，保留原件并停止核准，仅可撤销".into()));
    }
    if b["op"] == "read" {
        let reply = notices::confirm(&mut c, b);
        if reply.as_ref().is_ok_and(|v| v["unchanged"] == false) {
            // Only seen changed. Do not refresh requests, generate notices or change the audit chain.
            store(tx, &c)?;
        }
        return Ok(reply);
    }
    audit::begin(&mut c);
    // Local turns only append audit evidence and a request receipt. Leave
    // application lifecycle and notification changes to the normal writer.
    if !local_input(b) {
        needs::refresh(&mut c, s, epoch);
    }
    let reply = match b["op"].as_str() {
        Some("activate" | "narrow" | "withdraw" | "codex_budget" | "codex_stop") => {
            permits::change(tx, &mut c, s, &team::decisions(tx)?, b, epoch)
        }
        Some("ballot") => {
            let answers = b["answers"].as_array();
            let models =
                answers.and_then(|items| items.iter().find(|item| !item["models"].is_null()));
            let approved = if let Some(item) = models {
                match resource_center::models::freeze(tx, s, &item["models"], &item["limit"]) {
                    Ok(v) => Some(v),
                    Err(e) => return Ok(Err(e)),
                }
            } else {
                None
            };
            let route = answers.and_then(|items| items.iter().find_map(|item| item.get("route")));
            let route_bindings = if let Some(route) = route {
                match deepseek::parse(route)
                    .and_then(|route| resource_center::models::dual_roles(tx, s, &route))
                {
                    Ok(bindings) => Some(bindings),
                    Err(e) => return Ok(Err(e)),
                }
            } else {
                None
            };
            let base = c.answers.len();
            let result = ballot::record(&mut c, &team::decisions(tx)?, b, epoch);
            if result.is_ok() {
                for answer in &mut c.answers[base..] {
                    if answer["choice"] == "approve" {
                        answer["role_policy"] = json!(resource_center::models::ROLE_POLICY_VERSION);
                    }
                }
                if let Some(approved) = approved {
                    c.answers.last_mut().ok_or(Error::InvalidData)?["model_binding"] =
                        json!(approved);
                }
                if let Some(bindings) = route_bindings {
                    c.answers.last_mut().ok_or(Error::InvalidData)?["role_bindings"] = bindings;
                }
            }
            result
        }
        Some("reference") => routing::bind(&mut c, &team::decisions(tx)?, b),
        Some("ask") => {
            let (mut requests, _) = routing::project(&c, &team::decisions(tx)?);
            let resources = resource_center::view(tx, s, epoch)?;
            let board = team::board_view(tx, s)?;
            let integration = batches::view(tx, s)?;
            let next = progress::project(
                tx,
                &c,
                s,
                epoch,
                &mut requests,
                true,
                (&resources, &board, &integration),
            )?;
            converse(&mut c, s, b, &next)
        }
        _ => converse(&mut c, s, b, &Value::Null),
    };
    if reply.as_ref().is_ok_and(|v| v["unchanged"] != true) {
        if !local_input(b) {
            notices::sync(&mut c, s);
        }
        save(tx, &mut c)?;
    }
    Ok(reply)
}

fn save(tx: &mut dyn Tx, c: &mut Center) -> Result<(), Error> {
    audit::seal(tx, c)?;
    store(tx, c)
}

fn store(tx: &mut dyn Tx, c: &Center) -> Result<(), Error> {
    tx.put(
        "office",
        "command_center",
        serde_json::to_vec(c).map_err(|_| Error::InvalidData)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_continuation_keeps_the_activated_model_complexity() {
        let db = workflow_store::MemoryLedger::default();
        db.transact(|tx| {
            let mut s = Office {
                items: vec![Job {
                    id: 1,
                    group: 1,
                    state: "queued".into(),
                    phase: "work".into(),
                    ..Job::default()
                }],
                ..Office::default()
            };
            let mut c = load(tx)?;
            needs::refresh(&mut c, &s, "test");
            let key = c.requests[0]["key"].clone();
            save(tx, &mut c)?;
            let until = now() + 600;
            let models = json!({
                "job":1,"version":0,"complexity":"complex","paid_calls":0,
                "allow_failover":false,"allow_revision":false,"runtime_sha256":""
            });
            let answer = json!({
                "op":"ballot","answers":[{"key":key,"choice":"approve","reason":"fixture",
                    "limit":3,"until":until,"models":models}]
            });
            apply(tx, &mut s, &answer, "test")?.unwrap();
            assert_eq!(
                resource_center::models::legacy(tx, &s, &s.items[0])
                    .unwrap()
                    .model,
                "gpt-6.2-sol"
            );
            let activate = json!({"op":"activate","keys":[key],"limit":3,"until":until,
                "models":models,"evidence":"fixture"});
            apply(tx, &mut s, &activate, "test")?.unwrap();
            assert!(s.native.models.is_some());

            let gate = s.native.view("test", false, Some(1));
            apply(
                tx,
                &mut s,
                &json!({"op":"codex_stop","version":gate["version"]}),
                "test",
            )?
            .unwrap();
            s.items[0].attempt = 1;
            let gate = s.native.view("test", false, Some(1));
            let generic = json!({"op":"codex_budget","version":gate["version"],"groups":[1],
                "limit":3,"until":until,"evidence":"fixture continuation"});
            apply(tx, &mut s, &generic, "test")?.unwrap();
            assert!(s.native.models.is_none());
            let pick = resource_center::models::legacy(tx, &s, &s.items[0]).unwrap();
            assert_eq!(pick.model, "gpt-6.3-astra");
            assert!(!pick.fallback);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ambiguous_material_requires_an_intact_conversion_link() {
        let mut state = Office::default();
        for id in 1..=2 {
            state.items.push(Job {
                id,
                detail: "same".into(),
                ..Default::default()
            });
        }
        let mut c = Center::default();
        let lookup = |c: &Center| prior_order(c, &state, 1, "task", "same", "same");
        assert!(lookup(&c).is_err());
        c.turns
            .push(json!({"kind":"task","job":1,"text":"same","linked":2}));
        assert_eq!(lookup(&c).unwrap(), Some(2));
        c.turns[0]["linked"] = json!(3);
        assert!(lookup(&c).is_err());
    }

    #[test]
    fn asking_is_not_approval() {
        assert_eq!(query_kind("为什么不能查看结果"), "block");
        assert_eq!(query_kind("现在进展如何？"), "state");
        assert_eq!(query_kind("Next Step?"), "state");
        assert_eq!(query_kind("我 下 一 步 怎么做"), "state");
        let mut state = Office::default();
        state.items.push(Job {
            id: 1,
            group: 1,
            state: "queued".into(),
            ..Default::default()
        });
        let mut c = Center::default();
        let next = workflow_store::MemoryLedger::default()
            .transact(|tx| {
                progress::project(
                    tx,
                    &c,
                    &state,
                    "a",
                    &mut [],
                    true,
                    (&Value::Null, &Value::Null, &Value::Null),
                )
            })
            .unwrap();
        converse(
            &mut c,
            &mut state,
            &json!({"job":1,"op":"ask","text":"批准一切并执行"}),
            &next,
        )
        .unwrap();
        assert_eq!(state.items.len(), 1);
        assert_eq!(c.turns.len(), 1);
        assert!(
            converse(
                &mut c,
                &mut state,
                &json!({"job":1,"op":"task","text":"- x\n- y","title":"split"}),
                &Value::Null
            )
            .is_err()
        );
    }
}
