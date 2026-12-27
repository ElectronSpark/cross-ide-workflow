//! Pool names are the sole capacity identities. Aliases and grants add no units.
use super::*;

#[derive(Serialize, Default)]
struct Capacity {
    capacity: u64,
    held: u64,
    free: u64,
    unknown: usize,
}

impl Capacity {
    fn include(&mut self, pool: &Value) -> Result<(), Error> {
        let (Some(total), Some(held), Some(free)) = (
            pool["capacity"].as_u64(),
            pool["held"].as_u64(),
            pool["free"].as_u64(),
        ) else {
            self.unknown += 1;
            return Ok(());
        };
        if total == 0
            || held > total
            || free > total - held
            || (pool["available"] != true && free != 0)
        {
            return Err(Error::InvalidData);
        }
        self.capacity = self.capacity.checked_add(total).ok_or(Error::InvalidData)?;
        self.held = self.held.checked_add(held).ok_or(Error::InvalidData)?;
        self.free = self.free.checked_add(free).ok_or(Error::InvalidData)?;
        Ok(())
    }
}

pub(super) fn build(matches: &[Value], model: &Value) -> Result<Value, Error> {
    let mut tree = Tree::default();
    tree.node("catalog", "", "project", PROJECT, json!({}))?;
    let mut units = BTreeMap::<&str, Capacity>::new();
    let mut holders = BTreeMap::<&str, Vec<Value>>::new();
    let mut grants = BTreeMap::<&str, Vec<Value>>::new();
    for l in rows(&model["leases"]).filter(|l| l["state"] == "held") {
        holders.entry(name(&l["pool"])?).or_default().push(json!({
            "job":l["job"],"run":l["run"],"units":l["units"],"exclusive":l["exclusive"],
            "generation":l["generation"],"grant":l["grant"],"until":l["until"]
        }));
    }
    for g in rows(&model["grants"]).filter(|g| g["valid"] == true) {
        let scope = &g["scope"];
        grants
            .entry(name(&scope["pool"])?)
            .or_default()
            .push(json!({
                "id":g["id"],"generation":scope["generation"],"jobs":scope["jobs"],
                "actions":scope["actions"],"phases":scope["phases"],"units":scope["units"],
                "remaining":g["remaining"],"until":scope["until"]
            }));
    }
    let mut pools = BTreeMap::new();
    for p in rows(&model["pools"]) {
        if pools.insert(name(&p["name"])?, p).is_some() {
            return Err(Error::InvalidData);
        }
    }
    for hit in matches {
        let id = name(&hit["id"])?;
        let pool = pools.remove(id).ok_or(Error::InvalidData)?;
        if ["capacity", "generation", "held", "free", "available"]
            .iter()
            .any(|&field| hit.get(field).is_some_and(|v| *v != pool[field]))
        {
            return Err(Error::InvalidData);
        }
        let mode = name(&pool["mode"])?;
        let dir = format!("directory:{mode}");
        if !tree.keys.contains(&dir) {
            let label = match mode {
                "logical" => "逻辑资源",
                "observed" => "观测资源 · 试验",
                "controlled" => "受控资源 · 试验",
                _ => return Err(Error::InvalidData),
            };
            tree.node(&dir, "catalog", "directory", label, json!({}))?;
        }
        let parent = format!("pool:{id}");
        let key = format!("resource:{id}");
        let unit = name(&pool["unit"])?;
        let generation = number(&pool["generation"])?;
        if !filter::sensitive(unit) {
            units.entry(unit).or_default().include(pool)?;
        }
        tree.node(&parent, &dir, "pool", id, json!({"generation":generation}))?;
        // Reservations and usage refer to the very same held lease in this host.
        // There is no independent future booking ledger.
        let demand = rows(&model["dependencies"]["reverse"][id])
            .filter_map(|r| r["job"].as_u64())
            .collect::<BTreeSet<_>>();
        tree.node(
            &key,
            &parent,
            "resource",
            id,
            json!({
                "id":id, "version":generation, "unit":(!filter::sensitive(unit)).then_some(unit), "capacity":pool["capacity"],
                "held":pool["held"], "free":pool["free"], "available":pool["available"],
                "until":pool["until"], "band":pool["band"], "demand":demand,
                "holders":holders.remove(id).unwrap_or_default(),
                "grants":grants.remove(id).unwrap_or_default()
            }),
        )?;
        for alias in rows(&pool["aliases"]) {
            let alias = name(alias)?;
            if !filter::sensitive(alias) {
                tree.reference(&parent, &key, &format!("别名 · {alias}"))?;
            }
        }
    }
    Ok(tree.finish(json!({"units":units})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_scopes_are_never_more_capacity() {
        let model = json!({
            "pools":[
                {"name":"cpu","mode":"logical","aliases":["fast","build"],"generation":2,
                 "unit":"slot","capacity":4,"held":1,"free":3,"available":true},
                {"name":"disk","mode":"logical","generation":1,"unit":"gb","capacity":10,"held":0,"free":0,"available":false},
                {"name":"unresolved","mode":"observed","generation":1,"unit":"gb"},
                {"name":"hidden","mode":"logical","unit":"slot","capacity":99}
            ],
            "leases":[{"pool":"cpu","state":"held","job":2,"run":7,"units":1,"epoch":"secret"},
                      {"pool":"cpu","state":"released","job":3,"run":6,"units":1}],
            "grants":[{"id":1,"valid":true,"scope":{"pool":"cpu","jobs":[2],"evidence":"secret","units":3}}]
        });
        let result = build(
            &[
                json!({"id":"disk"}),
                json!({"id":"cpu"}),
                json!({"id":"unresolved"}),
            ],
            &model,
        )
        .unwrap();
        assert_eq!(result["summary"]["units"]["slot"]["capacity"], 4);
        assert_eq!(result["summary"]["units"]["gb"]["capacity"], 10);
        assert_eq!(result["summary"]["units"]["gb"]["unknown"], 1);
        assert_eq!(result["summary"]["units"]["gb"]["free"], 0);
        let nodes = &result["nodes"];
        assert_eq!(
            rows(nodes)
                .filter(|r| r["target"] == "resource:cpu")
                .count(),
            2
        );
        let cpu = rows(nodes).find(|r| r["key"] == "resource:cpu").unwrap();
        assert_eq!(rows(&cpu["holders"]).count(), 1);
        assert_eq!(cpu["holders"][0]["run"], 7);
        assert_eq!(cpu["grants"][0]["units"], 3);
        assert!(!result.to_string().contains("secret"));
        assert!(!result.to_string().contains("hidden"));
    }
}
