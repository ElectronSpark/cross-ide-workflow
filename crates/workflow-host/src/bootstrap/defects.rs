//! Controller-only defect histories. Observations refer to original validation
//! records. No transition here opens a job or grants another dispatch.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
mod evidence;
mod history;
#[cfg(test)]
mod tests;
use evidence::{Catalog, Proof};

const DATA: &str = "defects";
const TIP: &str = "defects_tip";

fn retry_result(
    same_failure: u32,
    attempts: u32,
    limit: u32,
    unresolved: bool,
    validated: bool,
) -> &'static str {
    if unresolved {
        "hold"
    } else if validated {
        "verified"
    } else if same_failure >= 2 || attempts >= limit || limit > 3 {
        "escalate"
    } else {
        "retry"
    }
}

fn normalized(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn check(values: &[&str]) -> R<()> {
    if values.iter().any(|v| {
        v.trim().is_empty()
            || v.chars().count() > 500
            || v.contains('\0')
            || team::filter::sensitive(v)
    }) {
        return Err("请提供非空的脱敏记录，每项不超过 500 字".into());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    job: u64,
    before: u64,
    symptom: String,
    input: String,
    expected: String,
    actual: String,
    cause: String,
    failed_plan: String,
    guard: String,
    adjacent: String,
    owner: String,
    limit: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    evidence: Proof,
    change: String,
    finding: String,
    at: u64,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Relation {
    DifferentCause,
    Recurrence,
    Unrelated,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    other: u64,
    kind: Relation,
    reason: String,
    at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Defect {
    id: u64,
    version: u64,
    at: u64,
    original: Original,
    before: Proof,
    revisions: Vec<Revision>,
    links: Vec<Link>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    cases: Vec<Defect>,
    log: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Open(Original),
    Record {
        id: u64,
        version: u64,
        evidence: u64,
        change: String,
        finding: String,
    },
    Link {
        id: u64,
        version: u64,
        other: u64,
        kind: Relation,
        reason: String,
    },
}

impl Book {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        match (tx.get("office", DATA)?, tx.get("office", TIP)?) {
            (None, None) => Ok(Self::default()),
            (Some(bytes), Some(tip)) if Sha256::digest(&bytes)[..] == tip[..] => {
                let book: Self = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
                book.validate()?;
                Ok(book)
            }
            _ => Err(Error::InvalidData),
        }
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, Sha256::digest(&bytes).to_vec())?;
        tx.put("office", DATA, bytes)
    }
}

pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    team::filter::strict(bytes)?;
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "缺陷操作字段不完整或有误".into())
}

pub(super) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    b: &Value,
    actor: u64,
    request: &str,
) -> Result<R<Value>, Error> {
    if actor != 1 {
        return Ok(Err("仅限主控登记缺陷依据".into()));
    }
    let Ok(change) = serde_json::from_value::<Change>(b.clone()) else {
        return Ok(Err("缺陷请求无效".into()));
    };
    let mut book = Book::load(tx)?;
    let catalog = Catalog::load(tx, s)?;
    let at = now();
    let result = book.change(change, &catalog, at);
    if let Ok(reply) = &result {
        book.log.push(
            json!({"id":book.log.len()+1,"case":reply["id"],"version":reply["version"],
            "actor":actor,"request":request,"at":at,"op":b["op"]}),
        );
        book.save(tx)?;
    }
    Ok(result)
}

pub(super) fn query(tx: &dyn Tx, bytes: &[u8]) -> Result<R<Value>, Error> {
    if let Err(message) = team::filter::strict(bytes) {
        return Ok(Err(message));
    }
    let envelope: Value = serde_json::from_slice(bytes).map_err(|_| Error::InvalidData)?;
    if envelope != json!({"area":"defect_query","body":{"op":"catalog"}}) {
        return Ok(Err("请从缺陷簿读取本工程的原记录".into()));
    }
    let s = Office::get(tx)?;
    let book = Book::load(tx)?;
    let catalog = Catalog::load(tx, &s)?;
    Ok(Ok(book.view(&catalog, &s)?))
}
