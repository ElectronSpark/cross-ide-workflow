pub fn classify(expected: usize, matched: usize, conflicts: usize, excluded: bool) -> &'static str {
    if conflicts > 0 || matched > expected {
        "conflict"
    } else if excluded {
        "excluded"
    } else if expected == 0 {
        "unplanned"
    } else if matched < expected {
        "missing"
    } else {
        "matched"
    }
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn conflict_when_conflicts_positive() {
        assert_eq!(classify(3, 3, 1, false), "conflict");
    }

    #[test]
    fn conflict_when_matched_exceeds_expected() {
        assert_eq!(classify(3, 4, 0, false), "conflict");
    }

    #[test]
    fn excluded_takes_precedence_over_missing() {
        assert_eq!(classify(3, 2, 0, true), "excluded");
    }

    #[test]
    fn excluded_takes_precedence_over_matched() {
        assert_eq!(classify(3, 3, 0, true), "excluded");
    }

    #[test]
    fn unplanned_when_no_expected_items() {
        assert_eq!(classify(0, 0, 0, false), "unplanned");
    }

    #[test]
    fn missing_when_not_all_matched() {
        assert_eq!(classify(3, 2, 0, false), "missing");
    }

    #[test]
    fn matched_when_all_matched() {
        assert_eq!(classify(3, 3, 0, false), "matched");
    }

    #[test]
    fn conflict_outranks_excluded() {
        assert_eq!(classify(3, 3, 1, true), "conflict");
    }
}
