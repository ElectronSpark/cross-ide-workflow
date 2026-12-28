use super::*;

fn rows(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

// Freeze a real clause, not a title, board column, or legacy iteration number.
// Implementation clauses must remain on their original design revision.
#[derive(Default)]
pub(super) struct Coverage {
    pub keys: BTreeMap<u64, String>,
    pub valid: BTreeSet<u64>,
}

impl Coverage {
    pub fn from(s: &Office, board: &Value) -> Self {
        let mut c = Self::default();
        let mut ambiguous = BTreeSet::new();
        for scope in rows(&board["deliveries"]) {
            for card in rows(&scope["cards"]) {
                let Some(id) = card["group"].as_u64() else {
                    continue;
                };
                let key = card["id"].as_str().unwrap_or_default();
                if c.keys.insert(id, key.to_owned()).is_some()
                    || key.is_empty()
                    || scope["read_only"] != false
                {
                    ambiguous.insert(id);
                } else if card["covered"] == true && card["joint"] == true && card["signed"] == true
                {
                    c.valid.insert(id);
                }
            }
        }
        for id in ambiguous {
            c.keys.remove(&id);
            c.valid.remove(&id);
        }
        let goals = rows(&board["goals"])
            .filter_map(|g| Some((g["group"].as_u64()?, g)))
            .collect::<BTreeMap<_, _>>();
        for j in &s.items {
            if j.origin.starts_with("实施 · ") || c.keys.contains_key(&j.id) {
                continue;
            }
            c.keys.insert(j.id, format!("job-{}", j.id));
            if goals
                .get(&j.group)
                .is_some_and(|g| g["conflict"] != true && rows(&g["covered"]).any(|v| *v == j.id))
            {
                c.valid.insert(j.id);
            }
        }
        c
    }
    pub fn covered(&self, row: &Sprint) -> BTreeSet<u64> {
        if let Some(archived) = &row.archived {
            return archived.clone();
        }
        row.jobs
            .iter()
            .filter(|(id, k)| {
                self.valid.contains(*id)
                    && self.keys.get(id) == Some(k)
                    && row
                        .operations
                        .iter()
                        .any(|r| r.job == **id && r.accepted_at.is_some())
            })
            .map(|(&id, _)| id)
            .collect()
    }
}

impl Sprint {
    pub(super) fn report(&self, c: &Coverage, at: u64) -> Result<Value, Error> {
        let covered = c.covered(self);
        let mut v = serde_json::to_value(self).map_err(|_| Error::InvalidData)?;
        let mode = match (self.deadline.is_some(), self.budget.is_some(), self.target) {
            (true, false, false) => "time",
            (false, true, false) => "budget",
            (false, false, true) => "goal",
            _ => "mixed",
        };
        v["mode"] = json!(mode);
        v["initial"] = json!(self.initial.keys().collect::<Vec<_>>());
        v["jobs"] = json!(self.jobs.keys().collect::<Vec<_>>());
        v["initial_total"] = json!(self.initial.len());
        v["initial_covered"] = json!(
            self.initial
                .keys()
                .filter(|id| covered.contains(*id))
                .count()
        );
        v["total"] = json!(self.jobs.len());
        v["covered"] = json!(covered.len());
        v["missing"] = json!(
            self.jobs
                .keys()
                .filter(|id| !covered.contains(*id))
                .collect::<Vec<_>>()
        );
        v["clauses"] = json!(
            self.jobs
                .iter()
                .map(|(id, key)| json!({"job":id,"key":key,"covered":covered.contains(id)}))
                .collect::<Vec<_>>()
        );
        let used = self.operations.len() as u64;
        let pending = self
            .operations
            .iter()
            .filter(|o| o.settled_at.is_none())
            .count() as u64;
        let mut phases = BTreeSet::new();
        v["used"] = json!(used);
        v["pending"] = json!(pending);
        v["settled"] = json!(used - pending);
        v["cost_pending"] = json!(
            self.operations
                .iter()
                .filter(|o| o.source.as_deref() == Some("cost_pending"))
                .count()
        );
        v["remaining"] = json!(self.budget.map(|b| b.saturating_sub(used)));
        v["late"] = json!(self.operations.iter().filter(|o| o.late).count());
        v["handoffs"] = json!(
            self.operations
                .iter()
                .map(|o| usize::from(o.source.as_deref() == Some("manual"))
                    + usize::from(o.accepted_at.is_some()))
                .sum::<usize>()
        );
        v["retries"] = json!(
            self.operations
                .iter()
                .filter(|o| !phases.insert((o.job, o.phase.as_str())))
                .count()
        );
        v["blocked_seconds"] = json!(
            self.blocked_seconds.saturating_add(
                self.blocked_since
                    .map_or(0, |since| at.saturating_sub(since))
            )
        );
        Ok(v)
    }
}

pub(in crate::bootstrap) fn view(tx: &dyn Tx, s: &Office, board: &Value) -> Result<Value, Error> {
    let mut book = Book::load(tx)?;
    let at = now();
    let c = Coverage::from(s, board);
    let mut reports = Vec::new();
    for row in &mut book.rows {
        let complete = c.covered(row).len() == row.jobs.len();
        row.observe(at, complete);
        reports.push(row.report(&c, at)?);
    }
    let mapping = s
        .items
        .iter()
        .map(|j| match book.mapping.get(&j.id) {
            Some(m) => {
                json!({"job":j.id,"line":m.line,"sprint":m.sprint,"renew":m.renew.is_some()})
            }
            None => json!({"job":j.id,"line":"unmapped","sprint":null,"renew":false}),
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"version":book.version,"revision":s.revision,"rows":reports,"mapping":mapping,"events":book.events}),
    )
}
