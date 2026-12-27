//! A signed design binds a single accepted job, the complete proposal and the review evidence.
//! No model assertion or design decision grants permission to execute.
use super::*;

fn review_eligible(state: &str, author: &str, reviewer: &str, verdict: &str) -> bool {
    let valid_identity =
        |id: &str| !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control());

    state == "done"
        && valid_identity(author)
        && valid_identity(reviewer)
        && !author.eq_ignore_ascii_case(reviewer)
        && verdict
            .split_once('\n')
            .is_some_and(|(first, rest)| first.trim() == "PASS" && !rest.trim().is_empty())
}

pub(super) fn review_ok(j: &Job) -> bool {
    j.binding
        .is_some_and(|r| r.task.0 == j.task && r.revision > 0)
        && review_eligible(&j.state, &j.author, &j.reviewer, &j.review)
}

pub(super) fn verified<'a>(s: &Office, v: &'a Version) -> R<&'a Value> {
    let p = v.proposal.as_ref().ok_or("请先导入本版已签收设计稿")?;
    let mut original = options::candidate(s, v)?;
    if !p["feedback"].is_array() {
        return Err("反馈记录无效".into());
    }
    original["feedback"] = p["feedback"].clone();
    if &original != p {
        return Err("本版方案与签收原件不一致".into());
    }
    Ok(p)
}

pub(super) fn freeze(s: &Office, v: &mut Version, b: &Value, time: u64) -> R<()> {
    if s.paused || v.baseline.is_some() {
        return Err("已暂停或已冻结，不能重复签认".into());
    }
    sign(s, v, b, time)
}

fn sign(s: &Office, v: &mut Version, b: &Value, time: u64) -> R<()> {
    let p = verified(s, v)?;
    if b["job"] != p["job"]
        || b["digest"] != p["candidate_digest"]
        || b["option"] != p["chosen"]
        || b["clear"] != true
    {
        return Err("请核对原单、摘要、选案和未决事项".into());
    }
    let j = s
        .items
        .iter()
        .find(|j| Some(j.id) == v.job)
        .ok_or("原单缺失")?;
    let mut record = json!({
        "actor":1,"feedback":p["feedback"],"time":time,"revision":v.revision,"requirement":v.digest,
        "job":j.id,"run":j.run,"attempt":j.attempt,"candidate_digest":p["candidate_digest"],
        "option":p["chosen"],"proposal_digest":hash(p)?,"review_digest":hash(&(&j.review,&j.binding,j.run,j.attempt))?,
        "reason":field(b,"reason",500)?,"resolution":field(b,"resolution",500)?,"clear":true
    });
    record["digest"] = json!(hash(&record)?);
    v.baseline = Some(record);
    Ok(())
}

// Re-read from the original job. A rollback may preserve the signature but change its feedback.
pub(super) fn validate<'a>(s: &Office, v: &'a Version) -> R<&'a Value> {
    let old = v.baseline.as_ref().ok_or("尚未签认")?;
    let mut body = old.clone();
    body["digest"] = old["candidate_digest"].clone();
    let mut copy = v.clone();
    copy.baseline = None;
    let time = old["time"].as_u64().ok_or("签认时间无效")?;
    sign(s, &mut copy, &body, time)?;
    if copy.baseline.as_ref() != Some(old) {
        return Err("签认后记录变化，请核对原件".into());
    }
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_approval_for_ambiguous_or_stale_verdicts() {
        for (state, author, reviewer, text) in [
            ("acceptance", "a", "b", "PASS\nok"),
            ("done", "A", "a", "PASS\nok"),
            ("done", "a", "b", "RETURN\nrevise"),
            ("done", "a", "b", "PASS\n "),
            ("done", "a", "b\t", "PASS\nok"),
            ("done", "", "b", "PASS\nok"),
        ] {
            assert!(!review_eligible(state, author, reviewer, text));
        }
        assert!(review_eligible("done", "a", "b", "PASS\r\nevidence"));
    }
}
