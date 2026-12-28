pub fn isolate<F>(items: &[u64], limit: usize, mut check: F) -> Result<Vec<u64>, &'static str>
where
    F: FnMut(&[u64]) -> Result<bool, &'static str>,
{
    if items.is_empty() {
        return Err("empty input");
    }

    let mut seen = std::collections::HashSet::with_capacity(items.len());
    for &item in items {
        if item == 0 {
            return Err("item must be positive");
        }
        if !seen.insert(item) {
            return Err("duplicate item");
        }
    }

    let mut remaining = limit;
    let mut probe = |candidate: &[u64]| -> Result<bool, &'static str> {
        if remaining == 0 {
            return Err("check limit exceeded");
        }
        remaining -= 1;
        check(candidate)
    };

    if !probe(&[])? {
        return Err("empty baseline failed");
    }

    let mut current = items.to_vec();
    let mut candidate = Vec::with_capacity(current.len());
    let mut index = 0;

    while current.len() > 1 && index < current.len() {
        candidate.clear();
        candidate.extend_from_slice(&current[..index]);
        candidate.extend_from_slice(&current[index + 1..]);

        if probe(&candidate)? {
            index += 1;
        } else {
            std::mem::swap(&mut current, &mut candidate);
            index = 0;
        }
    }

    Ok(current)
}

#[cfg(test)]
mod s7_9g_07_batch_isolate_tests {
    use super::isolate;

    #[test]
    fn isolates_single_fault() {
        let result = isolate(&[8, 3, 17, 5], 16, |items| Ok(!items.contains(&17)));
        assert_eq!(result, Ok(vec![17]));
    }

    #[test]
    fn isolates_combination_in_input_order() {
        let result = isolate(&[90, 42, 7, 13, 2], 32, |items| {
            Ok(!(items.contains(&42) && items.contains(&13)))
        });
        assert_eq!(result, Ok(vec![42, 13]));
    }

    #[test]
    fn restarts_scan_after_each_successful_reduction() {
        let mut calls = Vec::new();
        let result = isolate(&[9, 4, 7], 4, |items| {
            calls.push(items.to_vec());
            Ok(!matches!(items, [9, 4, 7] | [9, 7] | [7]))
        });

        assert_eq!(result, Ok(vec![7]));
        assert_eq!(calls, vec![vec![], vec![4, 7], vec![9, 7], vec![7]]);
    }

    #[test]
    fn follows_stable_order_with_multiple_faults() {
        let result = isolate(&[30, 10, 20], 3, |items| {
            Ok(!items.contains(&30) && !items.contains(&20))
        });
        assert_eq!(result, Ok(vec![20]));
    }

    #[test]
    fn retains_irreducible_combination() {
        let items = [11, 5, 19];
        let mut calls = Vec::new();
        let result = isolate(&items, 4, |candidate| {
            calls.push(candidate.to_vec());
            Ok(candidate != items.as_slice())
        });

        assert_eq!(result, Ok(items.to_vec()));
        assert_eq!(calls, vec![vec![], vec![5, 19], vec![11, 19], vec![11, 5]]);
    }

    #[test]
    fn propagates_baseline_environment_error_immediately() {
        let mut calls = 0;
        let result = isolate(&[1, 2], 10, |items| {
            calls += 1;
            assert!(items.is_empty());
            Err("environment unavailable")
        });

        assert_eq!(result, Err("environment unavailable"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn propagates_environment_error_during_reduction_immediately() {
        let mut calls = Vec::new();
        let result = isolate(&[1, 2, 3], 10, |items| {
            calls.push(items.to_vec());
            match items {
                [] => Ok(true),
                [2, 3] => Ok(false),
                [3] => Err("runner blocked"),
                _ => panic!("unexpected check"),
            }
        });

        assert_eq!(result, Err("runner blocked"));
        assert_eq!(calls, vec![vec![], vec![2, 3], vec![3]]);
    }

    #[test]
    fn rejects_failed_empty_baseline() {
        let mut calls = 0;
        let result = isolate(&[1, 2], 8, |items| {
            calls += 1;
            assert!(items.is_empty());
            Ok(false)
        });

        assert_eq!(result, Err("empty baseline failed"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn zero_budget_never_calls_check() {
        let result = isolate(&[1], 0, |_| panic!("budget exceeded"));
        assert_eq!(result, Err("check limit exceeded"));
    }

    #[test]
    fn baseline_consumes_budget() {
        let mut calls = 0;
        let result = isolate(&[1, 2], 1, |items| {
            calls += 1;
            assert!(items.is_empty());
            Ok(true)
        });

        assert_eq!(result, Err("check limit exceeded"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn exhausted_budget_does_not_return_partial_result() {
        let mut calls = 0;
        let result = isolate(&[1, 2, 3, 4], 3, |items| {
            calls += 1;
            Ok(!items.contains(&4))
        });

        assert_eq!(result, Err("check limit exceeded"));
        assert_eq!(calls, 3);
    }

    #[test]
    fn exact_budget_succeeds() {
        let mut calls = 0;
        let result = isolate(&[1, 2, 3, 4], 4, |items| {
            calls += 1;
            Ok(!items.contains(&4))
        });

        assert_eq!(result, Ok(vec![4]));
        assert_eq!(calls, 4);
    }

    #[test]
    fn singleton_reuses_verified_empty_baseline() {
        let mut calls = 0;
        let result = isolate(&[u64::MAX], 1, |items| {
            calls += 1;
            assert!(items.is_empty());
            Ok(true)
        });

        assert_eq!(result, Ok(vec![u64::MAX]));
        assert_eq!(calls, 1);
    }

    #[test]
    fn rejects_invalid_inputs_without_checks() {
        for items in [&[][..], &[0][..], &[1, 0, 2][..], &[7, 3, 7][..]] {
            let result = isolate(items, 10, |_| panic!("unexpected check"));
            assert!(result.is_err());
        }
    }
}
