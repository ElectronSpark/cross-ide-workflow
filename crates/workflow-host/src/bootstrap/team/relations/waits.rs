//! Advisory snapshot only. Never enqueue a job, release a lease or invalidate a signature.
use super::*;
mod capacity;
mod evidence;
#[cfg(test)]
mod tests;

type Links = BTreeMap<u64, BTreeSet<u64>>;

// A candidate must remain blocked whichever holder releases its share.
// Removing a row recursively opens all rows that could use it as an exit.
fn closed_wait(held_by: &[(u64, Vec<u64>)], seeds: &[u64]) -> Vec<u64> {
    use std::collections::{BTreeSet, HashMap, VecDeque};
    let seeds: BTreeSet<u64> = seeds.iter().copied().collect();
    let mut remaining: BTreeSet<u64> = held_by
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| seeds.contains(id))
        .collect();
    let mut dependents: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut queue = VecDeque::new();
    for (id, blockers) in held_by {
        if !remaining.contains(id) {
            continue;
        }
        if blockers.is_empty() || blockers.iter().any(|b| !remaining.contains(b)) {
            queue.push_back(*id);
        } else {
            for &blocker in blockers {
                dependents.entry(blocker).or_default().push(*id);
            }
        }
    }
    while let Some(id) = queue.pop_front() {
        if remaining.remove(&id)
            && let Some(waiters) = dependents.remove(&id)
        {
            queue.extend(waiters);
        }
    }
    remaining.into_iter().collect()
}

fn reach(roots: &BTreeSet<u64>, links: &Links) -> BTreeSet<u64> {
    let mut seen = roots.clone();
    let mut stack = Vec::from_iter(roots.iter().copied());
    while let Some(id) = stack.pop() {
        for &next in links.get(&id).into_iter().flatten() {
            if seen.insert(next) {
                stack.push(next);
            }
        }
    }
    seen.retain(|id| !roots.contains(id));
    seen
}

fn safe(v: &Value, fallback: &str) -> String {
    v.as_str()
        .filter(|t| !t.is_empty() && !filter::sensitive(t))
        .unwrap_or(fallback)
        .to_owned()
}

#[derive(Default)]
struct Graph {
    jobs: BTreeMap<u64, Value>,
    edges: Vec<Value>,
    waits: Links,
    demand: BTreeMap<String, BTreeSet<u64>>,
    candidates: Vec<(u64, Vec<u64>)>,
}

impl Graph {
    fn load(s: &Office, center: &Value, epoch: &str) -> Result<Self, Error> {
        let mut graph = Self::default();
        let queue = rows(&center["queue"])
            .map(|q| Ok((number(&q["job"])?, q)))
            .collect::<Result<BTreeMap<_, _>, Error>>()?;
        let resources = capacity::Resources::new(center)?;
        for lease in rows(&center["leases"]) {
            let pool = name(&lease["pool"])?;
            if filter::sensitive(pool) {
                continue;
            }
            let id = number(&lease["job"])?;
            graph.demand.entry(pool.into()).or_default().insert(id);
            if lease["state"] == "held" {
                graph.edges.push(
                    json!({"kind":"held","job":id,"pool":pool,"run":lease["run"],
                    "units":lease["units"],"generation":lease["generation"]}),
                );
            }
        }
        let at = now();
        for j in &s.items {
            let id = j.id;
            let q = queue.get(&id).copied().unwrap_or(&Value::Null);
            let done = j.state == "done";
            let stopped = !done && (s.paused || j.plan.held || j.plan.cancelled);
            let channel =
                j.state == "queued" && !s.native.grant_reason(epoch, at, Some(j.group)).is_empty();
            let after = rows(&q["after"])
                .map(number)
                .collect::<Result<BTreeSet<_>, _>>()?;
            for &other in &after {
                graph
                    .edges
                    .push(json!({"kind":"after","job":id,"other":other}));
            }
            let mut demand = resources.assess(j, &mut graph)?;
            // Explicit prerequisites take precedence over prospective pool use.
            let direct = if !after.is_empty() {
                after.clone()
            } else {
                std::mem::take(&mut demand.blockers)
            };
            if !direct.is_empty() {
                if j.state == "queued"
                    && !stopped
                    && !channel
                    && q["priority_blocked"] != true
                    && q["queue_barrier"].is_null()
                    && !demand.external
                    && center["seat"]["pending"].as_u64().is_none()
                {
                    graph
                        .candidates
                        .push((id, direct.iter().copied().collect()));
                }
                graph.waits.insert(id, direct);
            }
            let reason = safe(&q["reason"], if done { "已签收" } else { "待核对" });
            graph.jobs.insert(
                id,
                json!({"id":id, "group":j.group, "state":j.state, "phase":j.phase,
                "reason":reason,"owner":safe(&q["owner"],""),"action":safe(&q["next"],""),
                "queue_barrier":q["queue_barrier"],"barrier_state":q["barrier_state"],"after":after,
                "needs":demand.parts,"permission_missing":demand.permission_missing,
                "channel_missing":channel,"stopped":stopped}),
            );
        }
        Ok(graph)
    }

    fn project(
        mut self,
        matches: &[Value],
        kind: &str,
        focus: Option<&Value>,
        board: &Value,
        center: &Value,
    ) -> Result<Value, Error> {
        let mut scope = BTreeSet::<u64>::new();
        let mut seeds = BTreeSet::new();
        let mut hits = BTreeSet::new();
        let mut pools = BTreeSet::new();
        for hit in matches {
            let id = &hit["id"];
            let jobs = if kind == "job" {
                let job = number(id)?;
                hits.insert(job);
                BTreeSet::from([job])
            } else {
                let pool = name(id)?;
                pools.insert(pool);
                self.demand.get(pool).cloned().unwrap_or_default()
            };
            if focus.is_none_or(|v| v == id) {
                seeds.extend(&jobs);
            }
            scope.extend(jobs);
        }
        let mut reverse = Links::new();
        for (&id, blockers) in &self.waits {
            for &other in blockers {
                reverse.entry(other).or_default().insert(id);
            }
        }
        let upstream = reach(&seeds, &self.waits);
        let downstream = reach(&seeds, &reverse);
        let roots = seeds
            .union(&upstream)
            .filter(|id| !self.waits.contains_key(id))
            .filter_map(|id| self.jobs.get(id))
            .map(|j| json!({"id":j["id"],"reason":j["reason"]}))
            .collect::<Vec<_>>();
        scope.extend(&upstream);
        scope.extend(&downstream);
        // Include holders even for satisfied alternatives. They explain occupancy
        // without creating a false blocking path through a free alternative.
        let referenced = self
            .jobs
            .iter()
            .filter(|(id, _)| scope.contains(*id))
            .flat_map(|(_, j)| rows(&j["needs"]))
            .flat_map(|n| rows(&n["candidates"]))
            .flat_map(|c| rows(&c["holders"]))
            .filter_map(Value::as_u64)
            .collect::<Vec<_>>();
        scope.extend(referenced);
        let closed = closed_wait(&self.candidates, &scope.iter().copied().collect::<Vec<_>>());
        let jobs = self
            .jobs
            .iter_mut()
            .filter(|(id, _)| scope.contains(*id))
            .map(|(id, j)| {
                j["matched"] = json!(hits.contains(id));
                j
            })
            .collect::<Vec<_>>();
        self.edges
            .retain(|edge| edge["job"].as_u64().is_some_and(|id| scope.contains(&id)));
        for edge in &mut self.edges {
            if let Some(pool) = edge["pool"].as_str() {
                edge["matched"] = json!(pools.contains(pool));
            }
        }
        let mut result = json!({"jobs":jobs,"edges":self.edges,"upstream":upstream,
            "downstream":downstream,"roots":roots,"closed":closed});
        evidence::annotate(&mut result, board, center, &scope)?;
        Ok(result)
    }
}

pub(super) fn build(
    matches: &[Value],
    kind: &str,
    focus: Option<&Value>,
    s: &Office,
    center: &Value,
    board: &Value,
    epoch: &str,
) -> Result<Value, Error> {
    Graph::load(s, center, epoch)?.project(matches, kind, focus, board, center)
}
