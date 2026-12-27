//! Per-source digests plus an independently stored tip in the same ledger transaction.
//! This detects inconsistent history; it is not a signature or an external trust root.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn audit_chain(entries: &[(u64, &str, &str)]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    let mut previous = "";
    let mut last_id = 0_u64;

    for &(id, prev, digest) in entries {
        if last_id.checked_add(1) != Some(id)
            || prev != previous
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            || !seen.insert(digest)
        {
            return false;
        }
        last_id = id;
        previous = digest;
    }

    true
}

#[derive(Serialize, Deserialize)]
pub(super) struct Entry {
    id: u64,
    previous: String,
    digest: String,
    source: String,
    imported: bool,
}
const TIP: &str = "command_audit_tip";

fn sources(c: &Center) -> BTreeMap<String, Value> {
    let mut rows = BTreeMap::new();
    for (kind, values) in [
        ("turn", &c.turns),
        ("request", &c.requests),
        ("reference", &c.links),
        ("answer", &c.answers),
        ("permit", &c.permits),
        ("operation", &c.operations),
    ] {
        for (idx, value) in values.iter().enumerate() {
            let mut v = value.clone();
            if kind == "request"
                && let Some(obj) = v.as_object_mut()
            {
                obj.remove("active");
            }
            rows.insert(format!("{kind}/{}", idx + 1), v);
        }
    }
    rows
}

fn hash(entry: &Entry, v: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            json!([
                PROJECT,
                "s76",
                entry.id,
                entry.previous,
                entry.source,
                entry.imported,
                v
            ])
            .to_string()
        )
    )
}

fn extend(c: &mut Center, imported: bool) {
    let rows = sources(c);
    let log = c.trail.get_or_insert_default();
    let mut previous = log.last().map(|x| x.digest.clone()).unwrap_or_default();
    let existing: BTreeSet<_> = log.iter().map(|x| x.source.clone()).collect();
    for (source, v) in rows {
        if existing.contains(&source) {
            continue;
        }
        let mut row = Entry {
            id: log.len() as u64 + 1,
            source,
            previous,
            imported,
            digest: String::new(),
        };
        row.digest = hash(&row, &v);
        previous = row.digest.clone();
        log.push(row);
    }
}

fn consistent(c: &Center, tip: Option<&[u8]>) -> bool {
    let Some(log) = &c.trail else {
        return tip.is_none() && c.operations.is_empty();
    };
    let entries: Vec<_> = log
        .iter()
        .map(|x| (x.id, x.previous.as_str(), x.digest.as_str()))
        .collect();
    let mut rows = sources(c);
    let head = log.last().map(|x| x.digest.as_bytes()).unwrap_or_default();
    tip == Some(head)
        && log.len() == rows.len()
        && audit_chain(&entries)
        && log.iter().all(|x| {
            rows.remove(&x.source)
                .is_some_and(|v| hash(x, &v) == x.digest)
        })
}

pub(super) fn valid(tx: &dyn Tx, c: &Center) -> Result<bool, Error> {
    Ok(consistent(c, tx.get("office", TIP)?.as_deref()))
}

pub(super) fn begin(c: &mut Center) {
    if c.trail.is_none() {
        extend(c, true);
    }
}

pub(super) fn seal(tx: &mut dyn Tx, c: &mut Center) -> Result<(), Error> {
    extend(c, false);
    let tip = c
        .trail
        .as_ref()
        .and_then(|v| v.last())
        .map(|x| x.digest.as_bytes())
        .unwrap_or_default();
    tx.put("office", TIP, tip.to_vec())
}

pub(super) fn project(tx: &dyn Tx, c: &Center, s: &Office) -> Result<Value, Error> {
    let log = c.trail.as_deref().unwrap_or_default();
    let reserved: BTreeSet<_> = c
        .operations
        .iter()
        .filter(|row| row["event"] == "reserved")
        .filter_map(|row| row["run"].as_u64())
        .collect();
    let legacy: Vec<_> = s
        .items
        .iter()
        .filter(|j| j.run > 0 && !reserved.contains(&j.run))
        .map(|j| {
            json!({"job":j.id,"group":j.group,"run":j.run,"attempt":j.attempt,"state":j.state,
            "phase":j.phase,"prior":j.prior.len()})
        })
        .collect();
    let ok = valid(tx, c)?;
    Ok(
        json!({"ok":ok,"count":log.len(),"head":log.last().map(|e|&e.digest),
      "imported":log.iter().filter(|x|x.imported).count(),"operations":if ok {c.operations.as_slice()}else{&[]},
      "legacy":legacy}),
    )
}

pub(super) fn append(tx: &mut dyn Tx, j: &Job, event: &str, facts: Value) -> Result<(), Error> {
    let mut c = load(tx)?;
    if !valid(tx, &c)? {
        return if event == "reserved" {
            Err(Error::InvalidData)
        } else {
            Ok(())
        };
    }
    begin(&mut c);
    if c.operations
        .iter()
        .any(|v| v["job"] == j.id && v["run"] == j.run && v["event"] == event)
    {
        return Ok(());
    }
    let permit = if event == "reserved" {
        c.permits
            .last()
            .filter(|p| {
                p["groups"]
                    .as_array()
                    .is_some_and(|v| v.contains(&json!(j.group)))
                    && matches!(
                        p["op"].as_str(),
                        Some("codex_budget" | "activate" | "narrow")
                    )
                    && p["epoch"] == facts["epoch"]
            })
            .and_then(|p| p["id"].as_u64())
    } else {
        c.operations
            .iter()
            .find(|o| o["run"] == j.run && o["job"] == j.id && o["event"] == "reserved")
            .and_then(|v| v["permit"].as_u64())
    };
    let id = c.operations.len() + 1;
    c.operations.push(
        json!({"id":id,"run":j.run,"job":j.id,"group":j.group,"attempt":j.attempt,
        "phase":j.phase,"event":event,"permit":permit,"time":now(),"facts":facts}),
    );
    save(tx, &mut c)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inconsistent_source_stops_next_reservation_and_retains_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&temp.path().join("db"), PROJECT).unwrap();
        db.transact(|tx| {
            let mut s = Office::default();
            s.native
                .apply(
                    &json!({"op":"codex_budget","version":0,"limit":3,"until":now()+900,
                "evidence":"isolated","groups":[1]}),
                    "e",
                    now(),
                    &[1],
                )
                .unwrap();
            s.put(tx)?;
            let mut c = Center::default();
            c.answers.push(json!({"choice":"reject"}));
            save(tx, &mut c)?;
            assert!(valid(tx, &load(tx)?)?);
            c.answers[0]["choice"] = json!("approve");
            tx.put("office", "command_center", serde_json::to_vec(&c).unwrap())?;
            Ok(())
        })
        .unwrap();
        db.transact(|tx| {
            let mut s = Office::get(tx)?;
            assert!(!valid(tx, &load(tx)?)?);
            assert!(apply(tx, &mut s, &json!({"op":"ballot"}), "e")?.is_err());
            assert!(s.native.ready_for("e", 1));
            assert!(!super::super::before_dispatch(tx, "e")?);
            let mut stopped = Office::get(tx)?;
            assert!(!stopped.native.ready_for("e", 1));
            assert!(
                apply(
                    tx,
                    &mut stopped,
                    &json!({"op":"withdraw","evidence":"stop"}),
                    "e"
                )?
                .is_ok()
            );
            assert!(!valid(tx, &load(tx)?)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn imported_history_is_explicit_and_all_sources_are_checked() {
        let mut c = Center::default();
        c.requests.push(json!({"id":1,"active":true}));
        begin(&mut c);
        c.answers.push(json!({"id":1,"choice":"reject"}));
        extend(&mut c, false);
        let head = c.trail.as_ref().unwrap().last().unwrap().digest.clone();
        let ok = |c: &Center| consistent(c, Some(head.as_bytes()));
        assert!(ok(&c));
        assert!(c.trail.as_ref().unwrap()[0].imported);
        assert!(!c.trail.as_ref().unwrap()[1].imported);
        c.requests[0]["active"] = json!(false);
        assert!(ok(&c));
        c.answers[0]["choice"] = json!("approve");
        assert!(!ok(&c));
        c.answers[0]["choice"] = json!("reject");
        c.trail.as_mut().unwrap()[1].previous.clear();
        assert!(!ok(&c));
        c.trail = None;
        assert!(!ok(&c));
        assert!(!audit_chain(&[
            (1, "", &"a".repeat(64)),
            (2, &"a".repeat(64), &"a".repeat(64))
        ]));
    }
}
