use std::collections::{HashMap, HashSet};

fn valid_object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && id.bytes().any(|b| b != b'0')
}

pub fn validate_links(rows: &[(u64, u64, String, String)], base: &str) -> Result<(), &'static str> {
    if !(1..=16).contains(&rows.len()) {
        return Err("invalid batch size");
    }
    if !valid_object_id(base) {
        return Err("invalid base object id");
    }

    let mut links = HashSet::with_capacity(rows.len());
    let mut pr_heads = HashMap::with_capacity(rows.len());
    let mut head_prs = HashMap::with_capacity(rows.len());

    for (ticket, pr, row_base, head) in rows {
        if *ticket == 0 {
            return Err("invalid ticket number");
        }
        if *pr == 0 {
            return Err("invalid PR number");
        }
        if row_base.as_str() != base {
            return Err("base mismatch");
        }
        if head.len() != base.len() || !valid_object_id(head) {
            return Err("invalid head object id");
        }
        if head.as_str() == base {
            return Err("head equals base");
        }
        if !links.insert((*ticket, *pr)) {
            return Err("duplicate link");
        }

        let head = head.as_str();

        if let Some(&previous_head) = pr_heads.get(pr)
            && previous_head != head
        {
            return Err("inconsistent PR head");
        }

        if let Some(&previous_pr) = head_prs.get(head)
            && previous_pr != *pr
        {
            return Err("head shared by different PRs");
        }

        pr_heads.insert(*pr, head);
        head_prs.insert(head, *pr);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_links;

    type Row = (u64, u64, String, String);

    fn row(ticket: u64, pr: u64, base: &str, head: &str) -> Row {
        (ticket, pr, base.to_owned(), head.to_owned())
    }

    #[test]
    fn accepts_single_link_for_both_object_formats() {
        for len in [40, 64] {
            let base = "a".repeat(len);
            let head = "b".repeat(len);
            let rows = [row(1, 1, &base, &head)];
            assert_eq!(validate_links(&rows, &base), Ok(()));
        }
    }

    #[test]
    fn accepts_many_to_many_links() {
        for len in [40, 64] {
            let base = "a".repeat(len);
            let first = "b".repeat(len);
            let second = "c".repeat(len);
            let rows = [
                row(1, 10, &base, &first),
                row(1, 20, &base, &second),
                row(2, 10, &base, &first),
                row(2, 20, &base, &second),
            ];
            assert_eq!(validate_links(&rows, &base), Ok(()));
        }
    }

    #[test]
    fn accepts_maximum_positive_numbers() {
        let base = "1".repeat(40);
        let head = "f".repeat(40);
        let rows = [row(u64::MAX, u64::MAX, &base, &head)];
        assert_eq!(validate_links(&rows, &base), Ok(()));
    }

    #[test]
    fn accepts_sixteen_links() {
        let base = "f".repeat(40);
        let rows: Vec<Row> = (1_u64..=16)
            .map(|n| row(n, n, &base, &format!("{n:040x}")))
            .collect();
        assert_eq!(validate_links(&rows, &base), Ok(()));
    }

    #[test]
    fn rejects_empty_batch() {
        let base = "a".repeat(40);
        assert!(validate_links(&[], &base).is_err());
    }

    #[test]
    fn rejects_seventeen_links() {
        let base = "f".repeat(64);
        let rows: Vec<Row> = (1_u64..=17)
            .map(|n| row(n, n, &base, &format!("{n:064x}")))
            .collect();
        assert!(validate_links(&rows, &base).is_err());
    }

    #[test]
    fn rejects_zero_ticket_or_pr() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        for (ticket, pr) in [(0, 1), (1, 0), (0, 0)] {
            let rows = [row(ticket, pr, &base, &head)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_nonadjacent_duplicate_link() {
        let base = "a".repeat(40);
        let first = "b".repeat(40);
        let second = "c".repeat(40);
        let rows = [
            row(1, 10, &base, &first),
            row(2, 20, &base, &second),
            row(1, 10, &base, &first),
        ];
        assert!(validate_links(&rows, &base).is_err());
    }

    #[test]
    fn rejects_inconsistent_heads_for_same_pr() {
        let base = "a".repeat(64);
        let first = "b".repeat(64);
        let second = "c".repeat(64);
        for ticket in [1, 2] {
            let rows = [row(1, 10, &base, &first), row(ticket, 10, &base, &second)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_shared_head_for_different_prs() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        for ticket in [1, 2] {
            let rows = [row(1, 10, &base, &head), row(ticket, 20, &base, &head)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_mismatched_row_base() {
        let base = "a".repeat(40);
        let other = "b".repeat(40);
        let rows = [
            row(1, 10, &base, &"c".repeat(40)),
            row(2, 20, &other, &"d".repeat(40)),
        ];
        assert!(validate_links(&rows, &base).is_err());
    }

    #[test]
    fn rejects_head_equal_to_base() {
        for len in [40, 64] {
            let base = "a".repeat(len);
            let rows = [row(1, 1, &base, &base)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_mixed_object_lengths() {
        for (base_len, head_len) in [(40, 64), (64, 40)] {
            let base = "a".repeat(base_len);
            let head = "b".repeat(head_len);
            let rows = [row(1, 1, &base, &head)];
            assert!(validate_links(&rows, &base).is_err());

            let other_base = "a".repeat(head_len);
            let valid_head = "b".repeat(base_len);
            let rows = [row(1, 1, &other_base, &valid_head)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_invalid_object_lengths() {
        let valid_base = "a".repeat(40);
        for len in [0, 1, 7, 39, 41, 63, 65, 128] {
            let base = "a".repeat(len);
            let head = "b".repeat(len);

            let rows = [row(1, 1, &base, &head)];
            assert!(validate_links(&rows, &base).is_err());

            let rows = [row(1, 1, &valid_base, &head)];
            assert!(validate_links(&rows, &valid_base).is_err());
        }
    }

    #[test]
    fn rejects_all_zero_object_ids() {
        for len in [40, 64] {
            let zero = "0".repeat(len);
            let base = "a".repeat(len);
            let head = "b".repeat(len);

            let rows = [row(1, 1, &zero, &head)];
            assert!(validate_links(&rows, &zero).is_err());

            let rows = [row(1, 1, &base, &zero)];
            assert!(validate_links(&rows, &base).is_err());

            let rows = [row(1, 1, &zero, &head)];
            assert!(validate_links(&rows, &base).is_err());
        }
    }

    #[test]
    fn rejects_non_lowercase_hex_object_ids() {
        for len in [40, 64] {
            let base = "a".repeat(len);
            let head = "b".repeat(len);
            for invalid in ["A", "F", "g", "G", "-", " ", "\n", "\0", "é", "中"] {
                let malformed = format!("{}{invalid}", "a".repeat(len - invalid.len()));
                assert_eq!(malformed.len(), len);

                let rows = [row(1, 1, &malformed, &head)];
                assert!(validate_links(&rows, &malformed).is_err());

                let rows = [row(1, 1, &base, &malformed)];
                assert!(validate_links(&rows, &base).is_err());

                let rows = [row(1, 1, &malformed, &head)];
                assert!(validate_links(&rows, &base).is_err());
            }
        }
    }

    #[test]
    fn accepts_leading_and_trailing_zeroes() {
        for len in [40, 64] {
            let base = format!("{}1", "0".repeat(len - 1));
            let head = format!("f{}", "0".repeat(len - 1));
            let rows = [row(1, 1, &base, &head)];
            assert_eq!(validate_links(&rows, &base), Ok(()));
        }
    }

    #[test]
    fn accepts_all_lowercase_hex_digits() {
        for len in [40, 64] {
            let base = "0123456789abcdef".repeat(4)[..len].to_owned();
            let head = "fedcba9876543210".repeat(4)[..len].to_owned();
            let rows = [row(1, 1, &base, &head)];
            assert_eq!(validate_links(&rows, &base), Ok(()));
        }
    }
}
