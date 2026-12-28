use std::collections::{HashMap, HashSet};

pub fn retry_plan(
    order: &[u64],
    edges: &[(u64, u64)],
    culprits: &[u64],
) -> Result<(Vec<u64>, Vec<u64>), &'static str> {
    if order.is_empty() {
        return Err("order must not be empty");
    }

    let mut positions = HashMap::with_capacity(order.len());
    for (index, &id) in order.iter().enumerate() {
        if id == 0 {
            return Err("order IDs must be positive");
        }
        if positions.insert(id, index).is_some() {
            return Err("duplicate order ID");
        }
    }

    if culprits.is_empty() {
        return Err("culprits must not be empty");
    }

    let mut failed = HashSet::with_capacity(culprits.len());
    for &id in culprits {
        if !positions.contains_key(&id) {
            return Err("culprit is not in order");
        }
        if !failed.insert(id) {
            return Err("duplicate culprit");
        }
    }

    let mut seen_edges = HashSet::with_capacity(edges.len());
    let mut successors = vec![Vec::<usize>::new(); order.len()];

    for &(dependent, prerequisite) in edges {
        let &dependent_index = positions
            .get(&dependent)
            .ok_or("dependent is not in order")?;
        let &prerequisite_index = positions
            .get(&prerequisite)
            .ok_or("prerequisite is not in order")?;

        if prerequisite_index >= dependent_index {
            return Err("prerequisite must precede dependent");
        }
        if !seen_edges.insert((dependent, prerequisite)) {
            return Err("duplicate edge");
        }

        successors[prerequisite_index].push(dependent_index);
    }

    // 责任工单与因依赖关系而等待的工单分别记录。
    let mut blocked = vec![false; order.len()];
    let mut retry = Vec::new();
    let mut waiting = Vec::new();

    // 已验证所有前置均在后继之前，按原序一次遍历即可传播阻塞。
    for (index, &id) in order.iter().enumerate() {
        if failed.contains(&id) || blocked[index] {
            waiting.push(id);
            for &next in &successors[index] {
                blocked[next] = true;
            }
        } else {
            retry.push(id);
        }
    }

    Ok((retry, waiting))
}

#[cfg(test)]
mod tests {
    use super::retry_plan;

    #[test]
    fn chain_with_middle_failure() {
        let order = [10, 20, 30, 40, 50];
        let edges = [(20, 10), (30, 20), (40, 30), (50, 40)];

        assert_eq!(
            retry_plan(&order, &edges, &[30]),
            Ok((vec![10, 20], vec![30, 40, 50]))
        );
    }

    #[test]
    fn chain_with_root_failure() {
        assert_eq!(
            retry_plan(&[1, 2, 3, 4], &[(4, 3), (3, 2), (2, 1)], &[1]),
            Ok((vec![], vec![1, 2, 3, 4]))
        );
    }

    #[test]
    fn unrelated_items_preserve_original_order() {
        let order = [90, 12, 70, 3, 50, 8, 20];
        let edges = [(70, 90), (50, 70), (8, 12), (20, 3)];

        assert_eq!(
            retry_plan(&order, &edges, &[90]),
            Ok((vec![12, 3, 8, 20], vec![90, 70, 50]))
        );
    }

    #[test]
    fn diamond_and_shared_dependencies() {
        let order = [1, 2, 3, 4, 5, 6, 7];
        let edges = [
            (2, 1),
            (3, 1),
            (4, 2),
            (4, 3),
            (5, 3),
            (6, 4),
            (6, 5),
            (7, 1),
        ];

        assert_eq!(
            retry_plan(&order, &edges, &[2]),
            Ok((vec![1, 3, 5, 7], vec![2, 4, 6]))
        );
    }

    #[test]
    fn failure_does_not_block_prerequisites_or_siblings() {
        let order = [8, 6, 4, 2];
        let edges = [(6, 8), (4, 8), (2, 6)];

        assert_eq!(
            retry_plan(&order, &edges, &[6]),
            Ok((vec![8, 4], vec![6, 2]))
        );
    }

    #[test]
    fn multiple_culprits_with_overlapping_descendants() {
        let order = [10, 20, 30, 40, 50, 60, 70];
        let edges = [(30, 10), (40, 20), (50, 30), (50, 40), (60, 50)];

        assert_eq!(
            retry_plan(&order, &edges, &[40, 10]),
            Ok((vec![20, 70], vec![10, 30, 40, 50, 60]))
        );
    }

    #[test]
    fn culprit_can_also_depend_on_another_culprit() {
        assert_eq!(
            retry_plan(&[1, 2, 3, 4, 5], &[(2, 1), (3, 2), (4, 3)], &[3, 1]),
            Ok((vec![5], vec![1, 2, 3, 4]))
        );
    }

    #[test]
    fn no_edges() {
        assert_eq!(
            retry_plan(&[7, 2, 9, 4], &[], &[4, 2]),
            Ok((vec![7, 9], vec![2, 4]))
        );
    }

    #[test]
    fn single_culprit_only() {
        assert_eq!(retry_plan(&[1], &[], &[1]), Ok((vec![], vec![1])));
    }

    #[test]
    fn all_items_are_culprits() {
        assert_eq!(
            retry_plan(&[3, 1, 2], &[(2, 1)], &[2, 3, 1]),
            Ok((vec![], vec![3, 1, 2]))
        );
    }

    #[test]
    fn supports_maximum_positive_id() {
        assert_eq!(
            retry_plan(&[u64::MAX, 1, 2], &[(2, u64::MAX)], &[u64::MAX]),
            Ok((vec![1], vec![u64::MAX, 2]))
        );
    }

    #[test]
    fn rejects_empty_order() {
        assert!(retry_plan(&[], &[], &[]).is_err());
        assert!(retry_plan(&[], &[], &[1]).is_err());
    }

    #[test]
    fn rejects_zero_order_id() {
        assert!(retry_plan(&[0, 1], &[], &[1]).is_err());
        assert!(retry_plan(&[1, 0, 2], &[], &[0]).is_err());
    }

    #[test]
    fn rejects_duplicate_order_ids() {
        assert!(retry_plan(&[1, 2, 1], &[], &[2]).is_err());
    }

    #[test]
    fn rejects_empty_culprits() {
        assert!(retry_plan(&[1, 2], &[(2, 1)], &[]).is_err());
    }

    #[test]
    fn rejects_duplicate_culprits() {
        assert!(retry_plan(&[1, 2, 3], &[], &[2, 1, 2]).is_err());
    }

    #[test]
    fn rejects_unknown_or_zero_culprits() {
        assert!(retry_plan(&[1, 2], &[], &[3]).is_err());
        assert!(retry_plan(&[1, 2], &[], &[1, 3]).is_err());
        assert!(retry_plan(&[1, 2], &[], &[0]).is_err());
    }

    #[test]
    fn rejects_unknown_edge_endpoints() {
        let order = [1, 2, 3];
        assert!(retry_plan(&order, &[(4, 1)], &[1]).is_err());
        assert!(retry_plan(&order, &[(2, 4)], &[1]).is_err());
        assert!(retry_plan(&order, &[(4, 5)], &[1]).is_err());
        assert!(retry_plan(&order, &[(0, 1)], &[1]).is_err());
        assert!(retry_plan(&order, &[(2, 0)], &[1]).is_err());
    }

    #[test]
    fn rejects_self_dependency() {
        assert!(retry_plan(&[1, 2], &[(2, 2)], &[1]).is_err());
    }

    #[test]
    fn rejects_reversed_dependency() {
        assert!(retry_plan(&[1, 2, 3], &[(1, 3)], &[2]).is_err());
        assert!(retry_plan(&[30, 10, 20], &[(30, 10)], &[20]).is_err());
    }

    #[test]
    fn rejects_cycles() {
        assert!(retry_plan(&[1, 2, 3], &[(2, 1), (3, 2), (1, 3)], &[1]).is_err());
    }

    #[test]
    fn rejects_duplicate_edges() {
        assert!(retry_plan(&[1, 2, 3], &[(2, 1), (3, 2), (2, 1)], &[1]).is_err());
    }

    #[test]
    fn validates_edges_even_when_all_items_fail() {
        assert!(retry_plan(&[1, 2], &[(1, 2)], &[1, 2]).is_err());
        assert!(retry_plan(&[1, 2], &[(2, 1), (2, 1)], &[1, 2]).is_err());
    }
}
