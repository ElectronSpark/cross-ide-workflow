use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use workflow_application::model_policy::{self, Complexity, Conditions, Effective, Role};

#[path = "preflight.rs"]
mod preflight;

const ASTRA: &str = "gpt-6.3-astra";
const SOL: &str = "gpt-6.2-sol";
const DEEPSEEK: &str = "deepseek-v4-pro";
const ROLE_POLICY: u64 = 2;
const DETACH_REASON: &str = "自然观察期已结束，核对原制作操作并保留待结费用";
const FALLBACK_REASON: &str = "原制作费用待结，沿原单用 Codex 制作、自检及独验";

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn one<T>(mut list: impl Iterator<Item = T>) -> Option<T> {
    let first = list.next()?;
    list.next().is_none().then_some(first)
}

fn wait(reason: &str) -> Value {
    json!({"wait":reason})
}

fn team(area: &str, body: Value) -> Value {
    json!({"api":"team","area":area,"body":body})
}

fn command(op: &str, job: &Value, reason: Value) -> Value {
    json!({"api":"command","body":{"op":op,"id":job["id"],"attempt":job["attempt"],
        "run":job["run"],"reason":reason}})
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn digest(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn session(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    (id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        && id.bytes().any(|b| b.is_ascii_hexdigit() && b != b'0'))
    .then(|| id.to_ascii_lowercase())
}

struct FirstMaker {
    version: u64,
    paid: bool,
    allow_failover: bool,
    standardize: bool,
    force_codex: bool,
}

// The queue and the voter must agree before either moves a new original.
// No grant is created here. The host still binds the roles and checks the
// actual executables at reservation time.
fn first_maker(
    models: &Value,
    policy: &Value,
    rule: &Value,
    complexity: Complexity,
) -> Result<FirstMaker, &'static str> {
    let version = models["version"].as_u64().ok_or("缺少模型策略版本")?;
    let model = one(rows(&models["jobs"])
        .iter()
        .filter(|r| r["job"] == rule["id"]))
    .ok_or("缺少该工单的模型策略")?;
    let mut effective: Effective =
        serde_json::from_value(model["effective"].clone()).map_err(|_| "工单模型策略尚未解析")?;
    let eligible = rule["paid"] == true
        && complexity == Complexity::Simple
        && effective.allow_deepseek
        && effective.max_paid_calls > 0
        && effective.prefer != model_policy::Preference::Codex;
    let exhausted = if eligible {
        match (
            models["account_status"].as_str(),
            models.get("account_exhaustion"),
        ) {
            (Some("unknown"), Some(Value::Null)) => false,
            (Some("exhausted"), Some(proof)) if proof["run"].as_u64().is_some_and(|n| n > 0) => {
                true
            }
            _ => return Err("DeepSeek 账户状态与耗尽依据不一致，请核对原回件"),
        }
    } else {
        false
    };
    // Auto would otherwise silently pick Sol on zero paid calls. An exhausted
    // account is evidence to stop paid starts, not consent to switch providers.
    if exhausted && rule["allow_failover"] != true {
        return Err("DeepSeek 账户已耗尽，原单未授权 Codex 后备，请沿原号核对");
    }
    let paid = eligible && !exhausted;
    if paid && !digest(&policy["runtime_sha256"]) {
        return Err("获准的 Harness 单次制作缺少运行程序 SHA-256");
    }
    let allow_failover = paid && rule["allow_failover"] == true;
    let force_codex = exhausted && effective.prefer == model_policy::Preference::Deepseek;
    let standardize = effective.tier != "standard";
    if force_codex {
        effective.prefer = model_policy::Preference::Codex;
    }
    effective.tier = "standard".into();
    model_policy::select(
        &effective,
        Conditions {
            role: Role::Make,
            complexity,
            paid_left: u64::from(paid),
            deepseek_ready: true,
            codex_ready: true,
            allow_failover,
            uncertain: false,
        },
    )?;
    Ok(FirstMaker {
        version,
        paid,
        allow_failover,
        standardize,
        force_codex,
    })
}

pub(super) fn new_model_wait(s: &Value, policy: &Value, rule: &Value) -> Option<&'static str> {
    let center = &s["team"]["command_center"];
    let id = &rule["id"];
    // Prior decisions, operations and permits follow the full original-only
    // reconciliation path, including a separately pinned preflight recovery.
    if rows(&center["audit"]["operations"])
        .iter()
        .any(|r| r["job"] == *id)
        || rows(&center["permits"])
            .iter()
            .any(|p| rows(&p["groups"]).contains(id))
        || rows(&center["answers"]).iter().any(|a| a["group"] == *id)
    {
        return None;
    }
    let complexity = match rule["complexity"].as_str() {
        Some("simple") => Complexity::Simple,
        Some("complex") => Complexity::Complex,
        _ => return Some("核对日常原单复杂度"),
    };
    first_maker(
        &s["team"]["resource_center"]["models"],
        policy,
        rule,
        complexity,
    )
    .err()
}

struct Job<'a> {
    card: &'a Value,
    rule: &'a Value,
    team: &'a Value,
    center: &'a Value,
    hint: &'a Value,
    gate: &'a Value,
    items: &'a [Value],
    complexity: Complexity,
    evidence: &'a str,
    now: u64,
}

impl Job<'_> {
    // Audit by operation number first. A conflicting record under that number
    // must stop recovery even if its job or phase differs.
    fn missing_paid_work(&self, policy: &Value, detached: bool) -> Option<(&Value, u64)> {
        let j = self.card;
        let run = j["run"].as_u64().filter(|n| *n > 0)?;
        self.validate_paid_origin(policy, run, detached, false)
    }

    fn validate_paid_origin(
        &self,
        policy: &Value,
        run: u64,
        detached: bool,
        historical: bool,
    ) -> Option<(&Value, u64)> {
        let j = self.card;
        let audit = self.center["audit"]["operations"].as_array()?;
        let records: Vec<_> = audit.iter().filter(|row| row["run"] == run).collect();
        let [reserved, launched, uncertain, ..] = records.as_slice() else {
            return None;
        };
        let permits = self.center["permits"].as_array()?;
        let (index, permit) = one(permits
            .iter()
            .enumerate()
            .filter(|(_, row)| row["id"] == reserved["permit"]))?;
        let grant = &permit["models"];
        let start = &reserved["facts"];
        let launch = &launched["facts"];
        let observed = &uncertain["facts"];
        let epoch = &start["epoch"];
        let current_epoch = &self.team["gateway"]["epoch"];
        let reservation_time = reserved["time"].as_u64()?;
        let uncertain_time = uncertain["time"].as_u64()?;
        if self.rule["paid"] != true
            || self.rule["allow_failover"] != true
            || self.complexity != Complexity::Simple
            || j["id"] != j["group"]
            || self.rule["group"] != j["group"]
            || (!historical && j["attempt"] != 1)
            || j["phase"] != "work"
            || j["task"].as_u64().unwrap_or(0) == 0
            || (!historical
                && (j["candidate"] != ""
                    || j["review"] != ""
                    || !j["prior"].as_array().is_some_and(Vec::is_empty)))
            || !j["binding"].is_null()
            || self.gate["failures"] != 0
            || text(epoch).is_none()
            || text(current_epoch).is_none()
            || (!historical
                && (self.gate["same_epoch"] != (epoch == current_epoch)
                    || permits[index + 1..]
                        .iter()
                        .any(|row| row["op"] != "invalidate" || row["actor"] != 0)))
            || self.operations().any(|row| {
                row["attempt"] == 1 && row["run"] != run || !historical && row["attempt"] != 1
            })
            || (historical
                && self.operations().any(|row| {
                    row["attempt"] != 1
                        && row["event"] == "reserved"
                        && (row["facts"]["executor"] != "codex"
                            || row["run"].as_u64().unwrap_or_default() <= run)
                }))
            || records.len() != if detached { 4 } else { 3 }
            || records.iter().any(|row| {
                row["job"] != j["id"]
                    || row["group"] != j["group"]
                    || row["attempt"] != 1
                    || row["phase"] != "work"
                    || row["permit"] != permit["id"]
            })
            || !records.windows(2).all(|pair| {
                pair[0]["id"]
                    .as_u64()
                    .zip(pair[1]["id"].as_u64())
                    .is_some_and(|(a, b)| a > 0 && a < b)
                    && pair[0]["time"]
                        .as_u64()
                        .zip(pair[1]["time"].as_u64())
                        .is_some_and(|(a, b)| a <= b)
            })
            || reserved["event"] != "reserved"
            || launched["event"] != "launched"
            || uncertain["event"] != "uncertain"
            || permit["id"].as_u64().unwrap_or(0) == 0
            || permit["op"] != "activate"
            || permit["groups"] != json!([j["id"]])
            || permit["epoch"] != *epoch
            || permit["time"].as_u64()? > reservation_time
            || permit["until"].as_u64()? < reservation_time
            || !permit["route"].is_null()
            || grant["job"] != j["id"]
            || grant["complexity"] != json!(Complexity::Simple)
            || grant["paid_calls"] != 1
            || !digest(&policy["runtime_sha256"])
            || grant["runtime_sha256"] != policy["runtime_sha256"]
            || grant["allow_revision"] != (self.rule["allow_revision"] == true)
            || grant["allow_failover"] != true
            || permit["limit"]
                != if grant["allow_revision"] == true {
                    6
                } else {
                    3
                }
            || start["role_policy"] != ROLE_POLICY
            || start["policy_version"] != grant["version"]
            || !grant["version"].is_u64()
            || start["executor"] != "deepseek-harness"
            || (!historical && start["selection"] != j["selection"])
            || start["selection"]["executor"] != "deepseek-harness"
            || start["selection"]["model"] != DEEPSEEK
            || start["selection"]["tier"] != "standard"
            || !start["binding"].is_null()
            || !start["session_sha256"].is_null()
            || start["fence"].as_u64().unwrap_or(0) == 0
            || !digest(&start["input_sha256"])
            || launch["wrapper"] != true
            || !digest(&launch["started_sha256"])
            || observed["epoch"] != *epoch
            || observed["same_epoch"] != true
            || observed["fence"] != start["fence"]
            || observed["input_sha256"] != start["input_sha256"]
            || observed["started_sha256"] != launch["started_sha256"]
            || observed["owns_ticket"] != true
            || observed["input_matches"] != true
            || observed["marker"] != true
            || observed["legacy"] != false
            || observed["present"] != false
            || observed.get("result_sha256") != Some(&Value::Null)
        {
            return None;
        }
        if detached {
            let row = records[3];
            let facts = &row["facts"];
            let observed_until = facts["observed_until"].as_u64()?;
            if row["event"] != "cost_pending"
                || facts["actor"] != 1
                || facts["process_exited"] != true
                || facts["reason_sha256"] != hash(DETACH_REASON)
                || session(&facts["request"]).is_none()
                || observed_until < uncertain_time
                || observed_until > row["time"].as_u64()?
                || facts["provider"]
                    != json!({"model":DEEPSEEK,
                    "provider":"deepseek-account","charge":"pending"})
                || [
                    "epoch",
                    "fence",
                    "input_sha256",
                    "started_sha256",
                    "owns_ticket",
                    "input_matches",
                    "marker",
                    "legacy",
                    "present",
                    "result_sha256",
                ]
                .iter()
                .any(|field| facts[*field] != observed[*field])
            {
                return None;
            }
        }
        Some((start, uncertain_time))
    }

    fn fallback_ready(&self, policy: &Value) -> bool {
        self.gate["enabled"] == false
            && self.gate["remaining"] == 0
            && self.gate.get("pending") == Some(&Value::Null)
            && self.missing_paid_work(policy, true).is_some()
    }

    fn operations(&self) -> impl Iterator<Item = &Value> {
        rows(&self.center["audit"]["operations"])
            .iter()
            .filter(|op| op["job"] == self.card["id"] && op["group"] == self.card["group"])
    }

    fn receipts(&self, phase: &str) -> impl Iterator<Item = &Value> {
        self.operations()
            .filter(move |op| op["attempt"] == self.card["attempt"] && op["phase"] == phase)
    }

    fn permit_scope(&self, permit: &Value) -> bool {
        rows(&permit["groups"]).contains(&self.card["group"])
    }

    fn phase_proof(&self, phase: &str, payload: &str, identity: &str) -> Option<u64> {
        let event = |kind| one(self.receipts(phase).filter(|row| row["event"] == kind));
        let reserved = event("reserved")?;
        let launched = event("launched")?;
        let receipt = event("receipt")?;
        let run = reserved["run"].as_u64().filter(|n| *n > 0)?;
        let permit = one(rows(&self.center["permits"]).iter().filter(|p| {
            p["id"].is_u64() && p["id"] == reserved["permit"] && self.permit_scope(p)
        }))?;
        if self.card["reason"] == FALLBACK_REASON
            && (!permit["models"].is_null() || !permit["route"].is_null())
        {
            return None;
        }
        let start = &reserved["facts"];
        let result = &receipt["facts"];
        let selection = &start["selection"];
        let using_codex = selection["executor"] == "codex";
        let model = selection["model"].as_str()?;
        // The CLI may omit the provider model field. The persisted launch
        // selection remains mandatory; a contradictory model is a hard stop.
        let reported = &result["meter"]["reported_model"];
        let launch_model_matches = reported.is_null() || reported == model;
        let model_ok = if phase != "work" {
            using_codex && model == ASTRA && launch_model_matches
        } else if using_codex {
            let maker = if self.complexity == Complexity::Complex {
                ASTRA
            } else {
                SOL
            };
            model == maker && launch_model_matches
        } else {
            self.complexity == Complexity::Simple
                && selection["executor"] == "deepseek-harness"
                && model == DEEPSEEK
                && result["provider"]["model"] == DEEPSEEK
                && (permit["models"]["paid_calls"] == 1 || permit["route"]["paid_calls"] == 1)
                && self.card["attempt"] == 1
        };
        let binding_ok = match phase {
            "work" => {
                start["session_sha256"].is_null()
                    && start["binding"].is_null()
                    && result["binding"].is_null()
            }
            "check" => {
                start["session_sha256"].is_null()
                    && start["binding"].is_null()
                    && result["binding"] == self.card["binding"]
            }
            _ => {
                start["binding"] == self.card["binding"]
                    && result["binding"] == self.card["binding"]
                    && start["session_sha256"] == hash(identity)
                    && self.card["selection"] == *selection
            }
        };
        (model_ok
            && binding_ok
            && launched["run"] == run
            && receipt["run"] == run
            && launched["permit"] == reserved["permit"]
            && receipt["permit"] == reserved["permit"]
            && matches!(
                permit["op"].as_str(),
                Some("activate" | "codex_budget" | "narrow")
            )
            && permit["epoch"] == start["epoch"]
            && text(&start["epoch"]).is_some()
            && start["epoch"] == result["epoch"]
            && permit["until"]
                .as_u64()
                .zip(reserved["time"].as_u64())
                .is_some_and(|(until, at)| at <= until)
            && start["role_policy"] == ROLE_POLICY
            && selection["tier"] == "standard"
            && start["executor"] == selection["executor"]
            && launched["facts"]["wrapper"] == true
            && digest(&launched["facts"]["started_sha256"])
            && launched["facts"]["started_sha256"] == result["started_sha256"]
            && start["fence"].as_u64().is_some_and(|n| n > 0)
            && start["fence"] == result["fence"]
            && digest(&start["input_sha256"])
            && start["input_sha256"] == result["input_sha256"]
            && digest(&result["result_sha256"])
            && result["transport_ok"] == true
            && result["valid"] == true
            && result["next_state"]
                == if phase == "review" {
                    "acceptance"
                } else {
                    "queued"
                }
            && result["session_sha256"] == hash(identity)
            && result["digest"] == hash(payload))
        .then_some(run)
    }

    fn reviewer(&self, author: &str) -> Option<String> {
        let reviewer = session(&self.card["reviewer"])?;
        let binding = &self.card["binding"];
        let digest = rows(&binding["digest"]);
        (author != reviewer
            && binding["task"] == self.card["task"]
            && self.card["task"].as_u64().is_some_and(|n| n > 0)
            && binding["revision"].as_u64().is_some_and(|n| n > 0)
            && binding["branch"].as_u64().is_some_and(|n| n > 0)
            && binding["seat"] == "Blind"
            && digest.len() == 32
            && digest.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
            && !self.items.iter().any(|item| {
                session(&item["author"]).as_ref() == Some(&reviewer)
                    || (item["id"] != self.card["id"]
                        && session(&item["reviewer"]).as_ref() == Some(&reviewer))
                    || rows(&item["prior"]).iter().any(|prior| {
                        ["author", "reviewer"]
                            .iter()
                            .any(|field| session(&prior[*field]).as_ref() == Some(&reviewer))
                    })
            }))
        .then_some(reviewer)
    }

    fn checked(&self, author: &str) -> Option<u64> {
        let reviewer = self.reviewer(author)?;
        let check = self.phase_proof("check", "CLEAN", &reviewer)?;
        let binding = &self.card["binding"];
        (check
            .checked_add(1000)
            .is_some_and(|id| binding["reviewer"] == id)
            && binding["context"] == binding["reviewer"])
            .then_some(check)
    }

    fn acceptance(&self) -> Value {
        if self.hint["kind"] != "acceptance" || self.card["phase"] != "review" {
            return wait("原单的签收门仍未通过");
        }
        let Some(candidate) = text(&self.card["candidate"]) else {
            return wait("缺少冻结候选");
        };
        let Some(author) = session(&self.card["author"]) else {
            return wait("原制作身份无法核对");
        };
        let Some(reviewer) = self.reviewer(&author) else {
            return wait("独验身份或候选绑定无法核对");
        };
        let review = self.card["review"].as_str().unwrap_or_default();
        if !review
            .split_once('\n')
            .is_some_and(|(verdict, note)| verdict.trim() == "PASS" && !note.trim().is_empty())
        {
            return wait("缺少带依据的原单 PASS");
        }
        let proofs = self
            .phase_proof("work", candidate, &author)
            .zip(self.checked(&author))
            .zip(self.phase_proof("review", review, &reviewer));
        if !proofs.is_some_and(|((work, check), review)| {
            work < check && check < review && self.card["run"] == review
        }) {
            return wait("制作、自检与 Astra 标准档独验的原操作和回件未核齐");
        }
        if super::supply::invalid_slots(self.card) {
            return wait(
                "插槽 v3 回件格式不符，保留原件待核对标题、编号、缩进和锚点，暂不自动签收",
            );
        }
        let gates = rows(&self.team["validation_gates"]);
        let gate = one(gates.iter().filter(|row| row["job"] == self.card["id"]));
        let evidence = self.rule["accept"] == "evidence";
        if evidence && self.rule["evidence_ready"] != true {
            return wait("外层尚未确认原候选的实测证据");
        }
        if (!self.card["validation"].is_null()
            || !self.card["proposal"].is_null()
            || gates.iter().any(|row| row["job"] == self.card["id"]))
            && !gate.is_some_and(|row| {
                row["ready"] == true
                    && row["pending"] == false
                    && row["approval"].is_u64()
                    && row["approval"] == self.card["validation"]
            })
        {
            return wait("原生隔离验证尚不可签收");
        }
        if rows(&self.rule["required"]).iter().any(|item| {
            !item
                .as_str()
                .is_some_and(|required| candidate.contains(required))
        }) {
            return wait("冻结候选缺少原授权条款，沿原单核对");
        }
        command(
            "accept",
            self.card,
            json!("原候选、两阶段独验、回件和验收条款已核对"),
        )
    }

    // A confirmed review rejection is a new revision, not a replay of a
    // failed provider call. A fault, identity mix-up or stale grant stops here.
    fn correction(&self, policy: &Value) -> Option<String> {
        let j = self.card;
        let history = rows(&j["prior"]);
        let prior = history.last()?;
        let attempt = j["attempt"].as_u64()?;
        // The paid process consumed a dispatch, but it never produced a reviewable
        // candidate. Only an independently validated first-operation hold explains this gap.
        let offset = attempt.checked_sub(history.len() as u64)?;
        if offset == 1 {
            let hold = one(self.operations().filter(|op| op["event"] == "cost_pending"))?;
            self.validate_paid_origin(policy, hold["run"].as_u64()?, true, true)?;
        }
        if !(1..=3).contains(&history.len()) || offset > 1 {
            return None;
        }
        let mut cases = std::collections::BTreeSet::new();
        for (i, row) in history.iter().enumerate() {
            let line = text(&row["review"])?.strip_prefix("RETURN\n")?.trim();
            let signature: Vec<_> = line.lines().next()?.split('|').map(str::trim).collect();
            if row["attempt"] != i as u64 + 1 + offset
                || row["reason"] != line
                || signature.len() != 3
                || signature.contains(&"")
                || !cases.insert(signature)
            {
                return None;
            }
        }
        let review = text(&j["review"])?;
        let note = review.strip_prefix("RETURN\n")?.trim();
        let author = session(&j["author"])?;
        let reviewer = session(&j["reviewer"])?;
        let receipt = |phase| one(self.receipts(phase).filter(|x| x["event"] == "receipt"));
        let w = receipt("work")?;
        let c = receipt("check")?;
        let r = receipt("review")?;
        let permit = rows(&self.center["permits"]).last()?;
        let phases = [w, c, r];
        let numbers = [w["run"].as_u64()?, c["run"].as_u64()?, r["run"].as_u64()?];
        if self.rule["repair_return"] != true
            || j["state"] != "returned" && j["state"] != "queued"
            || j["checks"] != history.len()
            || j["phase"] != "work"
            || j["error"] != ""
            || prior["attempt"] != j["attempt"]
            || j["id"] != j["group"]
            || self.gate["remaining"] != 0
            || self.gate["enabled"] != false
            || self.gate["same_epoch"] != true
            || permit["op"] != "activate"
            || permit["groups"] != json!([j["id"]])
            || permit["until"].as_u64()? <= self.now
            || permit["epoch"] != self.team["gateway"]["epoch"]
            || permit["limit"] != 3
            || (attempt == 1
                && (permit["models"]["job"] != j["id"]
                    || permit["models"]["allow_revision"] != false))
            || (attempt > 1 && (!permit["models"].is_null() || !permit["route"].is_null()))
            || self
                .operations()
                .any(|op| op["attempt"].as_u64().is_some_and(|a| a > attempt))
            || note.is_empty()
            || note
                .lines()
                .next()?
                .split('|')
                .filter(|x| !x.trim().is_empty())
                .count()
                != 3
            || ["author", "reviewer", "candidate", "review"]
                .iter()
                .any(|k| prior[*k] != j[*k])
            || prior["reason"] != note
            || author == reviewer
            || numbers[0] >= numbers[1]
            || numbers[1] >= numbers[2]
            || j["run"] != numbers[2]
            || phases.iter().any(|x| {
                x["permit"] != permit["id"]
                    || x["facts"]["valid"] != true
                    || x["facts"]["transport_ok"] != true
            })
            || self.phase_proof("work", text(&j["candidate"])?, &author)? != numbers[0]
            || c["facts"]["digest"] != hash("CLEAN")
            || r["facts"]["digest"] != hash(review)
            || c["facts"]["session_sha256"] != hash(&reviewer)
            || r["facts"]["session_sha256"] != hash(&reviewer)
            || c["facts"]["binding"].is_null()
            || c["facts"]["binding"]
                != one(self.receipts("review").filter(|x| x["event"] == "reserved"))?["facts"]["binding"]
            || !r["facts"]["binding"].is_null()
            || r["facts"]["next_state"]
                != (if offset == 1 && history.len() == 1 {
                    "queued"
                } else {
                    "returned"
                })
            || ["check", "review"].iter().any(|phase| {
                !one(self.receipts(phase).filter(|x| x["event"] == "reserved")).is_some_and(|x| {
                    let pick = &x["facts"]["selection"];
                    pick["model"] == ASTRA
                        && pick["tier"] == "standard"
                        && pick["executor"] == "codex"
                })
            })
        {
            return None;
        }
        Some(format!(
            "根据本轮独验反例修订原单。原文登记限制为历史记录，按本次独立交付范围直接给出完整候选，不要仅解释或给出建议。逐项核对：{}。",
            rows(&self.rule["required"])
                .iter()
                .filter_map(text)
                .collect::<Vec<_>>()
                .join("、")
        ))
    }

    fn dispatch(
        &self,
        s: &Value,
        policy: &Value,
        supplemented_resume: bool,
    ) -> Result<Value, String> {
        let id = &self.card["id"];
        if self.card["group"] != *id {
            return Ok(wait("派发许可仅可覆盖原队首单独目标"));
        }
        if self.gate["remaining"].as_u64().is_some_and(|n| n > 0) {
            return Ok(wait("已有额度或旧额度尚未核销，等待原许可"));
        }
        let terminal = &self.team["resource_center"]["models"]["account_exhaustion"];
        let isolated = self.gate["failures"] == 1
            && terminal["run"].is_u64()
            && terminal["job"] != *id
            && self.card["attempt"] == 0
            && rows(&self.center["audit"]["operations"])
                .iter()
                .rev()
                .find(|op| op["event"] == "receipt")
                .is_some_and(|op| {
                    op["run"] == terminal["run"]
                        && op["job"] == terminal["job"]
                        && op["facts"]["provider"]["account_exhaustion"] == *terminal
                });
        if (self.gate["failures"].as_u64().is_some_and(|n| n > 0) && !isolated)
            || self.gate["cooldown"].as_u64().is_some_and(|n| n > self.now)
            || self.card["error"] != ""
        {
            return Ok(wait("执行故障或冷却尚待核对"));
        }
        let Some(resource) = one(rows(&self.team["resource_center"]["queue"])
            .iter()
            .filter(|r| r["job"] == *id))
        else {
            return Ok(wait("资源与队列条件尚未核齐"));
        };
        if resource["selected"] != true
            || resource["reason"] != "通道待核准"
            || !resource["queue_barrier"].is_null()
            || !resource["scope_conflict"].is_null()
            || resource["sprint_blocked"] == true
            || !matches!(self.hint["kind"].as_str(), Some("approval" | "activate"))
        {
            return Ok(wait("原队首存在前置、资源、排期或审批门禁"));
        }
        let same_stage = |r: &&Value| {
            r["job"] == *id
                && r["group"] == self.card["group"]
                && r["attempt"] == self.card["attempt"]
                && r["phase"] == self.card["phase"]
                && r["run"] == self.card["run"]
                && r["kind"] == "dispatch"
        };
        let requests = rows(&self.center["requests"]);
        let Some(row) = one(requests
            .iter()
            .filter(same_stage)
            .filter(|r| r["active"] == true))
        else {
            return Ok(wait("等待原单生成唯一有效派发申请"));
        };
        let Some(key) = text(&row["key"]) else {
            return Ok(wait("派发申请缺少有效原号"));
        };
        if row["version"] != self.gate["version"]
            || row["affected"] != json!([id])
            || self.hint["key"] != key
            || self.hint["request"] != row["id"]
            || row["references"]
                .as_array()
                .is_none_or(|links| links.iter().any(|link| link["valid"] != true))
        {
            return Ok(wait("原申请范围、版本或签认依据已变化"));
        }
        let answers = rows(&self.center["answers"]);
        let answer = answers
            .iter()
            .rev()
            .find(|a| a["key"] == key && a["choice"] != "explain");
        let previously_answered = answers.iter().any(|a| {
            a["choice"] != "explain"
                && requests
                    .iter()
                    .filter(same_stage)
                    .any(|r| r["key"] == a["key"])
        });
        let permits = rows(&self.center["permits"]);
        let last_permit = permits.iter().rev().find(|p| self.permit_scope(p));
        let pin = &policy["routine"]["preflight_resume"];
        let preflight =
            pin["job"] == *id && self.card["phase"] == "work" && self.card["attempt"] == 0;
        if preflight && !preflight::verified(s, policy, self, row, answer).unwrap_or(false) {
            return Ok(wait("原号预检续办缺少未启动证明、换绑摘要或本代专项许可"));
        }
        let fallback = self.card["phase"] == "work"
            && self.card["reason"] == FALLBACK_REASON
            && self.fallback_ready(policy);
        if !fallback
            && !preflight
            && last_permit.is_some_and(|p| {
                (matches!(
                    p["op"].as_str(),
                    Some("withdraw" | "codex_stop" | "invalidate")
                ) || p["until"].as_u64().is_none_or(|n| n <= self.now)
                    || p["epoch"] != self.team["gateway"]["epoch"])
                    && !answer.is_some_and(|a| {
                        a["time"]
                            .as_u64()
                            .zip(p["time"].as_u64())
                            .is_some_and(|(a, p)| a > p)
                    })
            })
        {
            return Ok(wait("原通道已撤销、过期或换代，须按原号核对"));
        }

        let work = self.card["phase"] == "work";
        let models = &self.team["resource_center"]["models"];
        let (grant, limit) = if fallback
            || (supplemented_resume && work && self.card["attempt"] == 1)
        {
            (Value::Null, 3)
        } else if work && self.card["attempt"].as_u64().is_some_and(|n| n > 0) {
            let Some(reason) = self.correction(policy) else {
                return Ok(wait("未核清的退回或修订"));
            };
            let auto = self.card["attempt"] == 2 && self.card["checks"] == 1;
            if auto && self.card["reason"] != self.card["prior"][0]["reason"]
                || !auto
                    && self.card["reason"]
                        != format!(
                            "{}\n{}",
                            rows(&self.card["prior"])
                                .last()
                                .and_then(|row| text(&row["reason"]))
                                .unwrap_or_default(),
                            reason
                        )
            {
                return Ok(wait("修订理由发生变化"));
            }
            (Value::Null, 3)
        } else if work {
            if self.card["attempt"] != 0
                || self.card["task"] != 0
                || self.card["run"] != 0
                || self.card["reason"] != ""
                || self.card["candidate"] != ""
                || self.operations().next().is_some()
                || (last_permit.is_some() && !preflight)
            {
                return Ok(wait("制作或退修已有原操作，禁止另批或再次付费"));
            }
            let FirstMaker {
                version: model_version,
                paid,
                allow_failover,
                standardize,
                force_codex,
            } = match first_maker(models, policy, self.rule, self.complexity) {
                Ok(maker) => maker,
                Err(reason) => return Ok(wait(reason)),
            };
            if standardize || force_codex {
                if previously_answered {
                    return Ok(wait("已有答复，原模型策略无法按标准档及现有许可重配"));
                }
                let mut layer = models["layers"][format!("job:{id}")]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                if force_codex {
                    layer.insert("prefer".into(), json!(model_policy::Preference::Codex));
                }
                layer.insert("tier".into(), json!("standard"));
                return Ok(team(
                    "resource_center",
                    json!({"op":"model_layer","level":"job","id":id,
                    "version":model_version,"reason":self.evidence,"layer":layer}),
                ));
            }
            let allow_revision = self.rule["allow_revision"] == true;
            (
                json!({"job":id,"version":model_version,"complexity":self.complexity,"paid_calls":u64::from(paid),
                "allow_failover":allow_failover,"allow_revision":allow_revision,
                "runtime_sha256":if paid { policy["runtime_sha256"].as_str().unwrap_or_default() } else { "" }}),
                if allow_revision { 6 } else { 3 },
            )
        } else {
            let Some((author, candidate)) =
                session(&self.card["author"]).zip(text(&self.card["candidate"]))
            else {
                return Ok(wait("旧单制作候选缺少原身份或内容"));
            };
            let Some(work_run) = self.phase_proof("work", candidate, &author) else {
                return Ok(wait("旧单制作的原操作回件尚未核齐"));
            };
            let limit = match self.card["phase"].as_str() {
                Some("check")
                    if self.card["run"] == work_run && self.receipts("check").next().is_none() =>
                {
                    2
                }
                Some("review")
                    if self
                        .checked(&author)
                        .is_some_and(|n| self.card["run"] == n && work_run < n)
                        && self.receipts("review").next().is_none() =>
                {
                    1
                }
                _ => return Ok(wait("原复核进度或回件未决，禁止重复复核")),
            };
            (Value::Null, limit)
        };

        if preflight && (limit != 3 || self.gate["models"]["grant"] != grant) {
            return Ok(wait("预检续办与原单模型、额度或策略版本不一致"));
        }
        let deadline = policy["routine"]["until"].as_u64().unwrap_or(u64::MAX);
        if deadline <= self.now {
            return Ok(wait("日常授权已过期，等待核对"));
        }
        if let Some(answer) = answer {
            let Some(until) = answer["until"].as_u64().filter(|&n| n > self.now) else {
                return Ok(wait("原答复已拒绝、暂缓或到期"));
            };
            if until > deadline
                || row["approval"] != "activate"
                || answer["choice"] != "approve"
                || answer["epoch"] != self.team["gateway"]["epoch"]
                || answer["request"] != row["id"]
                || answer["version"] != row["version"]
                || answer["group"] != row["group"]
                || answer["references"] != row["references"]
                || answer["role_policy"] != ROLE_POLICY
                || answer["models"] != grant
                || !answer["route"].is_null()
                || answer["limit"] != limit
                || permits
                    .iter()
                    .any(|p| rows(&p["answers"]).contains(&answer["id"]))
                || (!grant.is_null() && answer["model_binding"]["grant"] != grant)
            {
                return Ok(wait("原答复已消费、失效或与当前模型许可不一致"));
            }
            return Ok(team(
                "command_center",
                json!({"op":"activate","keys":[key],"limit":limit,
                "until":until,"models":grant,"evidence":self.evidence}),
            ));
        }
        if (previously_answered && !preflight) || row["approval"] != "approval" {
            return Ok(wait("原阶段已有答复或申请不再待批，须沿原号核对"));
        }
        let until = if preflight {
            pin["until"].as_u64().ok_or("预检续办缺少截止时间")?
        } else {
            self.now
                .checked_add(3600)
                .ok_or("核准期限超出范围")?
                .min(deadline)
        };
        Ok(team(
            "command_center",
            json!({"op":"ballot","answers":[{"key":key,"choice":"approve",
            "reason":self.evidence,"limit":limit,"until":until,"models":grant}]}),
        ))
    }
}

// A completed report is not a lost provider response. Only the controller can
// supplement and close it. The next work permit carries no paid model grant.
fn supplemented(s: &Value, policy: &Value, rule: &Value, card: &Value) -> bool {
    if policy["routine"]["supplemented_resume"] != true
        || rule["accept"] == "manual"
        || rule["repair_return"] != true
        || card["plan"]["brief"] != rule["brief"]
        || !matches!(card["attempt"].as_u64(), Some(1 | 2))
    {
        return false;
    }
    let Some(case) = one(rows(&s["team"]["escalations"]["cases"])
        .iter()
        .filter(|c| c["job"] == card["id"]))
    else {
        return false;
    };
    let [report, added, decision] = rows(&case["history"]) else {
        return false;
    };
    let Some(reason) = text(&decision["reason"]) else {
        return false;
    };
    if case["state"] != "closed"
        || case["phase"] != "work"
        || case["attempt"] != 1
        || case["report"]["kind"] != "blocked"
        || case["report"]["complexity"] != "complex"
        || report["event"] != "report"
        || report["report"] != case["report"]
        || report["run"] != case["run"]
        || added["event"] != "decision"
        || added["decision"] != "supplement"
        || text(&added["reason"]).is_none()
        || decision["event"] != "decision"
        || decision["decision"] != "resume"
        || decision["case_state"] != "open"
        || card["reason"] != reason
        || (card["attempt"] == 1
            && (card["run"] != case["run"]
                || card["phase"] != "work"
                || card["candidate"] != ""
                || card["state"] != "queued"))
    {
        return false;
    }
    let ops = rows(&s["team"]["command_center"]["audit"]["operations"]);
    let mut events = ops
        .iter()
        .filter(|r| r["job"] == card["id"] && r["attempt"] == 1);
    let mut permit = None;
    for kind in ["reserved", "launched", "receipt"] {
        let Some(op) = events.next() else {
            return false;
        };
        if op["event"] != kind
            || op["run"] != case["run"]
            || op["group"] != card["group"]
            || op["phase"] != "work"
            || op["permit"].as_u64().is_none()
            || permit
                .replace(&op["permit"])
                .is_some_and(|v| *v != op["permit"])
        {
            return false;
        }
        if kind == "receipt"
            && (op["facts"]["next_state"] != "blocked"
                || op["facts"]["valid"] != true
                || op["facts"]["transport_ok"] != true
                || !digest(&op["facts"]["result_sha256"]))
        {
            return false;
        }
    }
    events.next().is_none()
}

pub fn step(s: &Value, policy: &Value, id: u64, now: u64) -> Result<Value, String> {
    let mut evidence = text(&policy["id"])
        .filter(|name| !name.contains('\0') && name.chars().count() <= 140)
        .map(|name| format!("本机工程授权 {name} · 原工单 #{id}"))
        .ok_or("缺少有效本机授权编号")?;
    let rules = policy["jobs"].as_array().ok_or("缺少工单授权清单")?;
    let rule = one(rules.iter().filter(|r| r["id"] == id)).ok_or("原工单没有唯一授权")?;
    if policy.get("routine").is_some() {
        let fp = text(&rule["fingerprint"]).ok_or("missing fingerprint")?;
        evidence.push_str(&format!(" · R1 {}", fp.get(..12).ok_or("original")?));
    }
    let complexity = match rule["complexity"].as_str() {
        Some("complex") => Complexity::Complex,
        Some("simple") => Complexity::Simple,
        _ => return Err("工单复杂度未核定".into()),
    };
    if !matches!(
        rule["accept"].as_str(),
        Some("text" | "evidence" | "manual")
    ) || !rule["paid"].is_boolean()
        || rule["required"]
            .as_array()
            .is_none_or(|r| r.iter().any(|x| text(x).is_none()))
        || ["allow_revision", "allow_failover", "evidence_ready"]
            .iter()
            .any(|field| !rule[*field].is_null() && !rule[*field].is_boolean())
        || (!rule["brief"].is_null() && !rule["brief"].is_string())
    {
        return Err("原工单的验收、候选范围或费用授权字段无效".into());
    }

    let items = s["items"].as_array().ok_or("缺少原工单状态")?;
    let card = one(items.iter().filter(|j| j["id"] == id)).ok_or("原单编号无效或重复")?;
    let team = &s["team"];
    let center = &team["command_center"];
    let gate = &team["gateway"]["codex"];
    let hint = &center["next"][id.to_string()];
    if s["paused"] != false
        || s["issue"] != ""
        || s["busy"] != false
        || s["scheduler"]["item"] != id
        || center["audit"]["ok"] != true
        || card["plan"]["held"] != false
        || card["plan"]["cancelled"] != false
    {
        return Ok(wait("队首、停令、审计或原操作占用尚待核对"));
    }
    if text(&rule["brief"]).is_some_and(|brief| card["plan"]["brief"] != brief.trim()) {
        return Ok(wait("原单候选说明尚未按授权绑定"));
    }

    let resume = supplemented(s, policy, rule, card);
    let complexity = if resume {
        Complexity::Complex
    } else {
        complexity
    };
    if resume {
        evidence.push_str(" · 补证后依原决定仅限标准档 Astra，禁止付费补发");
    }
    let pin = &policy["routine"]["preflight_resume"];
    if pin["job"] == id && card["phase"] == "work" && card["attempt"] == 0 {
        evidence.push_str(&format!(
            " · 预检未启动，核原许可 #{}",
            pin["permit"].as_u64().unwrap_or_default()
        ));
    }
    let job = Job {
        card,
        rule,
        team,
        center,
        hint,
        gate,
        items,
        complexity,
        evidence: &evidence,
        now,
    };
    if rule["accept"] == "manual"
        && (rule["paid"] != false
            || complexity != Complexity::Complex
            || ["repair_return", "allow_revision", "allow_failover"]
                .iter()
                .any(|k| rule[*k] == true)
            || card["state"] != "queued"
            || card["attempt"] != 0
            || card["run"] != 0
            || card["phase"] != "work")
    {
        return Ok(wait(
            "仅限首轮 Codex 制作与独验，完成后交还，不自动签收或追加额度",
        ));
    }
    if card["state"] == "uncertain" {
        let Some((start, uncertain_time)) = job.missing_paid_work(policy, false) else {
            return Ok(wait("原操作待核，禁止自动重发"));
        };
        let schedule = &s["scheduler"];
        let seat = &s["executor_seat"];
        if schedule["state"] != "uncertain"
            || schedule["run"] != card["run"]
            || seat["state"] != "uncertain"
            || seat["run"] != card["run"]
            || seat["fence"] != start["fence"]
            || gate["pending"] != card["run"]
            || card["reason"] != ""
            || items.iter().any(|j| {
                j["id"] != id
                    && matches!(
                        j["state"].as_str(),
                        Some("uncertain" | "running" | "reviewing")
                    )
            })
        {
            return Ok(wait("原制作占用与超时记录不一致"));
        }
        return Ok(match schedule.get("watch_until") {
            Some(Value::Null)
                if gate["same_epoch"] == true || now >= uncertain_time.saturating_add(120) =>
            {
                command("detach_charge", card, json!(DETACH_REASON))
            }
            Some(value) if value.as_u64().is_some_and(|until| until > 0) || value.is_null() => {
                json!({"wait":"原制作观察期尚未结束","observe":true})
            }
            _ => wait("原制作观察期限未核齐"),
        });
    }
    if s["executor_seat"]["state"] != "free"
        || !gate["pending"].is_null()
        || items.iter().any(|j| {
            matches!(
                j["state"].as_str(),
                Some("uncertain" | "running" | "reviewing")
            )
        })
    {
        return Ok(wait("队首、停令、审计或原操作占用尚待核对"));
    }
    match card["state"].as_str() {
        Some("queued") => job.dispatch(s, policy, resume),
        Some("acceptance") => Ok(job.acceptance()),
        Some("blocked") if card["reason"] == "" && job.fallback_ready(policy) => {
            Ok(command("retry", card, json!(FALLBACK_REASON)))
        }
        Some("returned")
            if hint["reason"] == "独验退回"
                && rows(&card["prior"])
                    .last()
                    .is_some_and(|row| card["reason"] == row["reason"]) =>
        {
            Ok(match job.correction(policy) {
                Some(reason) => command("retry", card, json!(reason)),
                None => wait("退回证据未齐，禁止自动重发"),
            })
        }
        _ => Ok(wait("原单状态不可自动签收或派发")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn paid_report_requires_one_explicit_supplemented_decision_and_no_replay() {
        let policy = json!({"routine":{"supplemented_resume":true}});
        let rule = json!({"accept":"evidence","repair_return":true,"brief":"regression"});
        let card = json!({"id":5,"group":5,"attempt":1,"state":"queued","phase":"work","run":17,"candidate":"",
            "reason":"continue with facts","plan":{"brief":"regression"}});
        let report = json!({"kind":"blocked","complexity":"complex"});
        let case = json!({"job":5,"phase":"work","attempt":1,"run":17,"state":"closed","report":report,
            "history":[{"event":"report","report":report,"run":17},{"event":"decision","decision":"supplement","reason":"facts"},
            {"event":"decision","decision":"resume","reason":"continue with facts","case_state":"open"}]});
        let ops=["reserved","launched","receipt"].map(|event|json!({"job":5,"group":5,"attempt":1,"event":event,
            "phase":"work","run":17,"permit":42,"facts":{"next_state":"blocked","valid":true,"transport_ok":true,"result_sha256":"b".repeat(64)}}));
        let state = json!({"team":{"escalations":{"cases":[case]},"command_center":{"audit":{"operations":ops}}}});
        assert!(supplemented(&state, &policy, &rule, &card));
        for path in [
            "/team/escalations/cases/0/state",
            "/team/escalations/cases/0/history/1/reason",
            "/team/escalations/cases/0/history/2/decision",
            "/team/command_center/audit/operations/1/permit",
            "/team/command_center/audit/operations/2/facts/valid",
            "/team/command_center/audit/operations/2/facts/next_state",
        ] {
            let mut bad = state.clone();
            *bad.pointer_mut(path).unwrap() = Value::Null;
            assert!(!supplemented(&bad, &policy, &rule, &card));
        }
        let mut changed = rule.clone();
        changed["accept"] = json!("manual");
        assert!(!supplemented(&state, &policy, &changed, &card));
        let mut changed = card.clone();
        changed["attempt"] = json!(3);
        assert!(!supplemented(&state, &policy, &rule, &changed));
        assert!(!supplemented(&state, &Value::Null, &rule, &card));
    }

    use super::*;

    const NOW: u64 = 10_000;
    const AUTHOR: &str = "00000000-0000-0000-0000-000000000111";
    const REVIEWER: &str = "00000000-0000-0000-0000-000000000222";

    fn policy() -> Value {
        json!({"id":"coordinator authorization","runtime_sha256":hash("Harness"),
            "jobs":[{"id":88,"complexity":"simple","paid":false,"required":["original case"],"accept":"text"}]})
    }

    fn snapshot() -> Value {
        json!({"paused":false,"issue":"","busy":false,"executor_seat":{"state":"free"},"scheduler":{"item":88},
            "items":[{"id":88,"group":88,"task":0,"attempt":0,"run":0,"state":"queued","phase":"work",
                "candidate":"","reason":"","error":"","prior":[],"plan":{"held":false,"cancelled":false}}],
            "team":{"gateway":{"epoch":"epoch","codex":{"version":41,"remaining":0,"pending":null,"failures":0}},
                "validation_gates":[],"resource_center":{"queue":[{"job":88,"selected":true,"reason":"通道待核准"}],
                    "models":{"version":5,"jobs":[{"job":88,"effective":model_policy::resolve(&[]).unwrap()}],
                       "layers":{},"account_status":"unknown","account_exhaustion":null}},
                "command_center":{"audit":{"ok":true,"operations":[]},"permits":[],"answers":[],
                    "next":{"88":{"kind":"approval","key":"current","request":12}},
                    "requests":[{"id":12,"job":88,"group":88,"attempt":0,"run":0,"phase":"work",
                        "kind":"dispatch","active":true,"version":41,"approval":"approval","key":"current",
                        "affected":[88],"references":[]}]}}})
    }

    fn missing_harness(detached: bool) -> (Value, Value) {
        let mut s = snapshot();
        let mut p = policy();
        p["jobs"][0]["group"] = json!(88);
        p["jobs"][0]["paid"] = json!(true);
        p["jobs"][0]["allow_failover"] = json!(true);
        let selection = json!({"executor":"deepseek-harness","model":DEEPSEEK,"tier":"standard"});
        let card = &mut s["items"][0];
        card["task"] = json!(7);
        card["attempt"] = json!(1);
        card["run"] = json!(90);
        card["phase"] = json!("work");
        card["review"] = json!("");
        card["selection"] = selection.clone();
        let state = if detached { "blocked" } else { "uncertain" };
        card["state"] = json!(state);
        let gate = &mut s["team"]["gateway"]["codex"];
        gate["enabled"] = json!(false);
        gate["same_epoch"] = json!(true);
        if !detached {
            gate["pending"] = json!(90);
            s["executor_seat"] = json!({"state":"uncertain","run":90,"fence":800});
        }
        s["scheduler"] = json!({"item":88,"state":state,"run":90,"watch_until":null});
        let c = &mut s["team"]["command_center"];
        c["permits"] = json!([{"id":11,"op":"activate","groups":[88],"epoch":"epoch",
            "time":NOW-500,"until":NOW+1800,"limit":3,"route":null,"models":{"job":88,"version":5,
                "complexity":Complexity::Simple,"paid_calls":1,"allow_failover":true,
                "allow_revision":false,"runtime_sha256":p["runtime_sha256"]}}]);
        let observed = json!({"epoch":"epoch","same_epoch":true,"fence":800,"owns_ticket":true,
            "input_matches":true,"marker":true,"legacy":false,"present":false,"result_sha256":null,
            "input_sha256":hash("input"),"started_sha256":hash("pid")});
        let mut records = vec![
            (
                "reserved",
                NOW - 400,
                json!({"executor":"deepseek-harness","epoch":"epoch",
                "fence":800,"role_policy":ROLE_POLICY,"policy_version":5,
                "input_sha256":hash("input"),"selection":selection,"binding":null,"session_sha256":null}),
            ),
            (
                "launched",
                NOW - 399,
                json!({"wrapper":true,"started_sha256":hash("pid")}),
            ),
            ("uncertain", NOW - 150, observed.clone()),
        ];
        if detached {
            let mut facts = observed;
            facts["actor"] = json!(1);
            facts["request"] = json!(AUTHOR);
            facts["reason_sha256"] = json!(hash(DETACH_REASON));
            facts["process_exited"] = json!(true);
            facts["observed_until"] = json!(NOW - 30);
            facts["provider"] =
                json!({"model":DEEPSEEK,"provider":"deepseek-account","charge":"pending"});
            records.push(("cost_pending", NOW - 25, facts));
        }
        c["audit"]["operations"] = json!(
            records
                .into_iter()
                .enumerate()
                .map(|(i, (event, time, facts))| {
                    json!({"id":i+1,"job":88,"group":88,"run":90,"attempt":1,"phase":"work",
                "permit":11,"event":event,"time":time,"facts":facts})
                })
                .collect::<Vec<_>>()
        );
        (s, p)
    }

    #[test]
    fn missing_paid_work_only_detaches_the_bound_operation_after_observation() {
        let (mut s, p) = missing_harness(false);
        let action = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(action["body"]["op"], "detach_charge");
        assert_eq!(action["body"]["run"], 90);
        s["scheduler"]["watch_until"] = json!(NOW + 120);
        assert_eq!(step(&s, &p, 88, NOW).unwrap()["observe"], true);
        s["scheduler"]["watch_until"] = Value::Null;
        for (path, value) in [
            ("/executor_seat/fence", json!(801)),
            ("/team/gateway/codex/pending", json!(91)),
            ("/team/command_center/permits/0/models/paid_calls", json!(2)),
            (
                "/team/command_center/audit/operations/2/facts/present",
                json!(true),
            ),
            (
                "/team/command_center/audit/operations/2/facts/input_sha256",
                json!(hash("other")),
            ),
            ("/items/0/phase", json!("review")),
        ] {
            let mut changed = s.clone();
            *changed.pointer_mut(path).unwrap() = value;
            waiting(&changed, &p);
            assert_ne!(
                step(&changed, &p, 88, NOW).unwrap()["observe"],
                true,
                "{path}"
            );
        }
        let mut denied = p;
        denied["jobs"][0]["paid"] = json!(false);
        waiting(&s, &denied);
    }

    #[test]
    fn detached_paid_work_retries_once_and_only_grants_codex() {
        let (mut s, p) = missing_harness(true);
        let retry = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(retry["body"]["op"], "retry");
        assert_eq!(retry["body"]["reason"], FALLBACK_REASON);
        s["items"][0]["state"] = json!("queued");
        s["items"][0]["reason"] = json!(FALLBACK_REASON);
        s["team"]["command_center"]["requests"][0]["attempt"] = json!(1);
        s["team"]["command_center"]["requests"][0]["run"] = json!(90);
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["op"], "ballot");
        assert_eq!(ballot["body"]["answers"][0]["limit"], 3);
        assert!(ballot["body"]["answers"][0]["models"].is_null());
        assert!(ballot["body"]["answers"][0]["route"].is_null());
        answered(&mut s, &ballot);
        let activate = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(activate["body"]["op"], "activate");
        assert!(activate["body"]["models"].is_null());
        assert!(activate["body"]["route"].is_null());
        s["team"]["command_center"]["audit"]["operations"][3]["event"] = json!("receipt");
        waiting(&s, &p);
        let (mut s, p) = missing_harness(true);
        s["team"]["command_center"]["audit"]["operations"][3]["facts"]["process_exited"] =
            json!(false);
        waiting(&s, &p);
    }

    #[test]
    fn a_cold_switch_uses_the_expired_permit_only_as_evidence() {
        let cross_epoch = |s: &mut Value| {
            s["team"]["gateway"]["epoch"] = json!("new-epoch");
            s["team"]["gateway"]["codex"]["same_epoch"] = json!(false);
            let permits = &mut s["team"]["command_center"]["permits"];
            permits[0]["until"] = json!(NOW - 10);
            permits.as_array_mut().unwrap().push(
                json!({"op":"invalidate","actor":0,"id":12,"epoch":"new-epoch","groups":[88]}),
            );
        };
        let (mut s, p) = missing_harness(false);
        cross_epoch(&mut s);
        assert_eq!(step(&s, &p, 88, NOW - 50).unwrap()["observe"], true);
        assert_eq!(
            step(&s, &p, 88, NOW).unwrap()["body"]["op"],
            "detach_charge"
        );
        s["team"]["command_center"]["permits"][1]["op"] = json!("withdraw");
        waiting(&s, &p);

        let (mut s, p) = missing_harness(true);
        cross_epoch(&mut s);
        assert_eq!(step(&s, &p, 88, NOW).unwrap()["body"]["op"], "retry");
        s["items"][0]["state"] = json!("queued");
        s["items"][0]["reason"] = json!(FALLBACK_REASON);
        s["team"]["command_center"]["requests"][0]["attempt"] = json!(1);
        s["team"]["command_center"]["requests"][0]["run"] = json!(90);
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["op"], "ballot");
        assert!(ballot["body"]["answers"][0]["models"].is_null());
        answered(&mut s, &ballot);
        waiting(&s, &p);
        s["team"]["command_center"]["answers"][0]["epoch"] = json!("new-epoch");
        assert_eq!(step(&s, &p, 88, NOW).unwrap()["body"]["op"], "activate");
    }

    #[test]
    fn manual_handoff_only_opens_one_unpaid_round() {
        let mut p = policy();
        let r = &mut p["jobs"][0];
        r["accept"] = json!("manual");
        r["complexity"] = json!("complex");
        let mut s = snapshot();
        let a = step(&s, &p, 88, 100).unwrap();
        assert_eq!(a["body"]["op"], "ballot");
        assert_eq!(a["body"]["answers"][0]["limit"], 3);
        assert_eq!(a["body"]["answers"][0]["models"]["paid_calls"], 0);
        for key in ["paid", "repair_return", "allow_revision", "allow_failover"] {
            let mut bad = p.clone();
            bad["jobs"][0][key] = json!(true);
            assert!(step(&s, &bad, 88, 100).unwrap()["wait"].is_string());
        }
        for state in ["acceptance", "returned", "queued", "uncertain"] {
            s["items"][0]["state"] = json!(state);
            s["items"][0]["attempt"] = json!(1);
            assert!(step(&s, &p, 88, 100).unwrap()["wait"].is_string());
        }
    }

    fn answered(s: &mut Value, ballot: &Value) {
        let c = &mut s["team"]["command_center"];
        let mut answer = ballot["body"]["answers"][0].clone();
        answer["id"] = json!(20);
        answer["version"] = json!(41);
        answer["group"] = json!(88);
        answer["request"] = json!(12);
        answer["references"] = json!([]);
        answer["epoch"] = json!("epoch");
        answer["role_policy"] = json!(ROLE_POLICY);
        answer["model_binding"]["grant"] = answer["models"].clone();
        c["answers"] = json!([answer]);
        c["next"]["88"]["kind"] = json!("activate");
        c["requests"][0]["approval"] = json!("activate");
    }

    fn waiting(s: &Value, policy: &Value) {
        assert!(step(s, policy, 88, NOW).unwrap()["wait"].is_string());
    }

    #[test]
    fn preflight_failure_is_not_a_reservation_or_an_automatic_regrant() {
        let mut s = snapshot();
        let mut p = policy();
        p["jobs"][0]["paid"] = json!(true);
        p["jobs"][0]["allow_failover"] = json!(true);
        p["jobs"][0]["fingerprint"] = json!(hash("original"));
        let original = step(&s, &p, 88, NOW - 30).unwrap();
        answered(&mut s, &original);
        let grant = original["body"]["answers"][0]["models"].clone();
        let until = original["body"]["answers"][0]["until"].clone();
        let binding = json!({"grant":grant});
        s["items"][0].as_object_mut().unwrap().extend(
            json!({"origin":"KM-R1/simple/88","split":false,
            "checks":0,"review":"","author":"","reviewer":""})
            .as_object()
            .unwrap()
            .clone(),
        );
        s["build"] = json!("build");
        s["history"] = json!([{"time":NOW-10,"message":"模型预检未通过，未启动 · Codex 不可用，无法保证复核"}]);
        let c = &mut s["team"]["command_center"];
        c["answers"][0]["actor"] = json!(1);
        c["permits"] = json!([{"id":11,"op":"activate","groups":[88],"answers":[20],"version":42,
            "actor":1,"epoch":"epoch","time":NOW-20,"until":until,"limit":3,"models":grant,
            "retry":0,"overlap":false,"pending":null,"used":55}]);
        c["requests"][0]["active"] = json!(false);
        c["requests"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":13,"job":88,"group":88,
            "attempt":0,"run":0,"phase":"work","kind":"dispatch","active":true,"version":43,
            "approval":"approval","key":"next","affected":[88],"references":[]}));
        c["next"]["88"] = json!({"kind":"approval","key":"next","request":13});
        s["team"]["gateway"] = json!({"epoch":"replacement","codex_binding_sha256":hash("new"),
            "codex":{"version":43,"remaining":0,"pending":null,"failures":0,"used":55,
            "same_epoch":false,"enabled":false,"groups":[88],"retry_left":0,"until":until,"models":binding}});
        p["epoch"] = json!("replacement");
        p["build"] = json!("build");
        p["routine"] = json!({"until":NOW+900});
        waiting(&s, &p);
        p["routine"]["preflight_resume"] = json!({"job":88,"request":13,"permit":11,"version":43,
            "failure_time":NOW-10,"codex_sha256":hash("new"),"until":NOW+600});
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["op"], "ballot", "{ballot}");
        let mut fresh = ballot["body"]["answers"][0].clone();
        assert_eq!(fresh["models"], grant);
        assert_eq!(fresh["until"], NOW + 600);
        for (path, value) in [
            ("/items/0/attempt", json!(1)),
            ("/items/0/run", json!(82)),
            (
                "/team/command_center/audit/operations",
                json!([{"job":88,"group":99,"permit":1}]),
            ),
            (
                "/team/command_center/audit/operations",
                json!([{"job":99,"group":99,"permit":11}]),
            ),
            ("/team/command_center/permits/0/op", json!("withdraw")),
            ("/team/command_center/permits/0/version", json!(40)),
            ("/team/gateway/codex/used", json!(56)),
            ("/team/gateway/codex/pending", json!(12)),
            ("/team/gateway/codex/remaining", json!(1)),
            ("/team/gateway/codex_binding_sha256", json!(hash("other"))),
            ("/team/gateway/codex/same_epoch", json!(true)),
            ("/history/0/time", json!(NOW - 40)),
            ("/history/0/message", json!("not proven")),
        ] {
            let mut changed = s.clone();
            *changed.pointer_mut(path).unwrap() = value;
            waiting(&changed, &p);
        }
        fresh.as_object_mut().unwrap().extend(json!({"id":21,"actor":1,"group":88,"time":NOW,
            "version":43,"request":13,"references":[],"epoch":"replacement","role_policy":ROLE_POLICY,
            "model_binding":binding}).as_object().unwrap().clone());
        let c = &mut s["team"]["command_center"];
        c["answers"].as_array_mut().unwrap().push(fresh);
        c["next"]["88"]["kind"] = json!("activate");
        c["requests"][1]["approval"] = json!("activate");
        let act = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(act["body"]["op"], "activate", "{act}");
        assert_eq!(act["body"]["models"], grant);
        assert_eq!(act["body"]["limit"], 3);
        assert!(step(&s, &p, 88, NOW + 600).unwrap()["wait"].is_string());
        s["team"]["command_center"]["permits"]
            .as_array_mut()
            .unwrap()
            .push(json!({"op":"activate","id":12,"groups":[88],"answers":[21]}));
        waiting(&s, &p);
    }

    #[test]
    fn ballots_then_activates_the_exact_live_answer_once() {
        let mut s = snapshot();
        let policy = policy();
        let ballot = step(&s, &policy, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["op"], "ballot");
        assert_eq!(ballot["body"]["answers"][0]["models"]["paid_calls"], 0);
        answered(&mut s, &ballot);
        let act = step(&s, &policy, 88, NOW).unwrap();
        assert_eq!(act["body"]["op"], "activate");
        assert_eq!(
            act["body"]["models"],
            ballot["body"]["answers"][0]["models"]
        );
        assert_eq!(act["body"]["until"], ballot["body"]["answers"][0]["until"]);
        s["team"]["command_center"]["permits"] =
            json!([{"groups":[88],"answers":[20],"op":"activate"}]);
        waiting(&s, &policy);
    }

    #[test]
    fn model_scope_allows_only_one_paid_start_and_respects_exhaustion() {
        let mut s = snapshot();
        let mut policy = policy();
        policy["jobs"][0]["paid"] = json!(true);
        policy["jobs"][0]["allow_revision"] = json!(true);
        let ballot = step(&s, &policy, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["answers"][0]["models"]["paid_calls"], 1);
        assert_eq!(ballot["body"]["answers"][0]["limit"], 6);
        let models = &mut s["team"]["resource_center"]["models"];
        models["account_status"] = json!("exhausted");
        models["account_exhaustion"] = json!({"run":40});
        assert!(policy["jobs"][0].get("allow_failover").is_none());
        assert!(new_model_wait(&s, &policy, &policy["jobs"][0]).is_some());
        waiting(&s, &policy);
        policy["jobs"][0]["allow_failover"] = json!(false);
        assert!(new_model_wait(&s, &policy, &policy["jobs"][0]).is_some());
        waiting(&s, &policy);
        policy["jobs"][0]["allow_failover"] = json!(true);
        assert!(new_model_wait(&s, &policy, &policy["jobs"][0]).is_none());
        let body = step(&s, &policy, 88, NOW).unwrap()["body"].clone();
        assert_eq!(body["answers"][0]["models"]["paid_calls"], 0);
        assert_eq!(body["answers"][0]["models"]["runtime_sha256"], "");
        s["team"]["resource_center"]["models"]["jobs"][0]["effective"]["tier"] = json!("fast");
        let edit = step(&s, &policy, 88, NOW).unwrap();
        assert_eq!(edit["area"], "resource_center");
        assert_eq!(edit["body"]["layer"]["tier"], "standard");
    }

    #[test]
    fn first_maker_preview_and_ballot_respect_each_job_and_prior_charges() {
        let mut s = snapshot();
        let mut p = policy();
        p["jobs"][0]["paid"] = json!(true);
        p["jobs"][0]["allow_failover"] = json!(true);
        s["team"]["command_center"]["audit"]["operations"] =
            json!([{"job":9,"group":9,"run":77,"event":"cost_pending"}]);
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["answers"][0]["models"]["paid_calls"], 1);
        assert!(new_model_wait(&s, &p, &p["jobs"][0]).is_none());
        for (key, value) in [
            ("prefer", json!("codex")),
            ("max_paid_calls", json!(0)),
            ("allow_deepseek", json!(false)),
        ] {
            let mut changed = s.clone();
            changed["team"]["resource_center"]["models"]["jobs"][0]["effective"][key] = value;
            let ballot = step(&changed, &p, 88, NOW).unwrap();
            let grant = &ballot["body"]["answers"][0]["models"];
            assert_eq!(grant["paid_calls"], 0);
            assert_eq!(grant["allow_failover"], false);
        }
        let mut conflicting = s.clone();
        conflicting["team"]["resource_center"]["models"]["account_status"] = json!("exhausted");
        assert!(new_model_wait(&conflicting, &p, &p["jobs"][0]).is_some());
        waiting(&conflicting, &p);
        conflicting["team"]["resource_center"]["models"]["account_status"] = json!("unknown");
        conflicting["team"]["resource_center"]["models"]["account_exhaustion"] = json!({"run":77});
        waiting(&conflicting, &p);
        p["runtime_sha256"] = json!("");
        assert!(new_model_wait(&s, &p, &p["jobs"][0]).is_some());
        waiting(&s, &p);
        p["jobs"][0]["complexity"] = json!("complex");
        assert!(new_model_wait(&s, &p, &p["jobs"][0]).is_none());
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["answers"][0]["models"]["paid_calls"], 0);
        s["team"]["resource_center"]["models"]["jobs"][0]["effective"]["prefer"] =
            json!("deepseek");
        assert!(new_model_wait(&s, &p, &p["jobs"][0]).is_some());
        waiting(&s, &p);
        s["team"]["command_center"]["permits"] = json!([{"groups":[88],"op":"withdraw"}]);
        assert!(new_model_wait(&s, &p, &p["jobs"][0]).is_none());
        waiting(&s, &p);
    }

    #[test]
    fn approval_and_activation_never_outlive_the_bound_routine_policy() {
        let mut s = snapshot();
        let mut p = policy();
        p["routine"] = json!({"until":NOW+120});
        p["jobs"][0]["fingerprint"] = json!(hash("original"));
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["answers"][0]["until"], NOW + 120);
        answered(&mut s, &ballot);
        let act = step(&s, &p, 88, NOW + 30).unwrap();
        assert_eq!(act["body"]["until"], NOW + 120);
        p["routine"]["until"] = json!(NOW + 90);
        waiting(&s, &p);
        p["routine"]["until"] = json!(NOW);
        waiting(&snapshot(), &p);
    }

    #[test]
    fn freezes_on_same_stage_defer_even_if_the_request_key_changes() {
        let mut s = snapshot();
        let c = &mut s["team"]["command_center"];
        let mut old = c["requests"][0].clone();
        old["key"] = json!("superseded");
        old["active"] = json!(false);
        c["requests"].as_array_mut().unwrap().push(old);
        c["answers"] = json!([{"key":"superseded","choice":"defer"}]);
        waiting(&s, &policy());
    }

    fn reviewed() -> Value {
        let mut s = snapshot();
        let binding = json!({"task":7,"revision":1,"digest":vec![7u8;32],"branch":2,
            "reviewer":1101,"seat":"Blind","context":1101});
        let c = &mut s["team"]["command_center"];
        c["next"]["88"]["kind"] = json!("acceptance");
        c["permits"] =
            json!([{"id":11,"op":"activate","groups":[88],"epoch":"epoch","until":NOW-1}]);
        let mut operations = Vec::new();
        for (run, phase, model, identity, payload) in [
            (99, "work", SOL, AUTHOR, "original case"),
            (101, "check", ASTRA, REVIEWER, "CLEAN"),
            (
                106,
                "review",
                ASTRA,
                REVIEWER,
                "PASS\nVerified against original case",
            ),
        ] {
            let pick = json!({"executor":"codex","model":model,"tier":"standard"});
            let result_binding = if phase == "work" {
                Value::Null
            } else {
                binding.clone()
            };
            let start_binding = if phase == "review" {
                binding.clone()
            } else {
                Value::Null
            };
            let start_session = if phase == "review" {
                json!(hash(identity))
            } else {
                Value::Null
            };
            let start = json!({"executor":"codex","epoch":"epoch","role_policy":ROLE_POLICY,
                "fence":run,"input_sha256":hash("input"),"selection":pick,"binding":start_binding,
                "session_sha256":start_session});
            let launched = json!({"wrapper":true,"started_sha256":hash("pid")});
            let result = json!({"epoch":"epoch","fence":run,"input_sha256":hash("input"),
                "started_sha256":hash("pid"),"result_sha256":hash("result"),"digest":hash(payload),
                "valid":true,"transport_ok":true,"binding":result_binding,"session_sha256":hash(identity),
                "meter":{"reported_model":model},"next_state":if phase=="review"{"acceptance"}else{"queued"}});
            for (event, facts) in [
                ("reserved", start),
                ("launched", launched),
                ("receipt", result),
            ] {
                operations.push(
                    json!({"job":88,"group":88,"attempt":1,"run":run,"permit":11,
                    "time":NOW-5,"phase":phase,"event":event,"facts":facts}),
                );
            }
            if phase == "review" {
                s["items"][0] = json!({"id":88,"group":88,"task":7,"attempt":1,"run":run,"state":"acceptance",
                    "phase":"review","candidate":"original case","author":AUTHOR,"reviewer":REVIEWER,
                    "review":payload,"binding":binding,"selection":pick,"plan":{"held":false,"cancelled":false}});
            }
        }
        s["team"]["command_center"]["audit"]["operations"] = json!(operations);
        s
    }

    #[test]
    fn preflight_pin_cannot_reopen_paid_work_after_a_verified_return() {
        let mut p = policy();
        p["routine"] = json!({"preflight_resume":{"job":88,"permit":97,"until":NOW-1}});
        p["jobs"][0]["paid"] = json!(true);
        p["jobs"][0]["repair_return"] = json!(true);
        p["jobs"][0]["fingerprint"] = json!(hash("original"));
        let mut s = reviewed();
        let note = "fixture|expected|observed";
        let review = format!("RETURN\n{note}");
        let card = &mut s["items"][0];
        card["state"] = json!("returned");
        card["phase"] = json!("work");
        card["checks"] = json!(1);
        card["binding"] = Value::Null;
        card["error"] = json!("");
        card["review"] = json!(review);
        card["reason"] = json!(note);
        card["prior"] = json!([{"attempt":1,"candidate":"original case","author":AUTHOR,
            "reviewer":REVIEWER,"reason":note,"review":review}]);
        s["team"]["gateway"]["codex"]["enabled"] = json!(false);
        s["team"]["gateway"]["codex"]["same_epoch"] = json!(true);
        let c = &mut s["team"]["command_center"];
        c["next"]["88"]["reason"] = json!("独验退回");
        c["permits"] = json!([{"id":97,"groups":[88],"epoch":"old","op":"activate"},
            {"id":98,"groups":[88],"op":"activate","limit":3,"epoch":"epoch","until":NOW+60,
             "models":{"job":88,"paid_calls":1,"allow_revision":false}}]);
        let ops = &mut c["audit"]["operations"];
        for row in ops.as_array_mut().unwrap() {
            row["permit"] = json!(98);
        }
        ops[0]["facts"]["executor"] = json!("deepseek-harness");
        ops[0]["facts"]["selection"] =
            json!({"executor":"deepseek-harness","model":DEEPSEEK,"tier":"standard"});
        ops[2]["facts"]["provider"] = json!({"model":DEEPSEEK});
        ops[8]["facts"]["binding"] = Value::Null;
        ops[8]["facts"]["digest"] = json!(hash(&review));
        ops[8]["facts"]["next_state"] = json!("returned");
        let retry = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(retry["body"]["op"], "retry", "{retry}");
        assert!(step(&s, &p, 88, NOW + 60).unwrap()["wait"].is_string());
        let mut bad = s.clone();
        bad["team"]["command_center"]["audit"]["operations"][2]["permit"] = json!(97);
        waiting(&bad, &p);
        s["items"][0]["state"] = json!("queued");
        s["items"][0]["reason"] = json!(format!(
            "{note}\n{}",
            retry["body"]["reason"].as_str().unwrap()
        ));
        let c = &mut s["team"]["command_center"];
        c["next"]["88"] = json!({"kind":"approval","request":12,"key":"current"});
        c["requests"][0]["attempt"] = json!(1);
        c["requests"][0]["run"] = json!(106);
        let ballot = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["op"], "ballot", "{ballot}");
        answered(&mut s, &ballot);
        let activation = step(&s, &p, 88, NOW).unwrap();
        assert_eq!(activation["body"]["op"], "activate", "{activation}");
        for grant in [&ballot["body"]["answers"][0], &activation["body"]] {
            assert_eq!(grant["limit"], 3);
            assert!(grant["models"].is_null() && grant["route"].is_null());
        }
    }

    #[test]
    fn acceptance_checks_v3_slots_even_after_pass_with_matching_title() {
        let title = "[KM-SUP-1-WATCH-HEARTBEAT] 监听窗口可选心跳与回执分列";
        let mut p = policy();
        p["jobs"][0]["required"] = json!([title]);
        let decide = |candidate: &str| {
            let mut s = reviewed();
            s["items"][0]["title"] = json!(title);
            s["items"][0]["detail"] = json!(format!("{title}\n插槽 v3。"));
            s["items"][0]["candidate"] = json!(candidate);
            s["team"]["command_center"]["audit"]["operations"][2]["facts"]["digest"] =
                json!(hash(candidate));
            step(&s, &p, 88, NOW).unwrap()
        };
        let valid = format!(
            "{title}\n@@1\n            first()\n@@2\n    second()\n@@3\n        third()\n@@END"
        );
        let invalid = decide(&valid.replace("@@3", "@@2"));
        assert!(
            invalid["wait"].as_str().unwrap().contains("插槽 v3"),
            "{invalid}"
        );
        assert_eq!(decide(&valid)["body"]["op"], "accept");
    }

    #[test]
    fn accepts_existing_candidate_only_with_three_bound_proofs() {
        let s = reviewed();
        let policy = policy();
        assert_eq!(step(&s, &policy, 88, NOW).unwrap()["body"]["op"], "accept");
        let mut altered = s.clone();
        altered["items"][0]["candidate"] = json!("original case changed since work");
        waiting(&altered, &policy);
        altered = s.clone();
        altered["items"][0]["reviewer"] = json!(AUTHOR);
        waiting(&altered, &policy);
        altered = s.clone();
        altered["team"]["command_center"]["audit"]["operations"][8]["facts"]["meter"] = Value::Null;
        assert_eq!(
            step(&altered, &policy, 88, NOW).unwrap()["body"]["op"],
            "accept"
        );
        altered["team"]["command_center"]["audit"]["operations"][8]["facts"]["meter"]["reported_model"] =
            json!(SOL);
        waiting(&altered, &policy);
        altered = s.clone();
        altered["team"]["command_center"]["audit"]["operations"][5]["facts"]["binding"]["branch"] =
            json!(77);
        waiting(&altered, &policy);
        let mut missing = policy;
        missing["jobs"][0]["required"] = json!(["absent term"]);
        waiting(&s, &missing);
    }

    #[test]
    fn an_old_work_receipt_can_continue_without_repeating_work() {
        let mut s = snapshot();
        let reviewed = reviewed();
        let card = &mut s["items"][0];
        let finished = &reviewed["items"][0];
        for field in ["candidate", "author", "attempt", "task"] {
            card[field] = finished[field].clone();
        }
        card["phase"] = json!("check");
        card["run"] = json!(99);
        let c = &mut s["team"]["command_center"];
        c["requests"][0]["phase"] = json!("check");
        c["requests"][0]["attempt"] = json!(1);
        c["requests"][0]["run"] = json!(99);
        c["permits"] = reviewed["team"]["command_center"]["permits"].clone();
        c["permits"][0]["until"] = json!(NOW + 60);
        c["audit"]["operations"] =
            json!(&rows(&reviewed["team"]["command_center"]["audit"]["operations"])[..3]);
        let policy = policy();
        let ballot = step(&s, &policy, 88, NOW).unwrap();
        assert_eq!(ballot["body"]["answers"][0]["limit"], 2);
        assert!(ballot["body"]["answers"][0]["models"].is_null());
        s["team"]["command_center"]["permits"][0]["op"] = json!("withdraw");
        waiting(&s, &policy);
    }

    #[test]
    fn evidence_requires_external_confirmation_and_every_bound_native_gate() {
        let mut s = reviewed();
        let mut policy = policy();
        policy["jobs"][0]["accept"] = json!("evidence");
        waiting(&s, &policy);
        policy["jobs"][0]["evidence_ready"] = json!(true);
        assert_eq!(step(&s, &policy, 88, NOW).unwrap()["body"]["op"], "accept");
        s["items"][0]["validation"] = json!(41);
        waiting(&s, &policy);
        s["team"]["validation_gates"] =
            json!([{"job":88,"approval":41,"ready":true,"pending":false}]);
        assert_eq!(step(&s, &policy, 88, NOW).unwrap()["body"]["op"], "accept");
        s["team"]["validation_gates"][0]["pending"] = json!(true);
        waiting(&s, &policy);
    }
}
