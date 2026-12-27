//! 单次快照的纯调度规则。调用方先核验授权、停令、依赖、范围与预算，
//! 并在同一写事务中复查所有池、处理越过次数和整组预留。

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

#[derive(
    serde::Serialize,
    serde::Deserialize,
    Debug,
    Clone,
    Copy,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Default,
)]
#[repr(u8)]
pub enum Priority {
    P0,
    P1,
    #[default]
    P2,
    P3,
    P4,
}

impl Priority {
    /// 仅对本轮就绪等待计时，计入容量等待，扣除暂停和阻塞。领取时冻结结果。
    #[must_use]
    pub fn aged(self, ready_seconds: u64) -> Self {
        if self == Self::P0 {
            return Self::P0;
        }
        match u64::from(self as u8).saturating_sub(ready_seconds / 1800) {
            4 => Self::P4,
            3 => Self::P3,
            2 => Self::P2,
            _ => Self::P1,
        }
    }
}

/// 调用方沿等待图计算继承后的有效值，用切片的稳定排序按以下字段升序扫描。
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub struct ReadyKey<'a> {
    pub effective: Priority,
    pub ready_seq: u64,
    pub task_id: &'a str,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct YieldTarget {
    /// 只移除本请求传播的继承，保留其他等待者的影响。
    pub effective_without_request: Priority,
    /// 调用方已确认身份、检查点、无在途请求、无提交、未决调用、复核或交接保护。
    pub safe_to_yield: bool,
}

/// 调用方按低优先级、租约编号选足目标。返回值仅表示可请求，持有者仍可拒绝。
#[must_use]
pub fn can_request_yield(
    base: Priority,
    is_contending_head: bool,
    release_would_fit_bundle: bool,
    targets: &[YieldTarget],
) -> bool {
    matches!(base, Priority::P0 | Priority::P1)
        && is_contending_head
        && release_would_fit_bundle
        && !targets.is_empty()
        && targets
            .iter()
            .all(|t| t.safe_to_yield && base < t.effective_without_request)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Claim {
    pub units: u64,
    pub exclusive: bool,
}

/// 以下状态均占容量。仅在确认释放后，调用方才可从快照移除租约。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LeaseState {
    Reserved,
    Occupied,
    Releasing,
    Unknown,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Lease<'a> {
    pub lease_id: &'a str,
    pub claim: Claim,
    pub state: LeaseState,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Capacity {
    Fits,
    Wait,
    InvalidDemand,
    InconsistentSnapshot,
}

/// 单一规范池、同一计量单位。相同租约跨状态仅计一次，份额矛盾时需核对账实。
#[must_use]
pub fn check_capacity(capacity: u64, leases: &[Lease<'_>], request: Claim) -> Capacity {
    if request.units == 0 || request.units > capacity {
        return Capacity::InvalidDemand;
    }
    let mut seen = BTreeMap::new();
    let mut free = capacity;
    let mut exclusive = false;
    for lease in leases {
        if lease.lease_id.trim().is_empty() || lease.claim.units == 0 {
            return Capacity::InconsistentSnapshot;
        }
        if let Some(previous) = seen.insert(lease.lease_id, lease.claim) {
            if previous != lease.claim {
                return Capacity::InconsistentSnapshot;
            }
            continue;
        }
        if exclusive || (lease.claim.exclusive && seen.len() > 1) {
            return Capacity::InconsistentSnapshot;
        }
        let Some(remaining) = free.checked_sub(lease.claim.units) else {
            return Capacity::InconsistentSnapshot;
        };
        free = remaining;
        exclusive = lease.claim.exclusive;
    }
    if exclusive || (request.exclusive && !seen.is_empty()) || request.units > free {
        Capacity::Wait
    } else {
        Capacity::Fits
    }
}

#[cfg(test)]
mod tests {
    use super::LeaseState::*;
    use super::Priority::*;
    use super::*;

    #[test]
    fn aging_respects_whole_intervals_and_emergency_boundary() {
        assert_eq!(Priority::default(), P2);
        assert_eq!(P4.aged(1799), P4);
        assert_eq!(P4.aged(1800), P3);
        assert_eq!(P4.aged(5399), P2);
        assert_eq!(P4.aged(5400), P1);
        assert_eq!(P4.aged(u64::MAX), P1);
        assert_eq!(P0.aged(u64::MAX), P0);
    }

    #[test]
    fn aged_work_wins_earlier_sequence_and_id_breaks_ties() {
        let key = |effective, ready_seq, task_id| ReadyKey {
            effective,
            ready_seq,
            task_id,
        };
        let mut queue = [
            key(P1, 2, "b"),
            key(P4.aged(5400), 1, "c"),
            key(P0, 3, "d"),
            key(P1, 2, "a"),
        ];
        queue.sort();
        assert_eq!(queue.map(|item| item.task_id), ["d", "c", "a", "b"]);
    }

    #[test]
    fn yield_requires_base_rank_and_every_target_to_qualify() {
        let lower = YieldTarget {
            effective_without_request: P3,
            safe_to_yield: true,
        };
        let peer = YieldTarget {
            effective_without_request: P1,
            ..lower
        };
        let pending = YieldTarget {
            safe_to_yield: false,
            ..lower
        };
        assert!(can_request_yield(P1, true, true, &[lower]));
        assert!(can_request_yield(P0, true, true, &[peer]));
        assert!(!can_request_yield(P4, true, true, &[lower]));
        assert!(!can_request_yield(P2, true, true, &[lower]));
        assert!(!can_request_yield(P1, true, true, &[lower, peer]));
        assert!(!can_request_yield(P0, true, true, &[lower, pending]));
        assert!(!can_request_yield(P0, false, true, &[lower]));
        assert!(!can_request_yield(P0, true, false, &[lower]));
        assert!(!can_request_yield(P0, true, true, &[]));
    }

    fn shared(units: u64) -> Claim {
        Claim {
            units,
            exclusive: false,
        }
    }

    fn lease(id: &str, units: u64, state: LeaseState) -> Lease<'_> {
        Lease {
            lease_id: id,
            claim: shared(units),
            state,
        }
    }

    #[test]
    fn second_request_must_see_first_reservation() {
        let mut pool = vec![lease("a", 4, Occupied), lease("b", 2, Reserved)];
        assert_eq!(check_capacity(8, &pool, shared(2)), Capacity::Fits);
        pool.push(lease("c", 2, Reserved));
        assert_eq!(check_capacity(8, &pool, shared(2)), Capacity::Wait);
    }

    #[test]
    fn uncertain_units_stay_charged_once_and_exclusivity_is_bidirectional() {
        let pool = [lease("a", 2, Releasing), lease("b", 1, Unknown)];
        assert_eq!(check_capacity(4, &pool, shared(1)), Capacity::Fits);
        assert_eq!(check_capacity(4, &pool, shared(2)), Capacity::Wait);
        let repeated = [pool[0], lease("a", 2, Occupied), pool[1]];
        assert_eq!(check_capacity(4, &repeated, shared(1)), Capacity::Fits);
        let exclusive = Claim {
            units: 1,
            exclusive: true,
        };
        assert_eq!(check_capacity(4, &[], exclusive), Capacity::Fits);
        assert_eq!(check_capacity(4, &pool, exclusive), Capacity::Wait);
        let held = Lease {
            claim: exclusive,
            ..pool[0]
        };
        assert_eq!(check_capacity(4, &[held], shared(1)), Capacity::Wait);
    }

    #[test]
    fn malformed_demand_or_ledger_cannot_wrap_into_free_capacity() {
        for units in [0, 5] {
            assert_eq!(
                check_capacity(4, &[], shared(units)),
                Capacity::InvalidDemand
            );
        }
        let conflict = [lease("a", 1, Reserved), lease("a", 2, Occupied)];
        let overflow = [lease("a", u64::MAX, Unknown), lease("b", 1, Occupied)];
        for pool in [conflict, overflow] {
            assert_eq!(
                check_capacity(u64::MAX, &pool, shared(1)),
                Capacity::InconsistentSnapshot
            );
        }
    }
}
