//! A voted order is a projection of the original queue, never a budget or a release.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
mod insertion;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Order {
    version: u64,
    revision: u64,
    at: u64,
    before: Vec<u64>,
    groups: Vec<u64>,
    reason: String,
}

fn permutation(before: &[u64], after: &[u64]) -> bool {
    let from: BTreeSet<_> = before.iter().copied().collect();
    !from.contains(&0)
        && from.len() == before.len()
        && from.len() == after.len()
        && from == after.iter().copied().collect()
        && before != after
}

impl Office {
    pub(super) fn has_order(&self) -> bool {
        !self.orders.is_empty()
    }
    pub(super) fn order_version(&self) -> u64 {
        self.orders.len() as u64
    }

    pub(super) fn check_orders(&self) -> bool {
        let known: BTreeSet<_> = self.items.iter().map(|j| j.group).collect();
        self.orders.iter().enumerate().all(|(i, p)| {
            p.version == i as u64 + 1
                && p.revision < self.revision
                && (i == 0 || p.revision > self.orders[i - 1].revision)
                && permutation(&p.before, &p.groups)
                && p.groups.iter().all(|g| known.contains(g))
                && !p.reason.trim().is_empty()
        })
    }
    pub(super) fn ordered_indices(&self) -> Vec<usize> {
        let mut indices: Vec<_> = (0..self.items.len()).collect();
        if let Some(order) = self.orders.last() {
            let rank: BTreeMap<_, _> = order
                .groups
                .iter()
                .enumerate()
                .map(|(i, g)| (*g, i))
                .collect();
            // A stable sort preserves the native child sequence. Later groups append in arrival order.
            indices.sort_by_key(|&i| {
                rank.get(&self.items[i].group)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        indices
    }
    pub(super) fn unfinished_groups(&self) -> Vec<u64> {
        let mut seen = BTreeSet::new();
        self.ordered_indices()
            .into_iter()
            .map(|i| &self.items[i])
            .filter(|j| j.state != "done" && seen.insert(j.group))
            .map(|j| j.group)
            .collect()
    }
    #[cfg(test)]
    pub(super) fn test_order(&mut self, groups: Vec<u64>) {
        self.orders.push(Order {
            version: self.order_version() + 1,
            revision: self.revision,
            at: now(),
            before: self.unfinished_groups(),
            groups,
            reason: "fixture".to_string(),
        });
    }
    fn local_wait(&self, tx: &dyn Tx, j: &Job) -> Result<bool, Error> {
        if j.state == "blocked"
            && j.phase == "work"
            && j.id == j.group
            && j.run > 0
            && !j.plan.held
            && !j.plan.cancelled
            && self.native.recorded_scope().is_none()
            && self.items.iter().filter(|i| i.group == j.group).count() == 1
            && validation::idle(tx)?
            && !escalation::pending(tx, j.id)?
        {
            return Ok(command_center::recovery_operations(tx)?.iter().any(|op| {
                let provider = &op["facts"]["provider"];
                op["job"] == j.id
                    && op["run"] == j.run
                    && op["attempt"] == j.attempt
                    && op["phase"] == "work"
                    && ((op["event"] == "receipt"
                        && provider["account_exhaustion"]["run"] == j.run
                        && provider["account_exhaustion"]["job"] == j.id)
                        || (op["event"] == "cost_pending" && provider["charge"] == "pending"))
            }));
        }
        if j.state != "acceptance"
            || j.phase != "review"
            || j.run == 0
            || j.group != j.id
            || j.author == j.reviewer
            || j.candidate.is_empty()
            || !j.review.starts_with("PASS\n")
            || j.plan.held
            || j.plan.cancelled
            || self.native.recorded_scope().is_some()
            || self.items.iter().filter(|i| i.group == j.group).count() != 1
            || !validation::idle(tx)?
            || escalation::pending(tx, j.id)?
        {
            return Ok(false);
        }
        Ok(command_center::recovery_operations(tx)?.iter().any(|op| {
            op["event"] == "receipt"
                && op["phase"] == "review"
                && op["job"] == j.id
                && op["run"] == j.run
                && op["attempt"] == j.attempt
                && op["facts"]["valid"] == true
                && op["facts"]["next_state"] == "acceptance"
        }))
    }
    fn order_barrier(&self, tx: &dyn Tx, epoch: &str) -> &'static str {
        if self.paused || !self.issue.is_empty() {
            return "停令或运行故障尚未解除";
        }
        if self.native.order_locked(epoch) {
            return "请先核清在途并撤销当前通道额度";
        }
        if self.items.iter().any(|j| {
            j.state != "done"
                && (j.state != "queued" || j.plan.cancelled || j.attempt != 0 || j.run != 0)
                && !self.local_wait(tx, j).unwrap_or(false)
                && !(j.state == "returned"
                    && !j.plan.cancelled
                    && !j.plan.held
                    && self.native.recorded_scope().is_none()
                    && self.items.iter().filter(|k| k.group == j.group).count() == 1
                    && validation::idle(tx).unwrap_or(false)
                    && sprint::handed_back(tx, j).unwrap_or(false))
        }) {
            return "有已启动、待签收、未决或已取消的工单，不能改变本次顺序";
        }
        ""
    }
}

pub(super) fn view(tx: &dyn Tx, s: &Office, epoch: &str) -> Value {
    json!({"version":s.order_version(),"active":s.has_order(),"groups":s.unfinished_groups(),
        "reason":s.orders.last().map_or("",|x|x.reason.as_str()),"blocked":s.order_barrier(tx,epoch),
        "history":s.orders.iter().rev().take(5).collect::<Vec<_>>()})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    op: String,
    version: u64,
    groups: Vec<u64>,
    reason: String,
}

pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Request {
        body: Body,
    }
    let req: Request = serde_json::from_slice(bytes).map_err(|_| "排程字段重复或格式错误")?;
    if req.body.op != "order" {
        return Err("未知排程操作".into());
    }
    Ok(())
}

pub(super) fn apply(
    tx: &dyn Tx,
    s: &mut Office,
    b: &Value,
    epoch: &str,
) -> Result<R<Value>, Error> {
    let Ok(change) = serde_json::from_value::<Body>(b.clone()) else {
        return Ok(Err("排程格式错误".into()));
    };
    let reason = change.reason.trim();
    let blocked = s.order_barrier(tx, epoch);
    if !blocked.is_empty() {
        return Ok(Err(blocked.into()));
    }
    if change.op != "order"
        || change.version != s.order_version()
        || reason.is_empty()
        || reason.chars().count() > 200
    {
        return Ok(Err("请核对计划版本和改序原因（1–200 字）".into()));
    }
    let before = s.unfinished_groups();
    if !permutation(&before, &change.groups) {
        return Ok(Err(
            "请逐一列出全部未完成目标，含挂起项。不能重复、遗漏、原序重交或使用子单号。".into(),
        ));
    }
    if s.items
        .iter()
        .any(|j| matches!(j.state.as_str(), "returned" | "acceptance" | "blocked"))
    {
        // No editing of a retired group, its peers, or their relative order.
        // Only promote a pristine group, subject to the normal dependency checks.
        let target = change.groups[0];
        if !change.groups[1..]
            .iter()
            .eq(before.iter().filter(|&&id| id != target))
            || s.items.iter().filter(|j| j.group == target).any(|j| {
                j.state != "queued"
                    || j.phase != "work"
                    || j.task != 0
                    || j.attempt != 0
                    || j.run != 0
                    || j.plan.held
                    || j.plan.cancelled
            })
        {
            return Ok(Err(
                "交还后仅可前移一个未启动且未挂起的独立目标，其他目标须保持原相对顺序".into(),
            ));
        }
    }
    if !command_center::order_audit_ok(tx)? {
        return Ok(Err("审批历史异常，请保留原件".into()));
    }
    if !resource_center::order_ok(tx, s, &change.groups)? {
        return Ok(Err("原前置必须在对应目标之前，且不能有在途租约".into()));
    }
    let version = s
        .order_version()
        .checked_add(1)
        .ok_or(Error::SequenceExhausted)?;
    s.orders.push(Order {
        version,
        revision: s.revision,
        at: now(),
        before,
        groups: change.groups,
        reason: reason.to_owned(),
    });
    Ok(Ok(
        json!({"version":version,"active":true,"dispatched":false}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_permutation_only() {
        for bad in [
            vec![],
            vec![8],
            vec![8, 8],
            vec![8, 0],
            vec![7, 8],
            vec![9, 7],
            vec![8, 7, 9],
        ] {
            assert!(!permutation(&[7, 8], &bad));
        }
        assert!(permutation(&[7, 8], &[8, 7]));
        assert!(
            check_call(
                br#"{"body":{"op":"order","version":0,"groups":[2,1],"reason":"a","reason":"b"}}"#
            )
            .is_err()
        );
    }
    #[test]
    fn unchanged_ids_and_oldest_member_first() {
        let mut s = Office::default();
        for (id, group) in [(1, 1), (2, 1), (3, 3)] {
            s.items.push(Job {
                id,
                group,
                state: "queued".into(),
                ..Job::default()
            });
        }
        s.test_order(vec![3, 1]);
        s.revision += 1;
        s.items.push(Job {
            id: 4,
            group: 4,
            state: "queued".into(),
            ..Job::default()
        });
        assert_eq!(s.ordered_indices(), vec![2, 0, 1, 3]);
        assert_eq!(s.unfinished_groups(), vec![3, 1, 4]);
        assert!(s.check_orders());
        s.orders[0].groups[0] = 4;
        assert!(!s.check_orders());
    }
}
