use super::*;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Read {
    Catalog {},
    Preview {
        id: u64,
        base: u64,
        definition: WorkflowDefinition,
        facts: Option<Facts>,
    },
    Binding {
        job: u64,
        id: u64,
        version: u64,
    },
}

fn difference(old: Option<&WorkflowDefinition>, new: &WorkflowDefinition) -> Value {
    let previous = old.map_or(&[][..], |v| v.nodes.as_slice());
    let added: Vec<_> = new
        .nodes
        .iter()
        .filter(|n| !previous.iter().any(|old| old.id == n.id))
        .map(|n| &n.id)
        .collect();
    let removed: Vec<_> = previous
        .iter()
        .filter(|n| !new.nodes.iter().any(|next| next.id == n.id))
        .map(|n| &n.id)
        .collect();
    let changed: Vec<_> = new
        .nodes
        .iter()
        .filter(|n| previous.iter().any(|p| p.id == n.id && p != *n))
        .map(|n| &n.id)
        .collect();
    let before: Vec<_> = previous.iter().map(|n| &n.id).collect();
    let after: Vec<_> = new.nodes.iter().map(|n| &n.id).collect();
    let edges = old.map_or(&[][..], |v| v.edges.as_slice());
    let plus: Vec<_> = new.edges.iter().filter(|e| !edges.contains(e)).collect();
    let minus: Vec<_> = edges.iter().filter(|e| !new.edges.contains(e)).collect();
    json!({"added":added,"removed":removed,"changed":changed,"edges":{"added":plus,"removed":minus},
        "order":{"before":before,"after":after},"renamed":old.is_some_and(|d|d.name!=new.name)})
}

pub(super) fn preview(
    store: &Store,
    s: &Office,
    id: u64,
    base: u64,
    def: &WorkflowDefinition,
    sample: Option<&Facts>,
) -> R<Value> {
    let mut issues = domain::validate(def);
    let old = if id == 0 && base == 0 {
        None
    } else {
        if store.template(id)?.latest != base {
            return Err("模板版本已变，请按最新原件重新预演".into());
        }
        Some(&store.revision(id, base)?.definition)
    };
    if old == Some(def) {
        issues.push(issue("unchanged", "与原版相同，无需重复发布"));
    }
    if store
        .templates
        .iter()
        .any(|t| t.id != id && t.name.eq_ignore_ascii_case(&def.name))
    {
        issues.push(issue("duplicate", "已有同名模板，请沿原号修订"));
    }
    let plan = if let Some(f) = sample
        && issues.is_empty()
    {
        match domain::resolve(def, f) {
            Ok(plan) => Some(plan),
            Err(mut why) => {
                issues.append(&mut why);
                None
            }
        }
    } else {
        None
    };
    let affected: Vec<_> = s
        .items
        .iter()
        .filter_map(|j| {
            j.workflow.as_ref().filter(|w| w.id == id).map(
                |w| json!({"job":j.id,"instance":w.instance,"version":w.version,"state":j.state}),
            )
        })
        .collect();
    let diff = difference(old, def);
    let preview = hash((
        "publish", s.revision, id, base, def, sample, &affected, &diff,
    ))?;
    Ok(
        json!({"ok":issues.is_empty(),"preview":preview,"old":old,"new":def,"diff":diff,"affected":affected,
        "required":["原单单独核准","无材料自检","独验","签收"],"issues":issues,"plan":plan}),
    )
}

pub(super) fn binding(
    store: &Store,
    s: &Office,
    epoch: &str,
    job: u64,
    id: u64,
    version: u64,
) -> R<Value> {
    let j = s
        .items
        .iter()
        .find(|j| j.id == job)
        .ok_or("请指定本工程原单")?;
    let v = store.revision(id, version)?;
    let mut issues = Vec::new();
    if s.paused || !s.issue.is_empty() {
        issues.push(issue("paused", "停令或运行故障尚未解除"));
    }
    if s.native.order_locked(epoch)
        || matches!(
            j.state.as_str(),
            "running" | "reviewing" | "uncertain" | "done"
        )
    {
        issues.push(issue("unsafe", "在途、未决、已交付或通道授权尚未解除"));
    }
    let same = j
        .workflow
        .as_ref()
        .is_some_and(|w| w.id == id && w.version == version && w.digest == v.digest);
    if !same && (j.state != "queued" || j.attempt != 0 || j.run != 0 || j.phase != "work") {
        issues.push(issue(
            "mapping",
            "原单已启动，缺少经独验的节点映射，不可改版",
        ));
    }
    if v.withdrawn {
        issues.push(issue("withdrawn", "版本已撤回，不能用于新核准"));
    }
    if j.plan.cancelled {
        issues.push(issue("cancelled", "原单已取消"));
    }
    let supplied = facts(j);
    let plan = match domain::resolve(&v.definition, &supplied) {
        Err(mut why) => {
            issues.append(&mut why);
            None
        }
        Ok(p) => {
            for n in v
                .definition
                .nodes
                .iter()
                .filter(|n| p.nodes.contains(&n.id))
            {
                let executor = matches!(n.kind.as_str(), "work" | "check" | "review");
                if n.resources
                    .iter()
                    .any(|name| !executor || name != "office-codex")
                    || (executor && n.timeout_secs != 250)
                {
                    issues.push(Issue {
                        code: "unsupported".into(),
                        node: Some(n.id.clone()),
                        message: "宿主无法保证该节点的资源或超时约束".into(),
                    });
                }
            }
            Some(p)
        }
    };
    let input = input(j)?;
    if let Some(w) = &j.workflow {
        let active = store.instance(w.instance)?;
        if !gates::linked(store, j, w)
            || (j.run > 0 && (active.input != input || plan.as_ref() != Some(&active.plan)))
        {
            issues.push(issue(
                "drift",
                "已绑定的输入或节点依据发生变化，请先核对原件",
            ));
        }
    } else if store.instances.iter().any(|i| i.job == j.id) {
        issues.push(issue("missing", "原实例绑定缺失，禁止按新单办理"));
    }
    let binding = hash((
        "bind",
        job,
        id,
        version,
        &v.digest,
        &input,
        &plan,
        &supplied,
        &j.workflow,
        &j.state,
        &j.phase,
        j.run,
        j.attempt,
    ))?;
    Ok(
        json!({"ok":issues.is_empty(),"binding":binding,"digest":v.digest,"issues":issues,"plan":plan,
        "facts":supplied,"input":input,"job":job,"id":id,"version":version}),
    )
}

fn catalog(store: &Store, s: &Office, ops: &[Value]) -> Value {
    let time = now();
    let approvals = store
        .approvals
        .iter()
        .map(|a| {
            let mut item = json!(a);
            let valid = s.items.iter().find(|j| j.id == a.job).is_some_and(|j| {
                if a.instance.is_some() {
                    j.workflow
                        .as_ref()
                        .is_some_and(|w| w.approval == a.approval)
                } else {
                    a.prior == j.workflow
                        && store.revision(a.id, a.version).is_ok_and(|v| !v.withdrawn)
                }
            });
            item["active"] = json!(a.live(time) && valid);
            item
        })
        .collect::<Vec<_>>();
    let instances = store
        .instances
        .iter()
        .map(|i| {
            let j = s.items.iter().find(|j| j.id == i.job);
            let active = j.filter(|j| {
                j.workflow
                    .as_ref()
                    .is_some_and(|w| w.instance == i.instance)
            });
            let reason = active.and_then(|j| gates::blocked(store, j, ops, time));
            let status = match active {
                None => "superseded",
                Some(j) if j.state == "done" => "done",
                Some(j) if matches!(j.state.as_str(), "running" | "reviewing" | "uncertain") => {
                    &j.state
                }
                Some(_) if reason.is_some() => "blocked",
                Some(j) => &j.state,
            };
            let phase = active.map(gates::stage);
            let operations = ops
                .iter()
                .filter_map(|op| {
                    let f = &op["facts"]["workflow"];
                    (op["job"] == i.job && f["instance"] == i.instance).then(|| {
                        json!({"run":op["run"],"event":op["event"],
                "node":f["node"],"approval":f["approval"],"op":op["id"]})
                    })
                })
                .collect::<Vec<_>>();
            let mut data = json!(i);
            data["approval"] = json!(i.approvals.last());
            data["reason"] = json!(reason);
            data["status"] = json!(status);
            data["phase"] = json!(phase);
            data["node"] = json!(phase.and_then(|p| i.plan.stages.get(p)));
            data["operations"] = json!(operations);
            data
        })
        .collect::<Vec<_>>();
    json!({"templates":store.templates,"approvals":approvals,"instances":instances,"revision":s.revision,
        "example":domain::example(),"branch_example":domain::branch_example(),"parallel_example":domain::parallel_example(),
        "dynamic_example":domain::dynamic_example()})
}

pub(in crate::bootstrap) fn query(
    tx: &dyn Tx,
    epoch: &str,
    bytes: &[u8],
) -> Result<R<Value>, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        area: String,
        body: Read,
    }
    if let Err(reason) = team::filter::strict(bytes) {
        return Ok(Err(reason));
    }
    let Ok(e) = serde_json::from_slice::<Envelope>(bytes) else {
        return Ok(Err("工作流读取字段无效".into()));
    };
    if e.area != "workflow_query" {
        return Ok(Err("请求类型无效".into()));
    }
    let s = Office::get(tx)?;
    let store = Store::load(tx)?;
    Ok(match e.body {
        Read::Catalog {} => {
            if !command_center::order_audit_ok(tx)? {
                return Ok(Err(MISSING.into()));
            }
            Ok(catalog(
                &store,
                &s,
                &command_center::recovery_operations(tx)?,
            ))
        }
        Read::Preview {
            id,
            base,
            definition,
            facts,
        } => preview(&store, &s, id, base, &definition, facts.as_ref()),
        Read::Binding { job, id, version } => binding(&store, &s, epoch, job, id, version),
    })
}
