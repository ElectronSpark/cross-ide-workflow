use super::*;

impl Book {
    pub(super) fn record(
        &mut self,
        j: &Job,
        event: &str,
        facts: &mut Value,
        at: u64,
    ) -> Result<bool, Error> {
        let existing = self.rows.iter().find_map(|r| {
            r.operations
                .iter()
                .position(|o| o.run == j.run)
                .map(|idx| (r.id, idx))
        });
        let (id, index) = match existing {
            Some(pair) => pair,
            None if event == "reserved" => {
                let Some(id) = self.owner(j.id) else {
                    return Ok(false);
                };
                let row = &mut self.rows[id as usize - 1];
                row.observe(at, false);
                if row.state != State::Active
                    || j.run == 0
                    || row.operations.iter().any(|r| r.settled_at.is_none())
                {
                    return Err(Error::Pending);
                }
                row.operations.push(Charge {
                    job: j.id,
                    run: j.run,
                    phase: j.phase.clone(),
                    attempt: j.attempt,
                    reserved_at: at,
                    settled_at: None,
                    accepted_at: None,
                    late: false,
                    source: None,
                });
                row.observe(at, false);
                (id, row.operations.len() - 1)
            }
            None => return Ok(false),
        };
        let row = &mut self.rows[id as usize - 1];
        let charge = &mut row.operations[index];
        if charge.job != j.id || charge.attempt != j.attempt || charge.phase != j.phase {
            return Err(Error::InvalidData);
        }
        facts["sprint"] = json!({"id":id,"unit":row.unit,"charge":index+1});
        match event {
            "receipt" | "sealed" | "cost_pending" if charge.settled_at.is_none() => {
                let source = if matches!(event, "sealed" | "cost_pending") {
                    event
                } else {
                    facts["source"].as_str().ok_or(Error::InvalidData)?
                };
                charge.late = source == "late"
                    || matches!(row.state, State::Stopped | State::Paused)
                    || row.deadline.is_some_and(|d| at >= d);
                charge.settled_at = Some(at);
                charge.source = Some(source.to_owned());
            }
            "accepted" if charge.accepted_at.is_none() => {
                if charge.settled_at.is_none() || row.state == State::Closed {
                    return Err(Error::InvalidData);
                }
                charge.accepted_at = Some(at);
            }
            "reserved" if existing.is_none() => (),
            _ => return Ok(false),
        }
        row.version = row.version.checked_add(1).ok_or(Error::SequenceExhausted)?;
        Ok(true)
    }
    pub(super) fn reconciled(&self, tx: &dyn Tx) -> Result<bool, Error> {
        if !command_center::order_audit_ok(tx)? {
            return Ok(false);
        }
        let mut expected = BTreeSet::new();
        for r in &self.rows {
            for (idx, o) in r.operations.iter().enumerate() {
                let mut include = |event: &str| {
                    expected.insert((r.id, idx as u64 + 1, o.job, o.run, event.to_owned()))
                };
                include("reserved");
                if let Some(source) = &o.source {
                    include(if matches!(source.as_str(), "sealed" | "cost_pending") {
                        source
                    } else {
                        "receipt"
                    });
                }
                if o.accepted_at.is_some() {
                    include("accepted");
                }
            }
        }
        for op in command_center::recovery_operations(tx)? {
            let scope = &op["facts"]["sprint"];
            let Some(event @ ("reserved" | "receipt" | "sealed" | "cost_pending" | "accepted")) =
                op["event"].as_str()
            else {
                continue;
            };
            if !scope.is_null()
                && !expected.remove(&(
                    scope["id"].as_u64().unwrap_or_default(),
                    scope["charge"].as_u64().unwrap_or_default(),
                    op["job"].as_u64().unwrap_or_default(),
                    op["run"].as_u64().unwrap_or_default(),
                    event.to_owned(),
                ))
            {
                return Ok(false);
            }
        }
        Ok(expected.is_empty())
    }
}

pub(in crate::bootstrap) fn annotate(
    tx: &mut dyn Tx,
    j: &Job,
    event: &str,
    facts: &mut Value,
) -> Result<(), Error> {
    let mut book = Book::load(tx)?;
    if book.record(j, event, facts, now())? {
        book.save(tx)?;
    }
    Ok(())
}

// Called from the same commit as sign-off, evidence changes, global stops
// and board changes. Time-only stops also run from the writer deadline loop.
pub(in crate::bootstrap) fn refresh(tx: &mut dyn Tx, s: &Office, at: u64) -> Result<bool, Error> {
    let mut book = Book::load(tx)?;
    if !book.rows.iter().any(Sprint::live) {
        return Ok(false);
    }
    let c = if book.rows.iter().any(|r| r.live() && r.target) {
        report::Coverage::from(s, &team::board_view(tx, s)?)
    } else {
        report::Coverage::default()
    };
    let mut changed = false;
    for row in book.rows.iter_mut().filter(|r| r.live()) {
        let prior = (row.state, row.blocked_since);
        row.observe(at, c.covered(row).len() == row.jobs.len());
        if row.live() {
            let blocked = s.paused
                || row.state == State::Paused
                || s.items.iter().any(|j| {
                    row.jobs.contains_key(&j.id)
                        && (j.plan.held
                            || matches!(j.state.as_str(), "blocked" | "uncertain" | "returned"))
                });
            row.account_block(at, blocked);
        }
        if prior != (row.state, row.blocked_since) {
            changed = true;
            if row.state != prior.0 {
                row.version = row.version.checked_add(1).ok_or(Error::SequenceExhausted)?;
            }
        }
    }
    if changed {
        book.save(tx)?;
    }
    Ok(changed)
}
