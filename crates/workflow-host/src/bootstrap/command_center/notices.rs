//! Private controller inbox. Acknowledge only the events actually displayed.
use super::*;
use std::collections::BTreeSet;

mod ack;
mod classification;
pub(in crate::bootstrap) use classification::project_notices;

fn unread_count(ids: &[u64], seen: &[u64]) -> usize {
    let mut remaining = ids;
    let mut count = 0;

    while let Some((&id, rest)) = remaining.split_first() {
        if id != 0 && !seen.contains(&id) && !rest.contains(&id) {
            count += 1;
        }
        remaining = rest;
    }

    count
}

fn latest_notices(records: &[(u64, u64, String)]) -> Vec<usize> {
    let mut latest = std::collections::HashMap::<(u64, &str), usize>::new();
    let mut result = Vec::new();
    for (index, (sequence, ticket, reason)) in records.iter().enumerate() {
        if *ticket == 0 || reason.trim().is_empty() {
            result.push(index);
            continue;
        }
        latest
            .entry((*ticket, reason.as_str()))
            .and_modify(|previous| {
                if *sequence > records[*previous].0 {
                    *previous = index;
                }
            })
            .or_insert(index);
    }
    result.extend(latest.into_values());
    result.sort_unstable_by(|&a, &b| records[b].0.cmp(&records[a].0).then_with(|| a.cmp(&b)));
    result
}

pub(super) fn project(c: &Center) -> (Vec<Value>, usize) {
    ack::project(c)
}

pub(super) fn confirm(c: &mut Center, b: &Value) -> R<Value> {
    ack::confirm(c, b)
}

pub(super) fn sync(c: &mut Center, s: &Office) -> bool {
    let before = c.notices.len();
    let mut emitted: BTreeSet<String> = c
        .notices
        .iter()
        .filter_map(|n| n["event"].as_str().map(str::to_owned))
        .collect();
    let mut next = ack::next_id(c);
    let notices = &mut c.notices;
    let mut add = |kind: &str, row: &Value, text: String, key: String| {
        let event = format!("{kind}:{}:{key}", row["id"]);
        if emitted.insert(event.clone()) {
            let Some(id) = next else { return };
            next = id.checked_add(1);
            let time = row["time"]
                .as_u64()
                .or_else(|| row["created"].as_u64())
                .unwrap_or_else(now);
            notices.push(json!({"id":id,"event":event,"kind":kind,"source":row["id"],
                "job":row["job"],"group":row["group"],"text":text,"time":time}));
        }
    };
    for r in &c.requests {
        add(
            "request",
            r,
            format!(
                "申请 {} · 工单 #{} · {}",
                r["id"],
                r["job"],
                r["reason"].as_str().unwrap_or_default()
            ),
            String::new(),
        );
    }
    for a in &c.answers {
        let label = match a["choice"].as_str() {
            Some("approve") => "批准，另核启用",
            Some("defer") => "暂缓",
            Some("reject") => "拒绝",
            _ => "补充说明",
        };
        add(
            "answer",
            a,
            format!("申请 {} · 已答复 · {label}", a["request"]),
            String::new(),
        );
    }
    for p in &c.permits {
        let label = match p["op"].as_str() {
            Some("activate") => "已启用",
            Some("narrow") => "已收窄",
            Some("codex_budget") => "独立新批",
            Some("invalidate") => "复核依据失效",
            _ => "已撤销",
        };
        add(
            "permit",
            p,
            format!("授权 {} · {label} · 目标 {}", p["id"], p["groups"]),
            String::new(),
        );
    }
    let tracked: BTreeSet<_> = c
        .requests
        .iter()
        .filter_map(|r| r["group"].as_u64())
        .collect();
    for j in s
        .items
        .iter()
        .filter(|j| tracked.contains(&j.group) && j.run > 0)
    {
        let source = json!({"id":j.id,"job":j.id,"group":j.group});
        add(
            "progress",
            &source,
            format!(
                "工单 #{} · 操作 {} · {} · {}",
                j.id, j.run, j.phase, j.state
            ),
            format!("{}:{}:{}", j.run, j.phase, j.state),
        );
    }
    c.notices.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_acknowledgement_cannot_clear_a_later_notice() {
        assert_eq!(unread_count(&[0, 2, 2, 4, 5], &[0, 4, 4, 3]), 2);
        let mut c = Center::default();
        let s = Office::default();
        for id in 1..=2 {
            c.requests.push(json!({"id":id,"job":id,"group":id}));
            assert!(sync(&mut c, &s));
            assert!(!sync(&mut c, &s));
        }
        assert!(confirm(&mut c, &json!({"ids":[1,3]})).is_err());
        assert_eq!(project(&c).1, 2);
        confirm(&mut c, &json!({"ids":[1,1]})).unwrap();
        assert_eq!(
            confirm(&mut c, &json!({"ids":[1]})).unwrap()["unchanged"],
            true
        );
        assert_eq!(project(&c).1, 1);
    }
}
