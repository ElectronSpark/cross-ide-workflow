//! Resource drift is a reason to recheck the original run. The delivery
//! projection, not the order of jobs or a resource name, proves invalidation.
use super::*;

fn changed(center: &Value, scope: &BTreeSet<u64>) -> Result<Vec<Value>, Error> {
    let mut generations = BTreeMap::new();
    for pool in rows(&center["pools"]) {
        generations.insert(name(&pool["name"])?, number(&pool["generation"])?);
    }
    let mut changes = Vec::new();
    for lease in rows(&center["leases"]).filter(|l| l["state"] == "released") {
        let job = number(&lease["job"])?;
        let pool = name(&lease["pool"])?;
        if !scope.contains(&job) || filter::sensitive(pool) {
            continue;
        }
        let before = number(&lease["generation"])?;
        if let Some(&after) = generations.get(pool)
            && before != after
        {
            changes.push(json!({"job":job,"pool":pool,"run":number(&lease["run"])?,
                "phase":lease["phase"],"before":before,"after":after}));
        }
    }
    Ok(changes)
}

pub(super) fn annotate(
    result: &mut Value,
    board: &Value,
    center: &Value,
    scope: &BTreeSet<u64>,
) -> Result<(), Error> {
    let mut redo = BTreeSet::new();
    let mut preserved = BTreeSet::new();
    let mut steps = Vec::new();
    for row in rows(&result["jobs"]).filter(|j| j["state"] == "done") {
        preserved.insert(number(&row["id"])?);
    }
    for card in rows(&board["deliveries"])
        .filter(|d| d["read_only"] == false)
        .flat_map(|d| rows(&d["cards"]))
    {
        let Some(job) = card["group"].as_u64().filter(|id| scope.contains(id)) else {
            continue;
        };
        if card["signed"] != true
            || card["joint"] != true
            || card["cancelled"] == true
            || card["covered"] == true
        {
            continue;
        }
        // A superseding proof can repair just one stage. Follow only explicit
        // predecessor references from withdrawals on this attempt and run.
        let mut revoked = BTreeSet::new();
        let mut invalid = BTreeMap::new();
        for proof in rows(&card["proofs"]).filter(|p| {
            p["attempt"] == card["attempt"] && p["run"] == card["run"] && p["valid"] == false
        }) {
            if !proof["revoked"].is_null()
                || proof["previous"]
                    .as_u64()
                    .is_some_and(|p| revoked.contains(&p))
            {
                let id = number(&proof["id"])?;
                revoked.insert(id);
                let stage = name(&proof["stage"])?;
                if card[stage] == "required" {
                    invalid.insert(stage, id);
                }
            }
        }
        for stage in ["integration", "verification", "release"] {
            if let Some(proof) = invalid.get(stage) {
                redo.insert(job);
                preserved.remove(&job);
                steps.push(json!({"job":job,"run":card["run"],"stage":stage,"proof":proof}));
            }
        }
    }
    result["changes"] = json!(changed(center, scope)?);
    result["redo"] = json!(redo);
    result["redo_steps"] = json!(steps);
    result["preserved"] = json!(preserved);
    Ok(())
}
