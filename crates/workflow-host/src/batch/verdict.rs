use std::collections::HashSet;

pub fn verdict(
    merge: Option<bool>,
    baseline: Option<bool>,
    checks: &[(String, Option<bool>)],
    required: &[String],
) -> &'static str {
    if baseline != Some(true) || required.is_empty() {
        return "blocked";
    }

    let mut pending = HashSet::with_capacity(required.len());
    for name in required {
        if name.trim().is_empty() || !pending.insert(name.as_str()) {
            return "blocked";
        }
    }

    match merge {
        None => return "blocked",
        Some(false) => {
            return if checks.is_empty() {
                "conflict"
            } else {
                "blocked"
            };
        }
        Some(true) => {}
    }

    if checks.len() != required.len() {
        return "blocked";
    }

    let mut failed = false;
    for (name, result) in checks {
        if !pending.remove(name.as_str()) {
            return "blocked";
        }

        match result {
            None => return "blocked",
            Some(false) => failed = true,
            Some(true) => {}
        }
    }

    if !pending.is_empty() {
        return "blocked";
    }

    if failed { "regression" } else { "passed" }
}

#[cfg(test)]
mod tests {
    use super::verdict;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|name| (*name).to_owned()).collect()
    }

    fn results(values: &[(&str, Option<bool>)]) -> Vec<(String, Option<bool>)> {
        values
            .iter()
            .map(|(name, result)| ((*name).to_owned(), *result))
            .collect()
    }

    #[test]
    fn blocked_when_baseline_is_unqualified() {
        let required = names(&["build"]);
        let checks = results(&[("build", Some(true))]);

        for baseline in [None, Some(false)] {
            for merge in [None, Some(false), Some(true)] {
                assert_eq!(verdict(merge, baseline, &checks, &required), "blocked");
                assert_eq!(verdict(merge, baseline, &[], &required), "blocked");
            }
        }
    }

    #[test]
    fn blocked_when_required_is_empty() {
        let checks = results(&[("build", Some(true))]);

        for merge in [None, Some(false), Some(true)] {
            assert_eq!(verdict(merge, Some(true), &[], &[]), "blocked");
            assert_eq!(verdict(merge, Some(true), &checks, &[]), "blocked");
        }
    }

    #[test]
    fn blocked_when_required_contains_blank_names() {
        for blank in ["", " ", "\t", "\n", "\u{3000}"] {
            let required = names(&["build", blank]);
            let checks = results(&[("build", Some(true)), (blank, Some(true))]);

            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                "blocked"
            );
            assert_eq!(verdict(Some(false), Some(true), &[], &required), "blocked");
        }
    }

    #[test]
    fn blocked_when_required_contains_duplicates() {
        let required = names(&["build", "test", "build"]);
        let checks = results(&[
            ("build", Some(true)),
            ("test", Some(true)),
            ("build", Some(true)),
        ]);

        assert_eq!(
            verdict(Some(true), Some(true), &checks, &required),
            "blocked"
        );
        assert_eq!(verdict(Some(false), Some(true), &[], &required), "blocked");
    }

    #[test]
    fn blocked_when_merge_is_unknown() {
        let required = names(&["build"]);

        assert_eq!(verdict(None, Some(true), &[], &required), "blocked");

        for result in [None, Some(false), Some(true)] {
            let checks = results(&[("build", result)]);
            assert_eq!(verdict(None, Some(true), &checks, &required), "blocked");
        }
    }

    #[test]
    fn conflict_when_merge_fails_without_checks() {
        let required = names(&["build", "test"]);

        assert_eq!(verdict(Some(false), Some(true), &[], &required), "conflict");
    }

    #[test]
    fn blocked_when_conflict_has_any_checks() {
        let required = names(&["build"]);

        for result in [None, Some(false), Some(true)] {
            let checks = results(&[("build", result)]);
            assert_eq!(
                verdict(Some(false), Some(true), &checks, &required),
                "blocked"
            );
        }

        let unexpected = results(&[("unknown", Some(false))]);
        assert_eq!(
            verdict(Some(false), Some(true), &unexpected, &required),
            "blocked"
        );
    }

    #[test]
    fn blocked_when_checks_are_missing() {
        let required = names(&["build", "test"]);

        assert_eq!(verdict(Some(true), Some(true), &[], &required), "blocked");

        for result in [None, Some(false), Some(true)] {
            let checks = results(&[("build", result)]);
            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                "blocked"
            );
        }
    }

    #[test]
    fn blocked_when_checks_contain_extra_names() {
        let required = names(&["build", "test"]);
        let checks = results(&[
            ("build", Some(true)),
            ("test", Some(true)),
            ("extra", Some(true)),
        ]);

        assert_eq!(
            verdict(Some(true), Some(true), &checks, &required),
            "blocked"
        );
    }

    #[test]
    fn blocked_when_check_name_replaces_required_name() {
        let required = names(&["build", "test"]);

        for unexpected in ["unknown", "", " ", "TEST", "test "] {
            let checks = results(&[("build", Some(false)), (unexpected, Some(true))]);
            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                "blocked"
            );
        }
    }

    #[test]
    fn blocked_when_checks_contain_duplicates() {
        let required = names(&["build", "test"]);
        let duplicate = results(&[("build", Some(false)), ("build", Some(true))]);
        let extra_duplicate = results(&[
            ("build", Some(true)),
            ("test", Some(true)),
            ("build", Some(true)),
        ]);

        for checks in [duplicate, extra_duplicate] {
            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                "blocked"
            );
        }
    }

    #[test]
    fn blocked_when_any_check_is_unresolved() {
        let required = names(&["build", "test"]);

        for other in [None, Some(false), Some(true)] {
            let first = results(&[("build", None), ("test", other)]);
            let last = results(&[("build", other), ("test", None)]);

            for checks in [first, last] {
                assert_eq!(
                    verdict(Some(true), Some(true), &checks, &required),
                    "blocked"
                );
            }
        }
    }

    #[test]
    fn regression_when_any_resolved_check_fails() {
        let required = names(&["build", "test"]);

        for (build, test) in [(false, true), (true, false), (false, false)] {
            let checks = results(&[("build", Some(build)), ("test", Some(test))]);

            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                "regression"
            );
        }
    }

    #[test]
    fn passed_when_all_required_checks_pass() {
        let required = names(&["build", "test", "smoke"]);
        let checks = results(&[
            ("build", Some(true)),
            ("test", Some(true)),
            ("smoke", Some(true)),
        ]);

        assert_eq!(
            verdict(Some(true), Some(true), &checks, &required),
            "passed"
        );
    }

    #[test]
    fn check_order_does_not_change_verdict() {
        let required = names(&["build", "test", "smoke"]);

        for (result, expected) in [
            (Some(true), "passed"),
            (Some(false), "regression"),
            (None, "blocked"),
        ] {
            let checks = results(&[
                ("smoke", Some(true)),
                ("test", result),
                ("build", Some(true)),
            ]);

            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                expected
            );
        }
    }

    #[test]
    fn single_required_check_supports_all_result_states() {
        let required = names(&["smoke"]);

        for (result, expected) in [
            (Some(true), "passed"),
            (Some(false), "regression"),
            (None, "blocked"),
        ] {
            let checks = results(&[("smoke", result)]);
            assert_eq!(
                verdict(Some(true), Some(true), &checks, &required),
                expected
            );
        }
    }

    #[test]
    fn unicode_names_match_exactly() {
        let required = names(&["编译", "冒烟测试"]);
        let checks = results(&[("冒烟测试", Some(true)), ("编译", Some(true))]);

        assert_eq!(
            verdict(Some(true), Some(true), &checks, &required),
            "passed"
        );
    }
}
