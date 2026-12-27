use super::*;

impl Defect {
    pub(super) fn proofs(&self) -> impl Iterator<Item = &Proof> {
        std::iter::once(&self.before).chain(self.revisions.iter().map(|r| &r.evidence))
    }
    fn last(&self) -> &Proof {
        self.revisions.last().map_or(&self.before, |r| &r.evidence)
    }
    fn repeated(&self) -> u32 {
        let latest = self
            .revisions
            .iter()
            .rev()
            .find(|r| !r.evidence.passed)
            .map_or(&self.original.cause, |r| &r.finding);
        let key = normalized(latest);
        let later = self
            .revisions
            .iter()
            .filter(|r| !r.evidence.passed && normalized(&r.finding) == key)
            .count() as u32;
        later + u32::from(normalized(&self.original.cause) == key)
    }
    pub(super) fn decision(&self, c: &Catalog) -> &'static str {
        retry_result(
            self.repeated(),
            self.revisions.len() as u32,
            self.original.limit,
            c.pending(self),
            self.last().passed,
        )
    }
    fn same_symptom(&self, other: &Self) -> bool {
        normalized(&self.original.symptom) == normalized(&other.original.symptom)
    }
}

impl Book {
    pub(super) fn validate(&self) -> Result<(), Error> {
        let mut proofs = BTreeSet::new();
        let mut count = 0;
        for (i, d) in self.cases.iter().enumerate() {
            if d.id != i as u64 + 1
                || d.version != 1 + (d.revisions.len() + d.links.len()) as u64
                || d.original.job != d.before.job
                || d.original.before != d.before.id
                || d.before.passed
                || !(1..=3).contains(&d.original.limit)
                || d.revisions.len() > d.original.limit as usize
                || !d.proofs().all(|p| proofs.insert(p.id))
                || d.links.iter().any(|l| l.other == 0 || l.other >= d.id)
            {
                return Err(Error::InvalidData);
            }
            let mut previous = &d.before;
            for r in &d.revisions {
                if previous.passed || !r.evidence.follows(previous) {
                    return Err(Error::InvalidData);
                }
                previous = &r.evidence;
            }
            count += d.version as usize;
        }
        if count != self.log.len()
            || self
                .log
                .iter()
                .enumerate()
                .any(|(i, r)| r["id"] != i + 1 || r["actor"] != 1)
        {
            return Err(Error::InvalidData);
        }
        Ok(())
    }
    fn available(&self, id: u64, c: &Catalog) -> R<Proof> {
        if self.cases.iter().any(|d| d.proofs().any(|p| p.id == id)) {
            return Err("该验证原件已有记录，请回查原缺陷号".into());
        }
        c.proof(id)
    }
    fn case(&self, id: u64) -> R<&Defect> {
        self.cases
            .iter()
            .find(|d| d.id == id)
            .ok_or_else(|| "未找到缺陷原号".into())
    }
    pub(super) fn change(&mut self, change: Change, c: &Catalog, at: u64) -> R<Value> {
        let id = match change {
            Change::Open(original) => {
                let d = &original;
                check(&[
                    &d.symptom,
                    &d.input,
                    &d.expected,
                    &d.actual,
                    &d.cause,
                    &d.failed_plan,
                    &d.guard,
                    &d.adjacent,
                    &d.owner,
                ])?;
                if !(1..=3).contains(&d.limit) || normalized(&d.expected) == normalized(&d.actual) {
                    return Err("请核对反例差异及 1 至 3 次退修上限".into());
                }
                let before = self.available(d.before, c)?;
                c.check_cases(&before, d)?;
                if before.job != d.job || before.passed || c.unresolved.contains(&d.job) {
                    return Err("请沿原工单选择已复现测试失败的验证原件".into());
                }
                let id = self.cases.len() as u64 + 1;
                self.cases.push(Defect {
                    id,
                    version: 1,
                    at,
                    original,
                    before,
                    revisions: vec![],
                    links: vec![],
                });
                id
            }
            Change::Record {
                id,
                version,
                evidence,
                change,
                finding,
            } => {
                check(&[&change, &finding])?;
                let proof = self.available(evidence, c)?;
                let d = self.case(id)?;
                if version != d.version || d.decision(c) != "retry" {
                    return Err("版本已变、在途待核、已验证或退修已达界，请核对原记录".into());
                }
                if !proof.follows(d.last()) || !proof.follows(&d.before) {
                    return Err("请核对同一原单、受控提交变化、原候选与测试工具".into());
                }
                c.check_cases(&proof, &d.original)?;
                let key = normalized(&change);
                if key == normalized(&d.original.failed_plan)
                    || d.revisions.iter().any(|r| normalized(&r.change) == key)
                {
                    return Err("已有相同方案，请说明本次实际修订差异".into());
                }
                let d = &mut self.cases[id as usize - 1];
                d.revisions.push(Revision {
                    evidence: proof,
                    change,
                    finding,
                    at,
                });
                d.version += 1;
                id
            }
            Change::Link {
                id,
                version,
                other,
                kind,
                reason,
            } => {
                check(&[&reason])?;
                let d = self.case(id)?;
                let prior = self.case(other)?;
                if other >= id
                    || version != d.version
                    || d.links.iter().any(|l| l.other == other)
                    || c.pending(d)
                    || c.pending(prior)
                {
                    return Err("请核对两个缺陷原号、版本、现有判断及未决记录".into());
                }
                let same = d.same_symptom(prior);
                let same_cause = normalized(&d.original.cause) == normalized(&prior.original.cause);
                if (kind == Relation::DifferentCause && (!same || same_cause))
                    || (kind == Relation::Recurrence
                        && (!same
                            || !same_cause
                            || prior.decision(c) != "verified"
                            || d.before.id <= prior.last().id
                            || d.original.guard != prior.original.guard))
                {
                    return Err("请核对同症原因、保护用例和修订后再次失败的原件顺序".into());
                }
                let d = &mut self.cases[id as usize - 1];
                d.links.push(Link {
                    other,
                    kind,
                    reason,
                    at,
                });
                d.version += 1;
                id
            }
        };
        let d = self.case(id)?;
        Ok(
            json!({"id":id,"version":d.version,"decision":d.decision(c),"dispatched":false,"reopened":false}),
        )
    }

    pub(super) fn view(&self, c: &Catalog, s: &Office) -> Result<Value, Error> {
        let mut rows = Vec::new();
        let used = self
            .cases
            .iter()
            .flat_map(Defect::proofs)
            .map(|p| p.id)
            .collect::<BTreeSet<_>>();
        for d in &self.cases {
            let j = s
                .items
                .iter()
                .find(|j| j.id == d.original.job)
                .ok_or(Error::InvalidData)?;
            let mut row = serde_json::to_value(d).map_err(|_| Error::InvalidData)?;
            row["state"] = json!(d.decision(c));
            row["attempts"] = json!(d.revisions.len());
            row["same_failure"] = json!(d.repeated());
            row["job_state"] = json!(j.state);
            row["prior"] = json!(
                j.prior
                    .iter()
                    .map(|p| {
                        let reason = p["reason"]
                            .as_str()
                            .filter(|t| !team::filter::sensitive(t))
                            .unwrap_or("原文已遮蔽");
                        json!({"attempt":p["attempt"],"reason":reason})
                    })
                    .collect::<Vec<_>>()
            );
            row["matches"] = json!(
                self.cases
                    .iter()
                    .filter(|old| old.id < d.id && d.same_symptom(old))
                    .map(|old| old.id)
                    .collect::<Vec<_>>()
            );
            row["incoming"] = json!(
                self.cases
                    .iter()
                    .filter_map(|new| {
                        let l = new.links.iter().find(|l| l.other == d.id)?;
                        Some(json!({"other":new.id,"kind":l.kind,"reason":l.reason,"at":l.at}))
                    })
                    .collect::<Vec<_>>()
            );
            rows.push(row);
        }
        let available = c
            .proofs
            .values()
            .filter(|p| !used.contains(&p.id) && !c.unresolved.contains(&p.job))
            .collect::<Vec<_>>();
        let expires = c.proofs.values().map(|p| p.until).min();
        Ok(
            json!({"revision":s.revision,"rows":rows,"available":available,"events":self.log,"expires":expires}),
        )
    }
}
