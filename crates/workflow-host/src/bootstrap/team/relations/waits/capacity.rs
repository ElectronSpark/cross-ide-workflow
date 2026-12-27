use super::*;

pub(super) struct Resources<'a> {
    pools: BTreeMap<&'a str, &'a Value>,
    holders: BTreeMap<&'a str, Vec<&'a Value>>,
    demands: BTreeMap<(u64, &'a str), &'a Value>,
    grants: &'a Value,
}

#[derive(Default)]
pub(super) struct Demand {
    pub parts: Vec<Value>,
    pub permission_missing: bool,
    pub external: bool,
    pub blockers: BTreeSet<u64>,
}

impl<'a> Resources<'a> {
    pub(super) fn new(center: &'a Value) -> Result<Self, Error> {
        let mut data = Self {
            pools: BTreeMap::new(),
            holders: BTreeMap::new(),
            demands: BTreeMap::new(),
            grants: &center["grants"],
        };
        for p in rows(&center["pools"]) {
            data.pools.insert(name(&p["name"])?, p);
        }
        for d in rows(&center["dependencies"]["current"]) {
            data.demands
                .insert((number(&d["job"])?, name(&d["phase"])?), d);
        }
        for lease in rows(&center["leases"]).filter(|l| l["state"] == "held") {
            data.holders
                .entry(name(&lease["pool"])?)
                .or_default()
                .push(lease);
        }
        Ok(data)
    }

    // Availability is assessed before grants by the resource center. A busy
    // candidate alone cannot prove a release will satisfy this job's grant.
    fn permitted(&self, j: &Job, row: &Value, units: u64) -> bool {
        rows(self.grants).any(|g| {
            let s = &g["scope"];
            g["valid"] == true
                && g["remaining"].as_u64().is_some_and(|n| n >= units)
                && s["pool"] == row["pool"]
                && s["generation"] == row["generation"]
                && rows(&s["jobs"]).any(|id| *id == j.id)
                && rows(&s["phases"]).any(|v| *v == j.phase)
                && rows(&s["actions"]).any(|v| *v == row["action"])
        })
    }

    pub(super) fn assess(&self, j: &Job, graph: &mut Graph) -> Result<Demand, Error> {
        let mut out = Demand::default();
        let id = j.id;
        let Some(d) = self.demands.get(&(id, j.phase.as_str())) else {
            return Ok(out);
        };
        out.external = d["mode"] != "forecast";
        for part in rows(&d["parts"]) {
            let mut candidates = Vec::new();
            let mut open = false;
            let mut missing = false;
            let mut busy = BTreeSet::<u64>::new();
            let unsatisfied =
                part["skipped"] != true && part["picked"].as_u64() < part["required"].as_u64();
            for c in rows(&part["candidates"]) {
                let key = name(&c["pool"])?;
                if filter::sensitive(key) {
                    open = true;
                    continue;
                }
                let pool = self.pools.get(key).copied().unwrap_or(&Value::Null);
                let units = number(&c["units"])?;
                let mut holders = BTreeSet::new();
                let mut verified = true;
                for l in self.holders.get(key).into_iter().flatten() {
                    holders.insert(number(&l["job"])?);
                    verified &= l["generation"] == pool["generation"];
                }
                let mut status = name(&c["status"])?;
                let mut permission_missing = status == "permission";
                if status == "busy" {
                    permission_missing = !self.permitted(j, c, units);
                    if pool["available"] != true {
                        status = "offline";
                    } else if !verified
                        || holders.is_empty()
                        || pool["generation"] != c["generation"]
                        || holders.contains(&id)
                        || (c["exclusive"] != true
                            && pool["free"].as_u64().is_some_and(|n| n >= units))
                    {
                        status = "conflict";
                    }
                }
                if status != "skipped" {
                    graph.demand.entry(key.into()).or_default().insert(id);
                    graph
                        .edges
                        .push(json!({"kind":"needs","job":id,"pool":key,"status":status,
                        "permission_missing":permission_missing,"units":units}));
                }
                if unsatisfied {
                    missing |= permission_missing;
                    match status {
                        "busy" if !permission_missing => busy.extend(&holders),
                        "ready" | "held" => (),
                        _ => open = true,
                    }
                }
                candidates.push(json!({"pool":key,"status":status,"units":units,"unit":safe(&pool["unit"],""),
                    "exclusive":c["exclusive"],"free":pool["free"],"capacity":pool["capacity"],
                    "generation":pool["generation"],"holders":holders,"permission_missing":permission_missing}));
            }
            if unsatisfied {
                out.permission_missing |= missing;
                out.external |= open || busy.is_empty();
                out.blockers.extend(busy);
            }
            out.parts
                .push(json!({"kind":part["kind"],"required":part["required"],
                "picked":part["picked"],"skipped":part["skipped"],"candidates":candidates}));
        }
        Ok(out)
    }
}
