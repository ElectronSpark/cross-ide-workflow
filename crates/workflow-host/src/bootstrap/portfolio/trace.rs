//! Reviewed references for provenance only. Never feed plan_progress or scheduling.
use super::*;

type Fingerprints = BTreeMap<u64, String>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    job: u64,
    plan: String,
    #[serde(default)]
    design: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    group: u64,
    hash: String,
    kind: String,
    links: Vec<Target>,
    note: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    confirmed: BTreeMap<u64, Reference>,
    log: Vec<Value>,
}

fn journal(tx: &dyn Tx) -> Result<Journal, Error> {
    tx.get("office", "plan_traces")?
        .map(|b| serde_json::from_slice(&b).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn manifest() -> Result<Vec<Reference>, Error> {
    serde_json::from_str(include_str!(
        "../../../../../docs/design/trace-register.json"
    ))
    .map_err(|_| Error::InvalidData)
}

pub(super) fn expected(kind: &str) -> Result<BTreeSet<u64>, Error> {
    Ok(manifest()?
        .iter()
        .filter(|r| r.kind == kind)
        .map(|r| r.group)
        .collect())
}

fn permitted(rows: &[Value], plan: &str) -> bool {
    plan != "S7D"
        && rows
            .iter()
            .any(|r| r["id"] == plan && !matches!(r["phase"].as_str(), Some("待议" | "延期")))
}

fn registered(rows: &[Value], group: u64) -> bool {
    rows.iter().any(|r| {
        r["groups"]
            .as_array()
            .is_some_and(|v| v.iter().any(|n| n == group))
            || r["registration"]["items"]
                .as_array()
                .is_some_and(|v| v.iter().any(|e| e["id"] == group))
    })
}

fn matched(fps: &Fingerprints, entries: &[Reference]) -> bool {
    entries
        .iter()
        .filter(|e| e.kind == "history" && fps.get(&e.group) == Some(&e.hash))
        .map(|e| e.group)
        .collect::<BTreeSet<_>>()
        .len()
        >= 2
}

fn lines(r: &Reference) -> Vec<Value> {
    r.links.iter().map(|link| json!({"group":r.group,"job":link.job,"plan":link.plan,"design":link.design,"kind":r.kind,"note":r.note})).collect()
}

fn allowed(r: &Reference, s: &Office, rows: &[Value], history: &Value, fps: &Fingerprints) -> bool {
    let ids: Vec<_> = s
        .items
        .iter()
        .filter(|j| j.group == r.group)
        .map(|j| j.id)
        .collect();
    if fps.get(&r.group) != Some(&r.hash)
        || ids.first() != Some(&r.group)
        || ids.len() != ids.iter().collect::<BTreeSet<_>>().len()
        || !ids.iter().copied().eq(r.links.iter().map(|t| t.job))
        || registered(rows, r.group)
    {
        return false;
    }
    r.links.iter().all(|t| {
        if r.kind == "independent" {
            return t.plan.is_empty() && t.design.is_none();
        }
        permitted(rows, &t.plan)
            && match t.design {
                None => r.kind != "followup",
                Some(id) => {
                    r.kind == "followup"
                        && history["items"].as_array().is_some_and(|records| {
                            records.iter().any(|d| {
                                d["id"] == id
                                    && d["status"] == "pending"
                                    && d["source"] == format!("followup/{}", t.plan)
                            })
                        })
                }
            }
    })
}

struct Preview {
    fingerprints: Fingerprints,
    pending: Vec<Reference>,
    traces: Vec<Value>,
    conflicts: Vec<String>,
    manual: BTreeSet<u64>,
    scoped: bool,
}

fn inspect(
    s: &Office,
    rows: &[Value],
    history: &Value,
    ledger: &Journal,
    manifest: &[Reference],
) -> Preview {
    let groups: BTreeSet<_> = s.items.iter().map(|j| j.group).collect();
    let fingerprints: Fingerprints = groups
        .iter()
        .filter_map(|&g| supplement::fingerprint(s, g).map(|f| (g, f)))
        .collect();
    let scoped = matched(&fingerprints, manifest);
    let mut out = Preview {
        fingerprints,
        pending: vec![],
        traces: vec![],
        conflicts: vec![],
        manual: BTreeSet::new(),
        scoped,
    };
    let mut reserved = BTreeSet::new();
    if scoped {
        for r in manifest {
            let g = r.group;
            if !reserved.insert(g) {
                out.conflicts.push(format!("目标 #{g} 重复登记"));
                continue;
            }
            if !allowed(r, s, rows, history, &out.fingerprints) {
                out.conflicts
                    .push(format!("目标 #{g} 缺件、内容或归属有变化，请回查原单"));
            } else if !ledger.confirmed.contains_key(&g) {
                out.pending.push(r.clone());
            }
        }
    }
    for (&g, r) in &ledger.confirmed {
        if r.group != g
            || !allowed(r, s, rows, history, &out.fingerprints)
            || (r.kind != "manual" && !manifest.contains(r))
            || (r.kind == "manual" && reserved.contains(&g))
        {
            out.conflicts
                .push(format!("目标 #{g} 已确认的追溯与原件不符"));
        } else {
            out.traces.extend(lines(r));
        }
    }
    for g in groups {
        if !reserved.contains(&g)
            && !ledger.confirmed.contains_key(&g)
            && !registered(rows, g)
            && out.fingerprints.contains_key(&g)
        {
            out.manual.insert(g);
        }
    }
    out
}

fn digest(pending: &[Reference]) -> Result<String, Error> {
    let b = serde_json::to_vec(pending).map_err(|_| Error::InvalidData)?;
    Ok(format!("{:x}", Sha256::digest(b)))
}

// Run the real matcher on a small in-memory register. No transaction or
// command handle is available here. Require a clean positive control first.
fn examples(s: &Office, rows: &[Value], history: &Value, refs: &[Reference]) -> Option<Value> {
    let sample = refs
        .iter()
        .find(|r| r.kind == "history" && r.links.iter().any(|t| t.plan != r.links[0].plan))?;
    let anchor = refs
        .iter()
        .find(|r| r.kind == "history" && r.group != sample.group)?;
    let g = sample.group;
    let mut subset = vec![sample.clone(), anchor.clone()];
    let mut journal = Journal::default();
    journal.confirmed.insert(g, sample.clone());
    let trial = |book: &Journal, entries: &[Reference]| inspect(s, rows, history, book, entries);
    let baseline = trial(&journal, &subset);
    if !baseline.scoped || !baseline.conflicts.is_empty() || baseline.traces != lines(sample) {
        return None;
    }
    let omitted = trial(&Journal::default(), &subset);
    subset.push(sample.clone());
    let duplicate = trial(&journal, &subset);
    subset.pop();
    let root = sample.links.first()?;
    let child = journal
        .confirmed
        .get_mut(&g)?
        .links
        .iter_mut()
        .find(|t| t.plan != root.plan)?;
    let (job, plan) = (child.job, child.plan.clone());
    child.plan.clone_from(&root.plan);
    let wrong = trial(&journal, &subset);
    Some(json!({"group":g,"job":job,"from":plan,"to":root.plan,
        "omission":omitted.pending.contains(sample) && omitted.traces.is_empty() && omitted.conflicts.is_empty(),
        "duplicate":duplicate.conflicts.len()==1,
        "wrong":wrong.conflicts.len()==1 && wrong.traces.is_empty()}))
}

pub(super) fn view(
    tx: &dyn Tx,
    s: &Office,
    rows: &[Value],
    history: &mut Value,
    linked: &mut BTreeSet<u64>,
) -> Result<Value, Error> {
    let book = journal(tx)?;
    let refs = manifest()?;
    let preview = inspect(s, rows, history, &book, &refs);
    let probes = if preview.scoped && preview.conflicts.is_empty() {
        examples(s, rows, history, &refs)
    } else {
        None
    };
    for row in &preview.traces {
        let g = row["group"].as_u64().ok_or(Error::InvalidData)?;
        linked.insert(g);
        if let Some(entry) = history
            .get_mut("goals")
            .and_then(Value::as_array_mut)
            .and_then(|a| {
                a.iter_mut()
                    .find(|e| e["id"] == g && e["status"] == "unlinked")
            })
        {
            entry["status"] = json!("traced");
        }
    }
    Ok(
        json!({"fingerprints":preview.fingerprints,"manual":preview.manual,
        "scoped":preview.scoped,"traces":preview.traces,"conflicts":preview.conflicts,
        "pending":preview.pending.iter().flat_map(lines).collect::<Vec<_>>(),
        "digest":digest(&preview.pending)?,"checks":[],"events":book.log,"probes":probes}),
    )
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Update {
    Trace {
        plan: String,
        group: u64,
        digest: String,
        reason: String,
    },
    TraceBatch {
        digest: String,
        reason: String,
    },
    Untrace {
        group: u64,
        digest: String,
        reason: String,
    },
}
pub(crate) fn check_call(bytes: &[u8]) -> R<()> {
    team::filter::strict(bytes)?;
    #[derive(Deserialize)]
    struct Body {
        body: Update,
    }
    let command: Body = serde_json::from_slice(bytes).map_err(|_| "追溯字段重复或格式无效")?;
    let reason = match command.body {
        Update::Trace { reason, .. }
        | Update::TraceBatch { reason, .. }
        | Update::Untrace { reason, .. } => reason,
    };
    if reason.trim().is_empty() || reason.chars().count() > 512 {
        return Err("请填写不超过 512 字的追溯依据".into());
    }
    Ok(())
}

pub(super) fn protected(tx: &dyn Tx, s: &Office, group: u64) -> Result<bool, Error> {
    if journal(tx)?.confirmed.contains_key(&group) {
        return Ok(true);
    }
    let refs = manifest()?;
    if !refs.iter().any(|r| r.group == group) {
        return Ok(false);
    }
    let fps = refs
        .iter()
        .filter_map(|r| supplement::fingerprint(s, r.group).map(|f| (r.group, f)))
        .collect();
    Ok(matched(&fps, &refs))
}

pub(super) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    b: &Value,
    links: &Links,
) -> Result<R<Value>, Error> {
    apply_reviewed(tx, s, b, links, &manifest()?)
}

fn apply_reviewed(
    tx: &mut dyn Tx,
    s: &Office,
    b: &Value,
    links: &Links,
    reviewed: &[Reference],
) -> Result<R<Value>, Error> {
    let mut book = journal(tx)?;
    let design = design::view(tx, s)?;
    let history = history::view(s, links, &design, "review")?;
    let mut rows = catalog(s);
    let transfers = command_center::transfers(tx)?;
    for row in &mut rows {
        let plan = row["id"].as_str().ok_or(Error::InvalidData)?;
        let mut groups = links.active.get(plan).cloned().unwrap_or_default();
        let reg = delta::preview(plan, &groups, s, &transfers)?;
        for n in supplement::supplements(s, plan, links)? {
            groups.insert(n["group"].as_u64().ok_or(Error::InvalidData)?);
        }
        row["groups"] = json!(groups);
        row["registration"] = reg;
    }
    let preview = inspect(s, &rows, &history, &book, reviewed);
    let change: Update = serde_json::from_value(b.clone()).map_err(|_| Error::InvalidData)?;
    let invalid = || Ok(Err("预览、原件或归属已变，请重新核对".to_string()));
    let (records, reason, remove) = match change {
        Update::TraceBatch {
            digest: pin,
            reason,
        } => {
            if !preview.conflicts.is_empty()
                || preview.pending.is_empty()
                || digest(&preview.pending)? != pin
            {
                return invalid();
            }
            (preview.pending, reason, false)
        }
        Update::Trace {
            group,
            plan,
            digest: hash,
            reason,
        } => {
            if !preview.manual.contains(&group) || !permitted(&rows, &plan) {
                return invalid();
            }
            let links = s
                .items
                .iter()
                .filter(|j| j.group == group)
                .map(|j| Target {
                    job: j.id,
                    plan: plan.clone(),
                    design: None,
                })
                .collect();
            let r = Reference {
                group,
                hash,
                links,
                kind: "manual".into(),
                note: reason.trim().to_owned(),
            };
            if !allowed(&r, s, &rows, &history, &preview.fingerprints) {
                return invalid();
            }
            (vec![r], reason, false)
        }
        Update::Untrace {
            group,
            digest: hash,
            reason,
        } => {
            let Some(r) = book.confirmed.get(&group) else {
                return invalid();
            };
            if r.hash != hash || preview.fingerprints.get(&group) != Some(&hash) {
                return invalid();
            }
            (vec![r.clone()], reason, true)
        }
    };
    let groups: Vec<_> = records.iter().map(|r| r.group).collect();
    book.log.push(
        json!({"op":b["op"],"groups":groups,"records":records,"reason":reason.trim(),"time":now()}),
    );
    for record in records {
        if remove {
            book.confirmed.remove(&record.group);
        } else {
            book.confirmed.insert(record.group, record);
        }
    }
    tx.put(
        "office",
        "plan_traces",
        serde_json::to_vec(&book).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(json!({"groups":groups,"dispatched":false})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn originals() -> (Office, Vec<Value>, Vec<Reference>) {
        let mut s = Office::default();
        for (id, group) in [(1, 1), (2, 1), (3, 3), (4, 4)] {
            s.items.push(Job {
                id,
                group,
                title: "Title".into(),
                detail: "Evidence".into(),
                ..Default::default()
            });
        }
        let records = [1, 3, 4].map(|group| Reference {
            group,
            hash: supplement::fingerprint(&s, group).unwrap(),
            kind: "history".into(),
            links: s
                .items
                .iter()
                .filter(|j| j.group == group)
                .map(|j| Target {
                    job: j.id,
                    plan: if j.id == 2 { "S7B" } else { "S7A" }.into(),
                    design: None,
                })
                .collect(),
            note: "Evidence".into(),
        });
        let rows = catalog(&s);
        (s, rows, records.to_vec())
    }

    #[test]
    fn read_only_examples_need_good_originals_and_catch_three_specific_faults() {
        let (mut s, rows, refs) = originals();
        let expected = json!({"group":1,"job":2,"from":"S7B","to":"S7A",
            "omission":true,"duplicate":true,"wrong":true});
        for _ in 0..2 {
            assert_eq!(
                examples(&s, &rows, &Value::Null, &refs),
                Some(expected.clone())
            );
        }
        s.items[1].detail.push('!');
        assert!(examples(&s, &rows, &Value::Null, &refs).is_none());
    }

    #[test]
    fn child_drift_and_an_existing_delivery_cannot_hide_behind_the_root() {
        let (mut s, mut rows, refs) = originals();
        let mut journal = Journal::default();
        let p = inspect(&s, &rows, &Value::Null, &journal, &refs);
        assert!(p.scoped && p.conflicts.is_empty());
        assert_eq!(p.pending.len(), 3);
        journal.confirmed.insert(1, refs[0].clone());
        let active = inspect(&s, &rows, &Value::Null, &journal, &refs);
        assert_eq!(active.traces[1]["plan"], "S7B");
        assert_eq!(active.traces[1]["job"], 2);
        assert_ne!(
            digest(&active.pending).unwrap(),
            digest(&p.pending).unwrap()
        );
        s.items[1].detail.push('!');
        let changed = inspect(&s, &rows, &Value::Null, &journal, &refs);
        assert!(!changed.conflicts.is_empty() && changed.traces.is_empty());
        s.items.remove(1);
        rows[0]["groups"] = json!([3]);
        let missing = inspect(&s, &rows, &Value::Null, &journal, &refs);
        assert_eq!(missing.pending.len(), 1);
        assert_eq!(missing.pending[0].group, 4);
    }

    #[test]
    fn batch_digest_and_removal_are_atomic_and_never_modify_links() {
        let (s, _, refs) = originals();
        let led = workflow_store::MemoryLedger::default();
        let links = Links::default();
        let body = json!({"op":"trace_batch","reason":"verify","digest":digest(&refs).unwrap()});
        let mut stale = s.clone();
        stale.items[1].detail = "other".into();
        led.transact(|tx| {
            assert!(apply_reviewed(tx, &stale, &body, &links, &refs)?.is_err());
            assert!(journal(tx)?.confirmed.is_empty());
            let ok = apply_reviewed(tx, &s, &body, &links, &refs)?.unwrap();
            assert_eq!(ok["dispatched"], false);
            assert!(apply_reviewed(tx, &s, &body, &links, &refs)?.is_err());
            let book = journal(tx)?;
            assert_eq!(book.log.len(), 1);
            assert_eq!(book.confirmed.len(), 3);
            let undo = json!({"op":"untrace","group":1,"digest":refs[0].hash,"reason":"withdraw"});
            assert!(apply_reviewed(tx, &s, &undo, &links, &refs)?.is_ok());
            assert_eq!(journal(tx)?.confirmed.len(), 2);
            assert!(tx.get("office", "plan_links")?.is_none());
            assert!(tx.get("office", "v1")?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn no_project_inference_from_one_match_or_equal_titles() {
        let (mut s, rows, refs) = originals();
        s.items.truncate(2);
        let only_one = inspect(&s, &rows, &Value::Null, &Journal::default(), &refs);
        assert!(!only_one.scoped && only_one.pending.is_empty() && only_one.conflicts.is_empty());
        assert_eq!(only_one.manual, BTreeSet::from([1]));
        assert!(!permitted(&rows, "AG-CONFIG-01") && !permitted(&rows, "S7D"));
        let declared = manifest().unwrap();
        let mut ids = BTreeSet::new();
        for r in declared {
            assert!(ids.insert(r.group));
            assert_eq!(r.links.first().unwrap().job, r.group);
            assert_eq!(r.hash.len(), 64);
            assert!(r.links.iter().all(|t| t.plan != "S7D"));
        }
    }
}
