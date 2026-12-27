//! A delivery is measured against the entire signed baseline, not just the
//! implementation jobs created so far. All external facts are controller records.
use super::*;

const KEY: &str = "delivery";
const TIP: &str = "delivery_tip";
const STAGES: [&str; 3] = ["integration", "verification", "release"];

fn uncovered(
    expected: &[String],
    evidence: &[(String, u64, bool)],
    version: u64,
) -> Option<Vec<String>> {
    if version == 0 || expected.is_empty() {
        return None;
    }
    let mut missing = std::collections::HashSet::with_capacity(expected.len());
    for clause in expected {
        if clause.is_empty() || clause.trim() != clause.as_str() || !missing.insert(clause.as_str())
        {
            return None;
        }
    }
    for (clause, evidence_version, valid) in evidence {
        if *valid && *evidence_version == version {
            missing.remove(clause.as_str());
        }
    }
    Some(
        expected
            .iter()
            .filter(|clause| missing.contains(clause.as_str()))
            .cloned()
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
#[allow(dead_code)]
enum Wire {
    #[serde(rename = "delivery_scope")]
    Scope {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        check_id: String,
        group: u64,
        integration: bool,
        release: bool,
        reason: String,
    },
    #[serde(rename = "delivery_evidence")]
    Evidence {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        check_id: String,
        group: u64,
        attempt: u64,
        run: u64,
        stage: String,
        reference: String,
        evidence: String,
    },
    #[serde(rename = "delivery_revoke")]
    Revoke {
        id: u64,
        revision: u64,
        digest: String,
        card: String,
        check_id: String,
        group: u64,
        proof: u64,
        reason: String,
    },
}

pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Wire,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "交付字段缺失、重复或无效".into())
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Binding {
    design: u64,
    revision: u64,
    digest: String,
    card: String,
    check_id: String,
    group: u64,
    approval: u64,
}

impl Binding {
    fn read(scope: &Value, card: &Value) -> Option<Self> {
        Some(Self {
            design: scope["id"].as_u64()?,
            revision: scope["revision"].as_u64()?,
            digest: scope["digest"].as_str()?.into(),
            card: card["id"].as_str()?.into(),
            check_id: card["check_id"].as_str()?.into(),
            group: card["group"].as_u64()?,
            approval: card["approval"].as_u64()?,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    integration: bool,
    release: bool,
    reason: String,
    time: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revocation {
    reason: String,
    time: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    id: u64,
    stage: String,
    attempt: u64,
    run: u64,
    previous: Option<u64>,
    reference: String,
    evidence: String,
    sha256: String,
    time: u64,
    revoked: Option<Revocation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    binding: Binding,
    scope: Scope,
    proofs: Vec<Proof>,
}

type Rows = BTreeMap<u64, Row>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    rows: Rows,
    digest: String,
}

fn hash(data: &impl Serialize) -> Result<String, Error> {
    let bytes = serde_json::to_vec(data).map_err(|_| Error::InvalidData)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn load(tx: &dyn Tx) -> Result<Rows, Error> {
    let tip = tx.get("office", TIP)?;
    let Some(data) = tx.get("office", KEY)? else {
        if tip.is_some() {
            return Err(Error::InvalidData);
        }
        return Ok(Rows::new());
    };
    let book: Book = serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
    if book.rows.is_empty()
        || tip.as_deref() != Some(book.digest.as_bytes())
        || hash(&book.rows)? != book.digest
        || book
            .rows
            .iter()
            .any(|(&id, row)| id != row.binding.group || id == 0)
    {
        return Err(Error::InvalidData);
    }
    Ok(book.rows)
}

fn save(tx: &mut dyn Tx, rows: Rows) -> Result<(), Error> {
    // Restoring only an old document must not reactivate a revoked proof.
    let book = Book {
        digest: hash(&rows)?,
        rows,
    };
    tx.put("office", TIP, book.digest.as_bytes().to_vec())?;
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(&book).map_err(|_| Error::InvalidData)?,
    )
}

impl Row {
    fn stages(&self) -> impl Iterator<Item = &'static str> {
        STAGES.into_iter().filter(|&stage| match stage {
            "integration" => self.scope.integration,
            "release" => self.scope.release,
            _ => true,
        })
    }

    // Each proof names its immediate predecessor. A new check cannot silently
    // revalidate an old release when a prior integration or check is revoked.
    fn live(&self, job: &Job) -> Vec<&Proof> {
        let mut live = Vec::new();
        let mut previous = None;
        for stage in self.stages() {
            let Some(proof) = self.proofs.iter().find(|p| {
                p.stage == stage
                    && p.revoked.is_none()
                    && p.previous == previous
                    && p.attempt == job.attempt
                    && p.run == job.run
            }) else {
                break;
            };
            previous = Some(proof.id);
            live.push(proof);
        }
        live
    }
}

fn accepted(tx: &dyn Tx, job: &Job, operations: &[Value]) -> Result<Option<u64>, Error> {
    if job.state != "done"
        || job.plan.cancelled
        || job.group != job.id
        || job.run == 0
        || job.attempt == 0
        || job.binding.is_none()
        || job.candidate.trim().is_empty()
    {
        return Ok(None);
    }
    let mut receipts = operations.iter().filter(|op| {
        op["event"] == "accepted"
            && op["job"] == job.id
            && op["group"] == job.group
            && op["attempt"] == job.attempt
            && op["run"] == job.run
            && op["phase"] == "review"
    });
    let Some(receipt) = receipts.next() else {
        return Ok(None);
    };
    let Some(key) = receipt["facts"]["request"].as_str() else {
        return Ok(None);
    };
    let Some(data) = tx.get("web_requests", key)? else {
        return Ok(None);
    };
    let request: Value = serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
    if receipts.next().is_some()
        || request["op"] != "accept"
        || request["request"] != key
        || request["id"] != job.id
        || request["attempt"] != job.attempt
        || request["run"] != job.run
    {
        return Ok(None);
    }
    Ok(receipt["id"].as_u64())
}

fn text(b: &Value, field: &str, max: usize) -> R<String> {
    b[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0') && s.chars().count() <= max)
        .map(str::to_owned)
        .ok_or_else(|| format!("请核对 {field}，最多 {max} 字"))
}

fn change(rows: &mut Rows, binding: Binding, job: &Job, b: &Value, number: u64) -> R<Value> {
    let time = now();
    let group = binding.group;
    if b["op"] == "delivery_scope" {
        if rows.contains_key(&group) {
            return Err("本条适用性已核定，不可覆盖".into());
        }
        let scope = Scope {
            integration: b["integration"].as_bool().ok_or("请核定集成适用性")?,
            release: b["release"].as_bool().ok_or("请核定发布适用性")?,
            reason: text(b, "reason", 500)?,
            time,
        };
        rows.insert(
            group,
            Row {
                binding,
                scope,
                proofs: vec![],
            },
        );
        return Ok(json!({"group":group}));
    }
    let row = rows
        .get(&group)
        .filter(|r| r.binding == binding)
        .ok_or("请核对本条适用性与当前基线")?;
    if b["op"] == "delivery_revoke" {
        let proof = positive(b, "proof")?;
        let reason = text(b, "reason", 500)?;
        let original = rows
            .get_mut(&group)
            .and_then(|r| {
                r.proofs
                    .iter_mut()
                    .find(|p| p.id == proof && p.revoked.is_none())
            })
            .ok_or("未找到本条有效原证")?;
        original.revoked = Some(Revocation { reason, time });
        return Ok(json!({"group":group,"proof":proof,"revoked":true}));
    }
    let live = row.live(job);
    let stage = row
        .stages()
        .nth(live.len())
        .ok_or("本条已覆盖，不能重复登记")?;
    if b["op"] != "delivery_evidence"
        || b["stage"] != stage
        || b["attempt"] != job.attempt
        || b["run"] != job.run
    {
        return Err("请核对当前尝试、操作号与应补证阶段".into());
    }
    let reference = text(b, "reference", 200)?;
    let evidence = text(b, "evidence", 2000)?;
    if rows
        .values()
        .flat_map(|r| &r.proofs)
        .any(|p| p.reference == reference)
    {
        return Err("证据引用已登记，请定位到本次原件的独立条目".into());
    }
    let proof = Proof {
        id: number,
        stage: stage.into(),
        attempt: job.attempt,
        run: job.run,
        previous: live.last().map(|p| p.id),
        sha256: format!("{:x}", Sha256::digest(evidence.as_bytes())),
        reference,
        evidence,
        time,
        revoked: None,
    };
    rows.get_mut(&group).ok_or("缺少原条款")?.proofs.push(proof);
    Ok(json!({"group":group,"proof":number,"stage":stage}))
}

pub(super) fn apply(tx: &mut dyn Tx, s: &Office, b: &Value) -> Result<R<Value>, Error> {
    let (Some(id), Some(rev)) = (b["id"].as_u64(), b["revision"].as_u64()) else {
        return Ok(Err("请指定本版设计".into()));
    };
    let scope = match design::implementation_scope(tx, s, id, rev)? {
        Ok(v) if v["read_only"] == false && v["digest"] == b["digest"] => v,
        _ => return Ok(Err("非当前有效的实施基线".into())),
    };
    let Some(binding) = scope["cards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["state"] == "created"
                && c["id"] == b["card"]
                && c["check_id"] == b["check_id"]
                && c["group"] == b["group"]
        })
        .and_then(|c| Binding::read(&scope, c))
    else {
        return Ok(Err("条款、验收编号与执行原单不匹配".into()));
    };
    let Some(job) = s
        .items
        .iter()
        .find(|j| j.id == binding.group && j.id == j.group)
    else {
        return Ok(Err("缺少执行原单".into()));
    };
    if b["op"] != "delivery_revoke" && (job.plan.cancelled || !command_center::order_audit_ok(tx)?)
    {
        return Ok(Err("请核对取消状态与操作原件".into()));
    }
    if b["op"] == "delivery_evidence"
        && (accepted(tx, job, &command_center::recovery_operations(tx)?)?.is_none()
            || !engine::delivery_joint(tx, job)?)
    {
        return Ok(Err("须先核实签收及宿主联合原件".into()));
    }
    let mut rows = load(tx)?;
    let number = s.revision.checked_add(1).ok_or(Error::SequenceExhausted)?;
    let result = change(&mut rows, binding, job, b, number);
    if result.is_ok() {
        save(tx, rows)?;
    }
    Ok(result)
}

struct Projection<'a> {
    tx: &'a dyn Tx,
    office: &'a Office,
    rows: Rows,
    operations: Vec<Value>,
}

impl Projection<'_> {
    fn card(&self, scope: &Value, card: &mut Value) -> Result<(), Error> {
        let group = card["group"].as_u64();
        let job = self
            .office
            .items
            .iter()
            .find(|j| Some(j.id) == group && j.group == j.id);
        let stored = group.and_then(|id| self.rows.get(&id));
        let bound = stored.filter(|r| Binding::read(scope, card).as_ref() == Some(&r.binding));
        let current = scope["read_only"] == false && card["state"] == "created";
        let mut receipt = None;
        let mut joint = false;
        let mut live = Vec::new();
        if let Some(j) = job {
            receipt = accepted(self.tx, j, &self.operations)?;
            joint = receipt.is_some() && engine::delivery_joint(self.tx, j)?;
            if current
                && joint
                && let Some(row) = bound
            {
                live = row.live(j);
            }
        }
        card["attempt"] = json!(job.map(|j| j.attempt));
        card["run"] = json!(job.map(|j| j.run));
        card["cancelled"] = json!(job.is_some_and(|j| j.plan.cancelled));
        card["signed"] = json!(receipt.is_some());
        card["acceptance"] = json!(receipt);
        card["joint"] = json!(joint);
        card["scope"] = json!(stored.map(|r| &r.scope));
        card["proofs"] = json!(
            stored
                .into_iter()
                .flat_map(|r| &r.proofs)
                .map(|proof| {
                    let mut row = json!(proof);
                    row["valid"] = json!(live.iter().any(|p| p.id == proof.id));
                    row
                })
                .collect::<Vec<_>>()
        );
        for stage in STAGES {
            card[stage] = json!(match bound {
                None => "pending",
                Some(r) if !r.stages().any(|s| s == stage) => "not_applicable",
                Some(_) if live.iter().any(|p| p.stage == stage) => "recorded",
                Some(_) => "required",
            });
        }
        card["covered"] =
            json!(current && joint && bound.is_some_and(|r| live.len() == r.stages().count()));
        Ok(())
    }

    fn baseline(&self, scope: &Value) -> Result<Value, Error> {
        let mut cards = scope["cards"]
            .as_array()
            .cloned()
            .ok_or(Error::InvalidData)?;
        let mut expected = Vec::new();
        let mut evidence = Vec::new();
        let mut closed = false;
        let mut integrated = !cards.is_empty() && scope["read_only"] == false;
        for c in &mut cards {
            self.card(scope, c)?;
            let clause = c["clause"]
                .as_str()
                .or_else(|| c["id"].as_str())
                .ok_or(Error::InvalidData)?;
            let group = c["group"].as_u64();
            closed |= group.is_some_and(|g| self.office.board.closed.contains(&g));
            integrated &= c["joint"] == true
                && matches!(
                    c["integration"].as_str(),
                    Some("recorded" | "not_applicable")
                );
            expected.push(clause.to_owned());
            if let Some(row) = group.and_then(|g| self.rows.get(&g)) {
                evidence.push((
                    clause.to_owned(),
                    row.binding.revision,
                    c["covered"] == true,
                ));
            }
        }
        let missing = uncovered(
            &expected,
            &evidence,
            scope["revision"].as_u64().unwrap_or_default(),
        );
        let closable = missing.as_ref().is_some_and(Vec::is_empty)
            && integrated
            && scope["read_only"] == false;
        let missing = missing.unwrap_or_else(|| expected.clone());
        let covered: Vec<_> = expected.iter().filter(|c| !missing.contains(c)).collect();
        Ok(
            json!({"id":scope["id"],"revision":scope["revision"],"digest":scope["digest"],"job":scope["job"],
            "read_only":scope["read_only"],"error":scope["error"],"cards":cards,
            "expected":expected,"covered":covered,"missing":missing,"integrated":integrated,
            "closable":closable,"conflict":closed&&!closable}),
        )
    }
}

/// Only the controller receives the evidence projection. Missing links on a
/// known implementation job must never fall back to the legacy close rule.
pub(super) fn decorate(
    tx: &dyn Tx,
    s: &Office,
    design: &Value,
    board: &mut Value,
) -> Result<(), Error> {
    let mut deliveries = Vec::new();
    let mut index = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    let rows = load(tx)?;
    let operations = if !rows.is_empty() || s.items.iter().any(|j| j.origin.starts_with("实施 · "))
    {
        if command_center::order_audit_ok(tx)? {
            command_center::recovery_operations(tx)?
        } else {
            vec![]
        }
    } else {
        vec![]
    };
    let ctx = Projection {
        tx,
        office: s,
        rows,
        operations,
    };
    for scope in design["records"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|r| r["versions"].as_array().into_iter().flatten())
        .filter_map(|v| v.get("implementation"))
    {
        let baseline = ctx.baseline(scope)?;
        for group in baseline["cards"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["group"].as_u64())
        {
            if index.insert(group, deliveries.len()).is_some() {
                conflicts.insert(group);
            }
        }
        deliveries.push(baseline);
    }
    for goal in board["goals"].as_array_mut().ok_or(Error::InvalidData)? {
        let group = goal["group"].as_u64().ok_or(Error::InvalidData)?;
        if let Some(&i) = index.get(&group)
            && !conflicts.contains(&group)
        {
            let row = &deliveries[i];
            for field in ["expected", "covered", "missing", "integrated", "closable"] {
                goal[field] = row[field].clone();
            }
            goal["delivery"] =
                json!({"id":row["id"],"revision":row["revision"],"digest":row["digest"]});
            goal["conflict"] = json!(goal["closed"] == true && row["closable"] != true);
        } else if conflicts.contains(&group)
            || ctx.rows.contains_key(&group)
            || s.items
                .iter()
                .any(|j| j.group == group && j.origin.starts_with("实施 · "))
        {
            goal["conflict"] = json!(true);
            goal["closable"] = json!(false);
            goal["integrated"] = json!(false);
            goal["missing"] = goal["expected"].clone();
            goal["covered"] = json!([]);
        }
    }
    board["deliveries"] = Value::Array(deliveries);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_store::MemoryLedger;

    #[test]
    fn clauses_keep_baseline_order_and_require_current_valid_records() {
        let target = ["C2".to_owned(), "C1".to_owned(), "C10".to_owned()];
        let records = [
            ("C2".to_owned(), 1, true),
            ("C2".to_owned(), 2, false),
            ("C1".to_owned(), 2, true),
            ("C1".to_owned(), 2, true),
            ("C3".to_owned(), 2, true),
        ];
        assert_eq!(uncovered(&target, &records, 2).unwrap(), ["C2", "C10"]);
        assert!(uncovered(&target, &records, 0).is_none());
        for invalid in [
            vec![],
            vec!["".to_owned()],
            vec![" C2".to_owned()],
            vec!["C1".to_owned(), "C1".to_owned()],
        ] {
            assert!(uncovered(&invalid, &records, 2).is_none());
        }
    }

    #[test]
    fn old_document_cannot_revive_a_withdrawn_check() {
        let db = MemoryLedger::default();
        let job = Job {
            id: 2,
            group: 2,
            attempt: 1,
            run: 42,
            ..Job::default()
        };
        let binding = || Binding {
            design: 1,
            revision: 1,
            digest: "a".repeat(64),
            card: "D1-v1-C1".into(),
            check_id: "A1".into(),
            group: 2,
            approval: 5,
        };
        let old = db
            .transact(|tx| {
                let mut rows = load(tx)?;
                change(
                    &mut rows,
                    binding(),
                    &job,
                    &json!({"op":"delivery_scope","reason":"local text",
                "integration":false, "release":false}),
                    16,
                )
                .unwrap();
                change(
                    &mut rows,
                    binding(),
                    &job,
                    &json!({"op":"delivery_evidence","attempt":1,
                "run":42,"stage":"verification","reference":"case-21","evidence":"passed"}),
                    17,
                )
                .unwrap();
                save(tx, rows)?;
                tx.get("office", KEY)?.ok_or(Error::InvalidData)
            })
            .unwrap();
        db.transact(|tx| {
            let mut rows = load(tx)?;
            assert_eq!(rows[&2].live(&job).len(), 1);
            change(
                &mut rows,
                binding(),
                &job,
                &json!({"op":"delivery_revoke",
                "proof":17,"reason":"bad source"}),
                18,
            )
            .unwrap();
            save(tx, rows)
        })
        .unwrap();
        db.transact(|tx| {
            assert!(load(tx)?[&2].live(&job).is_empty());
            tx.put("office", KEY, old)?;
            assert!(matches!(load(tx), Err(Error::InvalidData)));
            Ok(())
        })
        .unwrap();
    }
}
