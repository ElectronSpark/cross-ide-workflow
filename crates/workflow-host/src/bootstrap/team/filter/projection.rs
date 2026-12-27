//! Project allowed rows FIRST, then expose only named scalar columns to the evaluator.
use super::language::Field;
use super::*;

fn schema(kind: &str, actor: u64, read_only: bool) -> Option<Vec<Field>> {
    let f = |name, ty| Field::new(name, ty, &[]);
    let en = |name, choices| Field::new(name, "enum", choices);
    let id = || f("id", "number");
    if actor == antigravity::ACTOR {
        return None;
    }
    if kind == "summary" && actor != 1 {
        return Some(vec![
            id(),
            f("protocol", "number"),
            f("actor", "number"),
            f("version", "number"),
            f("paused", "bool"),
            f("pending", "number"),
        ]);
    }
    if read_only {
        return None;
    }
    Some(match kind {
        "inbox" => vec![
            id(),
            f("version", "number"),
            en("mode", &["notice", "each", "race"]),
            en(
                "phase",
                &[
                    "open",
                    "reserved",
                    "compensating",
                    "released",
                    "ready",
                    "started",
                ],
            ),
            f("summary", "text"),
            f("until", "time"),
            f("expired", "bool"),
        ],
        "decision" => {
            let mut columns = vec![id(), f("revision", "number"), f("deadline", "time")];
            if actor == 1 {
                columns.extend([
                    f("question", "text"),
                    en(
                        "gate",
                        &[
                            "revoked", "invalid", "accepted", "expired", "returned", "pending",
                            "passed",
                        ],
                    ),
                ]);
            }
            columns
        }
        "knowledge" => vec![
            id(),
            en(
                "layer",
                &["project", "decision", "line", "task", "temporary"],
            ),
            f("scope", "text"),
            f("summary", "text"),
            f("expires", "time"),
            f("valid", "bool"),
        ],
        _ if actor != 1 => return None,
        "job" => vec![
            id(),
            f("title", "text"),
            f("group", "number"),
            f("version", "number"),
            en("suggested", &["P0", "P1", "P2", "P3", "P4"]),
            f("base", "number"),
            f("effective", "number"),
            f("held", "bool"),
            en(
                "state",
                &[
                    "queued",
                    "running",
                    "reviewing",
                    "acceptance",
                    "done",
                    "blocked",
                    "returned",
                    "uncertain",
                ],
            ),
            en("phase", &["work", "check", "review"]),
            f("eligible", "bool"),
            f("selected", "bool"),
            f("iteration", "number"),
            en("sprint", &["unmapped", "member", "outside"]),
            f("sprint_id", "number"),
            f("updated", "time"),
        ],
        "plan" => vec![
            f("id", "text"),
            f("title", "text"),
            f("phase", "text"),
            f("source", "text"),
            en(
                "progress",
                &[
                    "planned", "active", "closable", "done", "history", "decision", "deferred",
                    "conflict",
                ],
            ),
        ],
        "design" => vec![
            id(),
            f("title", "text"),
            f("source", "text"),
            f("revision", "number"),
            f("time", "time"),
        ],
        "resource" => vec![
            f("id", "text"),
            f("name", "text"),
            f("title", "text"),
            f("generation", "number"),
            en("state", &["online", "offline"]),
            en("mode", &["logical", "observed", "controlled"]),
            f("capacity", "number"),
            f("held", "number"),
            f("free", "number"),
            f("available", "bool"),
        ],
        _ => return None,
    })
}

pub(in crate::bootstrap) fn sensitive(text: &str) -> bool {
    let folded = text.to_ascii_lowercase();
    [
        "access_token",
        "api_key",
        "api-key",
        "bearer ",
        "workflow_seat",
        "x-workflow-",
        "password=",
        "secret=",
        "secret:",
        "token=",
        "token:",
        "ghp_",
        "-----begin private key",
    ]
    .iter()
    .any(|v| folded.contains(v))
        || folded
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|s| s.starts_with("sk-"))
        || folded
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|s| s.len() >= 64)
}
fn allowed(columns: &[Field], source: &Value) -> Value {
    let mut row = json!({});
    for f in columns {
        let value = &source[f.name];
        if value.as_str().is_some_and(super::sensitive) {
            row[f.name] = Value::Null;
        } else {
            row[f.name] = value.clone();
        }
    }
    row
}

pub(super) struct Snapshot {
    pub fields: Vec<Field>,
    pub rows: Vec<Value>,
    pub version: u64,
}

pub(super) fn load(tx: &dyn Tx, scope: &Scope<'_>, kind: &str) -> Result<Option<Snapshot>, Error> {
    let actor = scope.actor;
    let Some(fields) = schema(kind, actor, scope.read_only) else {
        return Ok(None);
    };
    let team = Team::load(tx)?;
    if actor != 1 && kind != "summary" && !team.inbox.active(actor) {
        return Ok(None);
    }
    let s = Office::get(tx)?;
    let mut rows = Vec::new();
    let mut add = |r: &Value| rows.push(allowed(&fields, r));
    let at = now();
    match kind {
        "summary" => {
            let pending = team.inbox.view(actor, at)["messages"]
                .as_array()
                .ok_or(Error::InvalidData)?
                .iter()
                .filter(|m| {
                    m["expired"] == false
                        && m["recipients"].as_array().is_some_and(|r| {
                            r.iter()
                                .any(|x| x["eligible"] == true && x["taken"] == false)
                        })
                })
                .count();
            add(
                &json!({"id":actor,"actor":actor,"protocol":1,"version":s.revision,"paused":s.paused,"pending":pending}),
            );
        }
        "inbox" | "knowledge" | "decision" => {
            let view = team.view(&s, actor);
            let list = match kind {
                "inbox" => &view["inbox"]["messages"],
                "knowledge" => &view["decisions"]["knowledge"],
                _ => &view["decisions"]["decisions"],
            };
            for row in list.as_array().ok_or(Error::InvalidData)? {
                add(row);
            }
        }
        "resource" => {
            let center = resource_center::view(tx, &s, scope.epoch)?;
            for pool in center["pools"].as_array().ok_or(Error::InvalidData)? {
                let mut item = pool.clone();
                item["id"] = pool["name"].clone();
                item["title"] = pool["name"].clone();
                item["state"] = json!(if pool["available"] == true {
                    "online"
                } else {
                    "offline"
                });
                add(&item);
            }
        }
        "design" => {
            let designs = design::view(tx, &s)?;
            for r in designs["records"].as_array().ok_or(Error::InvalidData)? {
                let latest = r["versions"]
                    .as_array()
                    .and_then(|v| v.last())
                    .ok_or(Error::InvalidData)?;
                add(
                    &json!({"id":r["id"],"source":r["source"],"title":latest["title"],
                    "revision":latest["revision"],"time":latest["time"]}),
                );
            }
        }
        "job" | "plan" => {
            let designs = design::view(tx, &s)?;
            let board = project(tx, &s, &designs)?;
            let plans = portfolio::view(
                tx,
                &s,
                &board,
                &designs,
                if scope.pilot { "pilot" } else { "selfhost" },
            )?;
            if kind == "plan" {
                for row in plans["rows"].as_array().ok_or(Error::InvalidData)? {
                    add(row);
                }
            } else {
                let mut view = json!({"portfolio":plans,"resource_center":resource_center::view(tx,&s,scope.epoch)?});
                attach_advice(&mut view)?;
                let center = &view["resource_center"];
                let queue = center["queue"].as_array().ok_or(Error::InvalidData)?;
                let membership = sprint::membership(tx)?;
                for j in &s.items {
                    let (scope, sprint_id) =
                        membership.get(&j.id).copied().unwrap_or(("unmapped", None));
                    let q = queue
                        .iter()
                        .find(|r| r["job"] == j.id)
                        .unwrap_or(&Value::Null);
                    add(
                        &json!({"id":j.id,"title":j.title,"group":j.group,"version":j.plan.version,
                        "suggested":center["suggestions"][j.id.to_string()],"base":q["base"],"effective":q["effective"],
                        "held":j.plan.held,"state":j.state,"phase":j.phase,"eligible":q["eligible"]==true,
                        "selected":q["selected"]==true,"iteration":j.plan.iteration,"sprint":scope,
                        "sprint_id":sprint_id,"updated":j.updated}),
                    );
                }
            }
        }
        _ => return Ok(None),
    }
    rows.retain(|v| !v["id"].is_null());
    Ok(Some(Snapshot {
        fields,
        rows,
        version: s.revision,
    }))
}
