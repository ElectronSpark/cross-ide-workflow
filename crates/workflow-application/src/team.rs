//! 单工程协作规则。宿主负责核定主体与时钟，持久化时与原单共用一次事务。
pub mod decisions;
pub mod inbox;
use std::collections::BTreeSet;

pub struct Clause {
    pub id: u64,
    pub cancelled: bool,
    pub valid_signed: bool,
}

/// 来自工作台 #4 的第二版。取消与跨迭代都不改变目标要求。
pub fn coverage(
    required: &BTreeSet<u64>,
    clauses: &[Clause],
    integrated: bool,
) -> (BTreeSet<u64>, bool) {
    let accepted: BTreeSet<u64> = clauses
        .iter()
        .filter(|c| c.valid_signed && !c.cancelled)
        .map(|c| c.id)
        .collect();
    let missing: BTreeSet<u64> = required.difference(&accepted).copied().collect();
    let closable = integrated && !required.is_empty() && missing.is_empty();
    (missing, closable)
}
#[test]
fn invalid_coverage_cannot_close() {
    let clause = |id, cancelled, valid_signed| Clause {
        id,
        cancelled,
        valid_signed,
    };
    let one = BTreeSet::from([1]);
    let both = BTreeSet::from([1, 2]);
    let cancelled = [clause(1, true, true)];
    assert_eq!(coverage(&one, &cancelled, true), (one.clone(), false));
    assert_eq!(
        coverage(&BTreeSet::new(), &[], true),
        (BTreeSet::new(), false)
    );
    let rows = [
        clause(1, false, true),
        clause(1, false, true),
        clause(2, false, false),
        clause(2, true, true),
    ];
    assert_eq!(coverage(&both, &rows, true), (BTreeSet::from([2]), false));
    assert_eq!(coverage(&one, &rows, false), (BTreeSet::new(), false));
    assert_eq!(coverage(&one, &rows, true), (BTreeSet::new(), true));
}
