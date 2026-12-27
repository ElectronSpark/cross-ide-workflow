//! Controller-only designs. Implementation decisions never rewrite a signed plan.
use super::*;
mod baseline;
mod impact;
mod implementation;
mod options;
mod plan;
use std::collections::BTreeSet;

fn criteria_lines(input: &str) -> Option<Vec<String>> {
    if input.contains('\0') {
        return None;
    }

    let mut lines = Vec::new();
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if lines.len() >= 20
            || line.chars().nth(200).is_some()
            || lines.iter().any(|existing| existing == line)
        {
            return None;
        }
        lines.push(line.to_owned());
    }

    (!lines.is_empty()).then_some(lines)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Register {
    records: Vec<Record>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    id: u64,
    source: String,
    versions: Vec<Version>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Version {
    revision: u64,
    title: String,
    need: String,
    exclude: String,
    criteria: String,
    reason: String,
    digest: String,
    time: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    job: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    baseline: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changes: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    impact: Option<Value>,
    // Preserve fields written by a newer host if a previous version is used for recovery.
    #[serde(flatten)]
    extensions: std::collections::BTreeMap<String, Value>,
}

fn field(body: &Value, name: &str, limit: usize) -> R<String> {
    body[name]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.contains('\0') && t.chars().count() <= limit)
        .map(str::to_owned)
        .ok_or_else(|| format!("请填写 {name}，最多 {limit} 字"))
}

fn hash(v: &impl Serialize) -> R<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(v).map_err(err)?)
    ))
}

fn clause(line: &str) -> R<(&str, &str)> {
    let (key, txt) = line.split_once('|').ok_or("每行请使用 C1 | 可测试条件")?;
    let (key, txt) = (key.trim(), txt.trim());
    let id = key.strip_prefix('C').unwrap_or_default();
    if id.is_empty()
        || id.starts_with('0')
        || id.len() > 4
        || !id.bytes().all(|n| n.is_ascii_digit())
        || txt.is_empty()
    {
        return Err("条款编号须为 C1 至 C9999，条件不可空白".into());
    }
    Ok((key, txt))
}

impl Version {
    fn from_body(record: &Record, b: &Value, time: u64) -> R<Self> {
        let title = field(b, "title", 120)?;
        let need = field(b, "need", 2000)?;
        let exclude = field(b, "exclude", 2000)?;
        let lines = criteria_lines(&field(b, "criteria", 2000)?)
            .ok_or("请填写 1 至 20 条不重复的条款，每条最多 200 字")?;
        let mut keys = BTreeSet::new();
        let mut normalized = Vec::new();
        for line in &lines {
            let (id, text) = clause(line)?;
            if !keys.insert(id) {
                return Err(format!("条款 {id} 重复"));
            }
            let line = format!("{id} | {text}");
            if line.chars().nth(200).is_some() {
                return Err(format!("{id} 标准化后超过 200 字"));
            }
            normalized.push(line);
        }
        let criteria = normalized.join("\n");
        if criteria.chars().count() > 2000 {
            return Err("标准化条款超过 2000 字".into());
        }
        let revision = record.versions.len() as u64 + 1;
        let reason = if let Some(prev) = record.versions.last() {
            if b["revision"] != prev.revision {
                return Err("设计版本已变，请查看新版".into());
            }
            if (
                title.as_str(),
                need.as_str(),
                exclude.as_str(),
                criteria.as_str(),
            ) == (
                prev.title.as_str(),
                prev.need.as_str(),
                prev.exclude.as_str(),
                prev.criteria.as_str(),
            ) {
                return Err("内容未变，保留原版".into());
            }
            let current: BTreeSet<_> = prev
                .criteria
                .lines()
                .filter_map(|l| l.split_once(" | ").map(|p| p.0))
                .collect();
            for version in &record.versions {
                for line in version.criteria.lines() {
                    let (id, _) = clause(line)?;
                    if keys.contains(id) && !current.contains(id) {
                        return Err(format!("{id} 已退役，请使用新编号"));
                    }
                }
            }
            field(b, "reason", 500)?
        } else {
            "首次登记".into()
        };
        let digest = hash(&(
            record.id,
            &record.source,
            revision,
            &title,
            &need,
            &exclude,
            &criteria,
        ))?;
        Ok(Self {
            revision,
            title,
            need,
            exclude,
            criteria,
            reason,
            digest,
            time,
            job: None,
            request: None,
            proposal: None,
            baseline: None,
            plan: None,
            changes: Vec::new(),
            impact: None,
            extensions: Default::default(),
        })
    }
}

impl Register {
    fn update(&mut self, s: &Office, b: &Value, time: u64) -> R<Value> {
        let record = match b["op"].as_str() {
            Some("create") => {
                let source = field(b, "source", 96)?;
                if let Some(old) = self
                    .records
                    .iter()
                    .find(|r| r.source.eq_ignore_ascii_case(&source))
                {
                    return Err(format!("来源已登记，请沿用设计 #{}", old.id));
                }
                let id = self.records.len() as u64 + 1;
                let mut record = Record {
                    id,
                    source,
                    versions: vec![],
                };
                record.versions.push(Version::from_body(&record, b, time)?);
                self.records.push(record);
                self.records.last().ok_or("登记失败")?
            }
            Some("revise") => {
                let r = self
                    .records
                    .iter_mut()
                    .find(|r| b["id"] == r.id)
                    .ok_or("设计不存在")?;
                let mut draft = Version::from_body(r, b, time)?;
                let old = r.versions.last().ok_or("设计没有版本")?;
                draft.impact = Some(impact::compare(r.id, s, old, &draft)?);
                r.versions.push(draft);
                r
            }
            _ => return Err("不支持此设计操作".into()),
        };
        Ok(json!({"id":record.id,"revision":record.versions.len()}))
    }
}

fn load(tx: &dyn Tx) -> Result<Register, Error> {
    tx.get("office", "designs")?
        .map(|v| serde_json::from_slice(&v).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn view(tx: &dyn Tx, s: &Office) -> Result<Value, Error> {
    let book = load(tx)?;
    let decisions = implementation::load(tx)?;
    let at = now();
    let mut pending = 0;
    let mut view = serde_json::to_value(&book).map_err(|_| Error::InvalidData)?;
    for (i, r) in book.records.iter().enumerate() {
        let mut prior_disputed = false;
        for (k, v) in r.versions.iter().enumerate() {
            let brief = v
                .request
                .clone()
                .or_else(|| options::brief(v).ok())
                .unwrap_or_default();
            let row = &mut view["records"][i]["versions"][k];
            row["brief"] = json!(brief);
            let disputed = v.baseline.is_some() && baseline::validate(s, v).is_err();
            if v.baseline.is_some() || v.plan.is_some() || decisions.contains(r.id, v.revision) {
                let projection = decisions.view(r, v, s, at);
                pending += implementation::pending(&projection);
                row["implementation"] = projection;
            }
            let prior = k.checked_sub(1).and_then(|index| r.versions.get(index));
            impact::project(row, prior, v, prior_disputed, disputed);
            prior_disputed = disputed;
            if disputed {
                row["disputed"] = row
                    .as_object_mut()
                    .and_then(|o| o.remove("baseline"))
                    .ok_or(Error::InvalidData)?;
                row.as_object_mut()
                    .ok_or(Error::InvalidData)?
                    .remove("plan");
            }
        }
    }
    view["pending_implementation"] = json!(pending);
    Ok(view)
}

pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    implementation::check_call(bytes)
}

/// Coverage always starts at the signed clauses, even before a plan or a job exists.
pub(super) fn implementation_scope(
    tx: &dyn Tx,
    s: &Office,
    id: u64,
    revision: u64,
) -> Result<R<Value>, Error> {
    let book = load(tx)?;
    let decisions = implementation::load(tx)?;
    let mut found = book.records.iter().filter(|r| r.id == id);
    let Some(r) = found.next() else {
        return Ok(Err("缺少设计原件".into()));
    };
    let Some(v) = r.versions.last() else {
        return Ok(Err("缺少设计版本".into()));
    };
    if found.next().is_some() || revision != v.revision || revision != r.versions.len() as u64 {
        return Ok(Err("请核对唯一的当前设计版本".into()));
    }
    Ok(decisions.scope(r, v, s, now()))
}

fn change(data: &mut Register, s: &mut Office, b: &Value) -> R<Value> {
    if b["op"] == "create" {
        return data.update(s, b, now());
    }
    let r = data
        .records
        .iter_mut()
        .find(|r| r.id == b["id"])
        .ok_or("设计不存在")?;
    if b["op"] == "impact" {
        return impact::preview(r, s, b);
    }
    let v = r.versions.last_mut().ok_or("设计没有版本")?;
    if b["revision"] != v.revision {
        return Err("设计版本冲突".into());
    }
    if b["op"] == "revise" {
        if let Some(id) = v.job
            && !s.items.iter().any(|j| j.id == id && j.state == "done")
        {
            return Err("原设计工单尚未签收，请先核对原单".into());
        }
        return data.update(s, b, now());
    }
    if b["op"] == "generate" {
        return plan::generate(r.id, s, v, b);
    }
    if b["op"] == "freeze" {
        baseline::freeze(s, v, b, now())?;
    } else if v.baseline.is_some() {
        return Err("已冻结的方案不能改写，需另开修订".into());
    } else {
        options::update(s, v, b, now())?;
    }
    Ok(json!({"id":r.id,"revision":v.revision,"job":v.job}))
}

pub(super) fn apply(tx: &mut dyn Tx, s: &mut Office, b: &Value) -> Result<R<Value>, Error> {
    if b["op"]
        .as_str()
        .is_some_and(|op| op.starts_with("implement_"))
    {
        return implementation::apply(tx, s, b);
    }
    let mut data = load(tx)?;
    let reply = change(&mut data, s, b);
    if reply.as_ref().is_ok_and(|value| value["unchanged"] != true) {
        tx.put(
            "office",
            "designs",
            serde_json::to_vec(&data).map_err(|_| Error::InvalidData)?,
        )?;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn check_limits_and_normalize() {
        assert_eq!(
            criteria_lines("   x\r\n \ny  "),
            Some(vec!["x".into(), "y".into()])
        );
        for bad in [
            "\n",
            "x\0",
            "x\n x ",
            &"文".repeat(201),
            &(0..21)
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        ] {
            assert!(criteria_lines(bad).is_none());
        }
        for bad in ["C0 | x", "C01 | x", "C1 | ", "c2 | example", "C10000 | x"] {
            assert!(clause(bad).is_err());
        }
    }
    #[test]
    fn preserve_revisions_and_retire_ids() {
        let mut book = Register::default();
        let mut b = json!({"op":"create","source":"feature","need":"new","title":"demo","exclude":"out","criteria":"C1|first\nC2 | second"});
        book.update(&Office::default(), &b, 1).unwrap();
        assert!(book.update(&Office::default(), &b, 2).is_err());
        b["id"] = json!(1);
        b["revision"] = json!(1);
        b["op"] = json!("revise");
        b["reason"] = json!("reduce");
        assert!(book.update(&Office::default(), &b, 2).is_err());
        b["criteria"] = json!("C2 | same\nC2 | different");
        assert!(book.update(&Office::default(), &b, 2).is_err());
        b["criteria"] = json!("C2 | second");
        book.update(&Office::default(), &b, 3).unwrap();
        b["criteria"] = json!("C1 | reused");
        b["revision"] = json!(2);
        assert!(book.update(&Office::default(), &b, 4).is_err());
        let v = &book.records[0].versions;
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].criteria, "C1 | first\nC2 | second");
        assert_ne!(v[0].digest, v[1].digest);
    }
}
