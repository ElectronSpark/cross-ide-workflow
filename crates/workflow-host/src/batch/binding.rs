pub fn bound(base: &str, tip: Option<&str>, first: Option<&str>, last: Option<&str>) -> bool {
    !base.is_empty() && first == Some(base) && tip.is_some_and(|t| !t.is_empty() && last == Some(t))
}

#[cfg(test)]
mod tests {
    use super::bound;

    #[test]
    fn accepts_bound_observations() {
        assert!(bound("base", Some("tip"), Some("base"), Some("tip")));
    }

    #[test]
    fn rejects_first_observation_replaced_with_tip() {
        assert!(!bound("base", Some("tip"), Some("tip"), Some("tip")));
    }

    #[test]
    fn rejects_missing_evidence() {
        assert!(!bound("base", Some("tip"), None, Some("tip")));
        assert!(!bound("base", Some("tip"), Some("base"), None));
        assert!(!bound("base", Some("tip"), None, None));
        assert!(!bound("base", None, Some("base"), None));
        assert!(!bound("base", None, Some("base"), Some("tip")));
    }

    #[test]
    fn rejects_empty_commits() {
        assert!(!bound("", Some("tip"), Some(""), Some("tip")));
        assert!(!bound("base", Some(""), Some("base"), Some("")));
    }

    #[test]
    fn rejects_mismatched_last_observation() {
        assert!(!bound("base", Some("tip"), Some("base"), Some("base")));
    }

    #[test]
    fn accepts_all_excluded() {
        assert!(bound("base", Some("base"), Some("base"), Some("base")));
    }
}
