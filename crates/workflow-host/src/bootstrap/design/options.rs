//! The text-only brief is pinned at request time. Neither a pasted answer nor a different
//! accepted job can become this revision's proposal.
use super::*;

fn distinct_options(names: &[&str]) -> bool {
    if !(2..=4).contains(&names.len()) {
        return false;
    }

    for (i, name) in names.iter().enumerate() {
        let name = name.trim();
        if name.is_empty()
            || name
                .chars()
                .enumerate()
                .any(|(j, c)| j >= 60 || c.is_control())
            || names
                .iter()
                .take(i)
                .any(|other| name.eq_ignore_ascii_case(other.trim()))
        {
            return false;
        }
    }

    true
}

pub(super) fn brief(v: &Version) -> R<String> {
    let input = json!({"title":v.title,"need":v.need,"exclude":v.exclude,"criteria":v.criteria});
    let text = format!(
        r#"设计评议稿 v{} · 需求摘要 {}
只设计，不执行、不接入、不派发、不写代码。下行是需求数据，保留所有排除项。当前本机 Rust 单写宿主只有一个逻辑执行席，通道仅绑定 Codex。工作台用请求号、版本与预扣防重。其他 IDE 的实时执行能力不可假定已验证。
{}
请独立设计两种机制明显不同的备选方案，每种概述模块职责、状态转换、Rust 接口及输入输出、主要权衡和失败场景下操作者所见的纯文本交互原型。比较代价和风险，选定一种并说明理由。给出该选择对应的未来实施建议和验收办法，逐条覆盖原条款，不扩大范围。每条独立验证，写明反例、预期和证据。涉及执行的场景只描述合成试验计划。不要编造实测或授权。
只返回紧凑合法 JSON 对象，不加代码围栏，不加多余字段。全文中文，约 1600 至 2600 字。options 为恰好两个对象的数组，每个对象有 name、approach、interfaces、tradeoffs、prototype 五个非空字符串，名称各不相同且不超过 60 字。chosen 为选择的方案原名，recommendation 和 risks 为非空字符串。steps 为验收条款逐条对应的对象数组，每个对象含 clause（仅编号）、work、test、expected、evidence 五个非空字符串。不使用嵌套值代替字符串，字符串内换行写成 JSON 转义。"#,
        v.revision, v.digest, input
    );
    if text.chars().count() > 4000 {
        return Err("任务说明超过 4000 字，请精简需求".into());
    }
    Ok(text)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    options: Vec<Value>,
    chosen: String,
    recommendation: String,
    risks: String,
    steps: Vec<Value>,
}

fn fields(obj: &Value, names: &[&str]) -> R<()> {
    if obj.as_object().is_none_or(|o| o.len() != names.len()) {
        return Err("字段不全或存在额外字段".into());
    }
    for k in names {
        field(obj, k, 4000)?;
    }
    Ok(())
}

fn validate_steps(criteria: &str, steps: &[Value]) -> R<()> {
    let mut expected: BTreeSet<_> = criteria
        .lines()
        .map(clause)
        .collect::<R<Vec<_>>>()?
        .into_iter()
        .map(|p| p.0)
        .collect();
    for step in steps {
        fields(step, &["clause", "work", "test", "expected", "evidence"])?;
        if !expected.remove(step["clause"].as_str().unwrap_or_default()) {
            return Err("未知或重复的条款编号".into());
        }
    }
    if !expected.is_empty() {
        return Err(format!(
            "缺少条款的实施和验收步骤　{}",
            expected.into_iter().collect::<Vec<_>>().join("、")
        ));
    }
    Ok(())
}

pub(super) fn candidate(s: &Office, v: &Version) -> R<Value> {
    let j = s
        .items
        .iter()
        .find(|j| Some(j.id) == v.job)
        .ok_or("尚未登记候选工单")?;
    if j.id != j.group
        || !baseline::review_ok(j)
        || v.request.as_ref() != Some(&j.detail)
        || !j.detail.contains(&v.digest)
    {
        return Err("须核对本版本的独立复核与已签收原单".into());
    }
    let draft: Draft = serde_json::from_str(&j.candidate).map_err(|_| "候选不是约定的方案 JSON")?;
    for option in &draft.options {
        fields(
            option,
            &["name", "approach", "interfaces", "tradeoffs", "prototype"],
        )?;
    }
    let names: Vec<_> = draft
        .options
        .iter()
        .filter_map(|o| o["name"].as_str())
        .collect();
    if !distinct_options(&names)
        || !names.contains(&draft.chosen.as_str())
        || draft.recommendation.trim().is_empty()
        || draft.risks.trim().is_empty()
    {
        return Err("方案重名、缺少推荐或风险依据".into());
    }
    validate_steps(&v.criteria, &draft.steps)?;
    let mut out = serde_json::to_value(draft).map_err(err)?;
    out["job"] = json!(j.id);
    out["run"] = json!(j.run);
    out["candidate_digest"] = json!(hash(&j.candidate)?);
    out["feedback"] = json!([]);
    Ok(out)
}

pub(super) fn update(s: &mut Office, v: &mut Version, b: &Value, time: u64) -> R<()> {
    match b["op"].as_str() {
        Some("request") => {
            if s.paused || v.job.is_some() || v.proposal.is_some() {
                return Err("已暂停或已有原单，请核对原单".into());
            }
            let text = brief(v)?;
            let title = format!(
                "方案设计 #{} v{} · {}",
                b["id"],
                v.revision,
                v.title.chars().take(80).collect::<String>()
            );
            v.job = Some(engine::design_order(s, title, &text)?);
            v.request = Some(text);
        }
        Some("import") => {
            if v.job.is_none() || b["job"].as_u64() != v.job || v.proposal.is_some() {
                return Err("请指定本版尚未导入的原工单".into());
            }
            v.proposal = Some(candidate(s, v)?);
        }
        Some("feedback") => {
            let p = v.proposal.as_mut().ok_or("请先导入候选")?;
            let note = field(b, "note", 500)?;
            let option = b["option"].as_str().ok_or("缺少方案名")?;
            if !p["options"]
                .as_array()
                .is_some_and(|list| list.iter().any(|o| o["name"] == option))
            {
                return Err("本版没有该方案".into());
            }
            let rows = p["feedback"].as_array_mut().ok_or("反馈记录异常")?;
            if rows
                .iter()
                .any(|r| r["option"] == option && r["note"] == note)
            {
                return Err("本版已记录同一条反馈".into());
            }
            rows.push(json!({"option":option,"note":note,"time":time}));
        }
        _ => return Err("不支持此设计操作".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_steps_name_the_unmapped_clauses() {
        let row = json!({"clause":"C2","work":"x","test":"y","expected":"z","evidence":"w"});
        let issue = validate_steps("C1 | one\nC2 | two\nC3 | three", &[row]).unwrap_err();
        assert!(issue.contains("C1、C3") && !issue.contains("C2"));
    }

    #[test]
    fn distinct_and_bounded_names() {
        assert!(distinct_options(&["A", "B"]));
        assert!(!distinct_options(&[" A", "a "]));
        assert!(!distinct_options(&["one"]));
        assert!(!distinct_options(&["a\tb", "b"]));
        assert!(!distinct_options(&["a", &"文".repeat(61)]));
    }
}
