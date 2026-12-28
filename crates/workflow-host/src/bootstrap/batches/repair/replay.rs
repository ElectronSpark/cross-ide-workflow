//! Controller reports about local replay, without granting independent acceptance.
use super::*;

#[cfg(test)]
mod tests;

pub(in crate::bootstrap) const KEY: &str = "batch_replay_reports_v1";

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::bootstrap) enum Observation {
    Unresolved {},
    Observed { observed_sha256: String },
}

impl Observation {
    fn digest(&self) -> Option<&str> {
        match self {
            Self::Unresolved {} => None,
            Self::Observed { observed_sha256 } => Some(observed_sha256),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::bootstrap) struct Replay {
    pub id: String,
    pub report_sha256: String,
    pub issue: u64,
    pub next: String,
    pub next_sha256: String,
    pub observation: Observation,
}

impl Replay {
    fn matches(&self, link: &Link) -> bool {
        self.id == link.old
            && self.report_sha256 == link.old_sha256
            && self.issue == link.issue
            && self.next == link.next
            && self.next_sha256 == link.next_sha256
            && self
                .observation
                .digest()
                .is_none_or(|digest| is_digest(digest, 64))
    }

    fn state(&self) -> &'static str {
        match self.observation.digest() {
            None => "unresolved",
            Some(digest) if digest == self.next_sha256 => "matched",
            Some(_) => "different",
        }
    }

    fn project(&self) -> Value {
        json!({
            "id":self.id,"report_sha256":self.report_sha256,"issue":self.issue,
            "next":self.next,"next_sha256":self.next_sha256,
            "observed_sha256":self.observation.digest(),"state":self.state(),
            "source":"controller_reported_replay"
        })
    }
}

fn read(tx: &dyn Tx, links: &[Link]) -> Result<Vec<Replay>, Error> {
    let Some(raw) = tx.get("office", KEY)? else {
        return Ok(vec![]);
    };
    let rows: Vec<Replay> = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
    if rows.is_empty() || rows.len() > links.len() {
        return Err(Error::InvalidData);
    }
    let mut sources = BTreeSet::new();
    for row in &rows {
        if !sources.insert(&row.id) || !links.iter().any(|link| row.matches(link)) {
            return Err(Error::InvalidData);
        }
    }
    Ok(rows)
}

fn validated_rows(tx: &dyn Tx, office: &Office, entries: &[Entry]) -> Result<Vec<Replay>, Error> {
    let links = read_links(tx)?;
    checked(office, &index(entries)?, &links)?;
    read(tx, &links)
}

pub(in crate::bootstrap) fn verify(tx: &dyn Tx, office: &Office) -> Result<BTreeSet<u64>, Error> {
    if tx.get("office", KEY)?.is_none() {
        return Ok(BTreeSet::new());
    }
    Ok(validated_rows(tx, office, &load(tx)?)?
        .into_iter()
        .filter(|row| row.state() == "different")
        .map(|row| row.issue)
        .collect())
}

pub(in crate::bootstrap::batches) fn projections(
    tx: &dyn Tx,
    office: &Office,
    entries: &[Entry],
) -> Result<BTreeMap<String, Value>, Error> {
    if tx.get("office", KEY)?.is_none() {
        return Ok(BTreeMap::new());
    }
    let mut result = BTreeMap::new();
    for row in validated_rows(tx, office, entries)? {
        let projected = row.project();
        result.insert(row.id, projected.clone());
        result.insert(row.next, projected);
    }
    Ok(result)
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    office: &Office,
    report: Replay,
) -> Result<R<Value>, Error> {
    let links = read_links(tx)?;
    let entries = load(tx)?;
    checked(office, &index(&entries)?, &links)?;
    let mut rows = read(tx, &links)?;
    if !links.iter().any(|link| report.matches(link)) {
        return Ok(Err("复验回报须对应原故障及已关联的两份完整报告".into()));
    }
    let mut result = report.project();
    let existing = rows.iter_mut().find(|row| row.id == report.id);
    if let Some(previous) = existing.as_ref() {
        if previous.observation == report.observation {
            result["unchanged"] = json!(true);
            return Ok(Ok(result));
        }
        if !matches!(previous.observation, Observation::Unresolved { .. }) {
            return Ok(Err("已登记的复验观察不得撤回或覆盖".into()));
        }
    }
    if office
        .items
        .iter()
        .any(|job| job.id == report.issue && job.state == "done")
    {
        return Ok(Err("原故障工单已关闭，不能登记新的复验回报".into()));
    }
    if let Some(row) = existing {
        *row = report;
    } else {
        rows.push(report);
    }
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(&rows).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(result))
}

pub(in crate::bootstrap) fn before_accept(
    tx: &dyn Tx,
    office: &Office,
    job: &crate::bootstrap::Job,
) -> Result<R<()>, Error> {
    if tx.get("office", KEY)?.is_some()
        && validated_rows(tx, office, &load(tx)?)?
            .iter()
            .any(|row| row.issue == job.id && row.state() != "matched")
    {
        return Ok(Err("原故障的复验回报尚未匹配修订报告，不能签收".into()));
    }
    Ok(Ok(()))
}
