//! 缺陷关联的活动视图。只计算边集，引用、权限、证据及变更历史由应用层核验和保存。
//! 归并不改写原始端点，撤销归并时无需猜测每条边原来属于哪一单。

use crate::defects::DefectId;
use crate::work::TaskId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Target {
    Defect(DefectId),
    Task(TaskId),
    Fix(String),
    Test(String),
    Decision(String),
    Requirement(String),
}

impl Target {
    fn valid(&self) -> bool {
        match self {
            Self::Defect(DefectId(id)) | Self::Task(TaskId(id)) => *id != 0,
            Self::Fix(id) | Self::Test(id) | Self::Decision(id) | Self::Requirement(id) => {
                !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control)
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Relation {
    /// 重复单 → 直接主单。允许多级归并。
    DuplicateOf,
    /// 至少一端是缺陷，双向。
    RelatedTo,
    /// 两张缺陷单同根，双向，不推断重复。
    SameRootCause,
    /// 缺陷 → 导致它的缺陷、工单、修复、决策或需求。
    CausedBy,
    /// 回归缺陷 → 原缺陷。
    RegressionOf,
    /// 有风险的缺陷、工单、修复、决策或需求 → 可能再现的缺陷。
    MayReintroduce,
    /// 缺陷 → 修复或修复工单。
    FixedBy,
    /// 缺陷 → 保护用例。
    ProtectedBy,
    /// 缺陷 → 影响它的工单、决策或需求。
    AffectedBy,
    /// 新缺陷 → 被取代的旧缺陷。
    Supersedes,
}

impl Relation {
    fn symmetric(self) -> bool {
        matches!(self, Self::RelatedTo | Self::SameRootCause)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Edge {
    pub from: Target,
    pub relation: Relation,
    pub to: Target,
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
pub enum LinkChange {
    Add(Edge),
    Retract(Edge),
    Correct { old: Edge, new: Edge },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkError {
    InvalidTarget,
    InvalidRelation,
    SelfLink,
    MissingEdge,
    MultipleMasters,
    Cycle,
    Conflict,
}

impl Edge {
    /// 仅对对称关系按类型和编号排序。有向边方向错误时拒绝，不自动交换端点。
    pub fn normalized(&self) -> Result<Self, LinkError> {
        use Relation::*;
        use Target::*;
        if !self.from.valid() || !self.to.valid() {
            return Err(LinkError::InvalidTarget);
        }
        if self.from == self.to {
            return Err(LinkError::SelfLink);
        }
        let endpoints = (&self.from, &self.to);
        let allowed = match self.relation {
            RelatedTo => matches!(endpoints, (Defect(_), _) | (_, Defect(_))),
            DuplicateOf | SameRootCause | RegressionOf | Supersedes => {
                matches!(endpoints, (Defect(_), Defect(_)))
            }
            CausedBy => matches!(
                endpoints,
                (
                    Defect(_),
                    Defect(_) | Task(_) | Fix(_) | Decision(_) | Requirement(_)
                )
            ),
            MayReintroduce => matches!(
                endpoints,
                (
                    Defect(_) | Task(_) | Fix(_) | Decision(_) | Requirement(_),
                    Defect(_)
                )
            ),
            FixedBy => matches!(endpoints, (Defect(_), Fix(_) | Task(_))),
            ProtectedBy => matches!(endpoints, (Defect(_), Test(_))),
            AffectedBy => matches!(
                endpoints,
                (Defect(_), Task(_) | Decision(_) | Requirement(_))
            ),
        };
        if !allowed {
            return Err(LinkError::InvalidRelation);
        }
        let mut edge = self.clone();
        if self.relation.symmetric() && self.from > self.to {
            std::mem::swap(&mut edge.from, &mut edge.to);
        }
        Ok(edge)
    }
}

pub type Masters = BTreeMap<DefectId, DefectId>;

pub fn roots(active: &BTreeSet<Edge>) -> Result<Masters, LinkError> {
    let mut parents = Masters::new();
    for edge in active
        .iter()
        .filter(|e| e.relation == Relation::DuplicateOf)
    {
        let (Target::Defect(from), Target::Defect(to)) = (&edge.from, &edge.to) else {
            return Err(LinkError::InvalidRelation);
        };
        if from.0 == 0 || to.0 == 0 {
            return Err(LinkError::InvalidTarget);
        }
        if parents.insert(*from, *to).is_some() {
            return Err(LinkError::MultipleMasters);
        }
    }
    // 只在本次核对中缓存根。迭代追溯也能处理很长的归并链。
    let mut resolved = Masters::new();
    for &start in parents.keys() {
        let mut current = start;
        let mut path = BTreeSet::new();
        while let Some(&parent) = parents.get(&current) {
            if let Some(&root) = resolved.get(&current) {
                current = root;
                break;
            }
            if !path.insert(current) {
                return Err(LinkError::Cycle);
            }
            current = parent;
        }
        for child in path {
            resolved.insert(child, current);
        }
    }
    Ok(resolved)
}

/// 只沿 DuplicateOf 查询。无归并时返回原编号，编号是否已登记由调用方核实。
pub fn canonical(active: &BTreeSet<Edge>, id: DefectId) -> Result<DefectId, LinkError> {
    if id.0 == 0 {
        return Err(LinkError::InvalidTarget);
    }
    Ok(roots(active)?.get(&id).copied().unwrap_or(id))
}

fn check_directions(active: &BTreeSet<Edge>) -> Result<(), LinkError> {
    let resolved = roots(active)?;
    let endpoint = |target: &Target| match target {
        Target::Defect(id) => Target::Defect(*resolved.get(id).unwrap_or(id)),
        other => other.clone(),
    };
    // 以主单为顶点检查剩余的有向关系，防止通过重复单绕过反向冲突和环检查。
    let mut graph = BTreeMap::<Target, BTreeSet<Target>>::new();
    for edge in active {
        if edge.relation.symmetric() || edge.relation == Relation::DuplicateOf {
            continue;
        }
        let (from, to) = (endpoint(&edge.from), endpoint(&edge.to));
        if from == to || graph.get(&to).is_some_and(|out| out.contains(&from)) {
            return Err(LinkError::Conflict);
        }
        graph.entry(from).or_default().insert(to);
    }
    // 同向多种关系只贡献一次入度。拓扑消除后剩余的顶点属于环或依赖环。
    let mut incoming = BTreeMap::<&Target, usize>::new();
    for (from, neighbors) in &graph {
        incoming.entry(from).or_default();
        for to in neighbors {
            *incoming.entry(to).or_default() += 1;
        }
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .filter_map(|(&node, &count)| (count == 0).then_some(node))
        .collect();
    while let Some(node) = ready.pop() {
        for to in graph.get(node).into_iter().flatten() {
            let count = incoming.get_mut(to).expect("已统计所有目标的入度");
            *count -= 1;
            if *count == 0 {
                ready.push(to);
            }
        }
    }
    if incoming.values().any(|&count| count != 0) {
        return Err(LinkError::Cycle);
    }
    Ok(())
}

/// 原边必须仍然有效方可撤销或更正。更正只校验替换后的图，失败时原图不变。
pub fn apply(active: &BTreeSet<Edge>, change: &LinkChange) -> Result<BTreeSet<Edge>, LinkError> {
    let mut next = active
        .iter()
        .map(Edge::normalized)
        .collect::<Result<BTreeSet<_>, _>>()?;
    if let LinkChange::Retract(old) | LinkChange::Correct { old, .. } = change
        && !next.remove(&old.normalized()?)
    {
        return Err(LinkError::MissingEdge);
    }
    match change {
        LinkChange::Add(new) => {
            next.insert(new.normalized()?);
        }
        LinkChange::Correct { new, .. } => {
            // 更正不能覆盖另一条仍有效的边，否则反向更正会误删它。
            if !next.insert(new.normalized()?) {
                return Err(LinkError::Conflict);
            }
        }
        LinkChange::Retract(_) => {}
    }
    check_directions(&next)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::LinkChange::*;
    use super::LinkError::*;
    use super::Relation::*;
    use super::Target::*;
    use super::*;

    fn defect(id: u64) -> Target {
        Defect(DefectId(id))
    }

    fn edge(from: Target, relation: Relation, to: Target) -> Edge {
        Edge { from, relation, to }
    }

    fn pair(from: u64, relation: Relation, to: u64) -> Edge {
        edge(defect(from), relation, defect(to))
    }

    #[test]
    fn typed_endpoints_and_orientation_are_enforced() {
        let task = Task(TaskId(1));
        let fix = Fix("patch-2".into());
        let test = Test("case-3".into());
        let decision = Decision("decision-4".into());
        let req = Requirement("req-5".into());
        for valid in [
            edge(defect(1), FixedBy, task.clone()),
            edge(defect(1), FixedBy, fix.clone()),
            edge(defect(1), ProtectedBy, test.clone()),
            edge(defect(1), CausedBy, fix.clone()),
            edge(defect(1), AffectedBy, req.clone()),
            edge(defect(1), AffectedBy, decision.clone()),
            edge(fix.clone(), MayReintroduce, defect(1)),
        ] {
            assert_eq!(valid.normalized(), Ok(valid.clone()));
            let reversed = edge(valid.to, valid.relation, valid.from);
            assert_eq!(reversed.normalized(), Err(InvalidRelation));
        }
        for invalid in [
            edge(fix.clone(), RelatedTo, task.clone()),
            edge(defect(1), DuplicateOf, task),
            edge(defect(1), SameRootCause, decision),
            edge(defect(1), Supersedes, req),
            edge(defect(1), RegressionOf, fix),
            edge(defect(1), FixedBy, test),
            pair(1, ProtectedBy, 2),
        ] {
            assert_eq!(invalid.normalized(), Err(InvalidRelation));
        }
    }

    #[test]
    fn rejects_empty_identifiers_and_self_links() {
        for invalid in [
            defect(0),
            Task(TaskId(0)),
            Fix("".into()),
            Test("  ".into()),
            Decision(" leading".into()),
            Requirement("part\n2".into()),
        ] {
            let link = edge(defect(1), RelatedTo, invalid);
            assert_eq!(link.normalized(), Err(InvalidTarget));
        }
        for relation in [RelatedTo, SameRootCause, DuplicateOf, CausedBy] {
            assert_eq!(pair(1, relation, 1).normalized(), Err(SelfLink));
        }
        assert_eq!(canonical(&BTreeSet::new(), DefectId(0)), Err(InvalidTarget));
    }

    #[test]
    fn symmetric_add_is_idempotent_in_either_direction_and_retractable() {
        for relation in [RelatedTo, SameRootCause] {
            let reverse = pair(2, relation, 1);
            let forward = pair(1, relation, 2);
            let active = apply(&BTreeSet::new(), &Add(reverse.clone())).unwrap();
            assert_eq!(active, BTreeSet::from([forward.clone()]));
            assert_eq!(apply(&active, &Add(forward)), Ok(active.clone()));
            assert_eq!(canonical(&active, DefectId(2)), Ok(DefectId(2)));
            assert_eq!(apply(&active, &Retract(reverse)), Ok(BTreeSet::new()));
        }
        let task = Task(TaskId(3));
        assert_eq!(
            edge(task.clone(), RelatedTo, defect(1)).normalized(),
            Ok(edge(defect(1), RelatedTo, task))
        );
    }

    #[test]
    fn duplicate_chains_have_one_direct_master_and_can_be_split() {
        let first = pair(1, DuplicateOf, 2);
        let second = pair(2, DuplicateOf, 3);
        let original = edge(defect(1), ProtectedBy, Test("test".into()));
        let before = BTreeSet::from([first.clone(), original]);
        let active = apply(&before, &Add(second.clone())).unwrap();
        assert_eq!(canonical(&active, DefectId(1)), Ok(DefectId(3)));
        assert_eq!(apply(&active, &Add(first)), Ok(active.clone()));
        assert_eq!(
            apply(&active, &Add(pair(1, DuplicateOf, 3))),
            Err(MultipleMasters)
        );
        assert_eq!(apply(&active, &Add(pair(3, DuplicateOf, 1))), Err(Cycle));
        let split = apply(&active, &Retract(second.clone())).unwrap();
        assert_eq!(split, before);
        assert_eq!(canonical(&split, DefectId(1)), Ok(DefectId(2)));
        assert_eq!(apply(&split, &Retract(second)), Err(MissingEdge));
    }

    #[test]
    fn canonical_rejects_ambiguous_and_cyclic_input() {
        let first = pair(1, DuplicateOf, 2);
        let ambiguous = BTreeSet::from([first.clone(), pair(1, DuplicateOf, 3)]);
        let cycle = BTreeSet::from([first, pair(2, DuplicateOf, 1)]);
        assert_eq!(canonical(&ambiguous, DefectId(1)), Err(MultipleMasters));
        assert_eq!(canonical(&cycle, DefectId(2)), Err(Cycle));
    }

    #[test]
    fn checks_directed_cycles_across_relations_and_duplicate_groups() {
        let active = BTreeSet::from([
            pair(1, RegressionOf, 2),
            pair(1, Supersedes, 2),
            pair(2, CausedBy, 3),
            pair(4, DuplicateOf, 1),
        ]);
        assert_eq!(apply(&active, &Add(pair(2, CausedBy, 4))), Err(Conflict));
        assert_eq!(apply(&active, &Add(pair(3, MayReintroduce, 4))), Err(Cycle));
        assert_eq!(apply(&active, &Add(pair(3, DuplicateOf, 1))), Err(Conflict));
        assert_eq!(apply(&active, &Add(pair(2, DuplicateOf, 4))), Err(Conflict));
        assert!(apply(&active, &Add(pair(3, SameRootCause, 4))).is_ok());
    }

    #[test]
    fn correction_replaces_one_edge_atomically_and_can_be_reversed() {
        let old = pair(2, DuplicateOf, 3);
        let new = pair(2, DuplicateOf, 4);
        let initial = BTreeSet::from([pair(1, DuplicateOf, 2), old.clone()]);
        let correct = |new| Correct {
            old: old.clone(),
            new,
        };
        assert_eq!(
            apply(&initial, &correct(pair(2, DuplicateOf, 1))),
            Err(Cycle)
        );
        assert_eq!(
            apply(&initial, &correct(pair(2, FixedBy, 4))),
            Err(InvalidRelation)
        );
        assert_eq!(
            apply(&BTreeSet::new(), &correct(new.clone())),
            Err(MissingEdge)
        );
        assert_eq!(canonical(&initial, DefectId(1)), Ok(DefectId(3)));
        let changed = apply(&initial, &correct(new.clone())).unwrap();
        assert_eq!(canonical(&changed, DefectId(1)), Ok(DefectId(4)));
        assert_eq!(
            apply(&changed, &Correct { old: new, new: old }),
            Ok(initial)
        );
    }

    #[test]
    fn correction_does_not_overwrite_an_independent_active_link() {
        let old = pair(1, RelatedTo, 2);
        let active = BTreeSet::from([old.clone(), pair(1, RelatedTo, 3)]);
        let correct = |to| Correct {
            old: old.clone(),
            new: pair(to, RelatedTo, 1),
        };
        assert_eq!(apply(&active, &correct(2)), Ok(active.clone()));
        assert_eq!(apply(&active, &correct(3)), Err(Conflict));
    }
}
