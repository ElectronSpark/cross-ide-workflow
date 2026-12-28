// checks/rolling_coverage.rs
use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

fn parse_ids(csv: &str, allow_empty: bool) -> Option<Vec<&str>> {
    if csv.is_empty() && allow_empty {
        return Some(Vec::new());
    }

    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for id in csv.split(',') {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || !seen.insert(id)
        {
            return None;
        }
        ids.push(id);
    }

    Some(ids)
}

fn missing_ids(args: &[OsString]) -> Option<Vec<&str>> {
    let [required_csv, receipt_csv] = args else {
        return None;
    };

    let required = parse_ids(required_csv.to_str()?, false)?;
    let receipts = parse_ids(receipt_csv.to_str()?, true)?;
    let required_set: HashSet<&str> = required.iter().copied().collect();
    let receipt_set: HashSet<&str> = receipts.into_iter().collect();

    if !receipt_set.is_subset(&required_set) {
        return None;
    }

    Some(
        required
            .into_iter()
            .filter(|id| !receipt_set.contains(id))
            .collect(),
    )
}

fn run(args: &[OsString]) -> (u8, Option<String>) {
    match missing_ids(args) {
        Some(missing) if missing.is_empty() => (0, Some("PASS".to_owned())),
        Some(missing) => (1, Some(missing.join(","))),
        None => (2, None),
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let (code, output) = run(&args);
    if let Some(output) = output {
        println!("{output}");
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(args: &[&str], expected_code: u8, expected_output: Option<&str>) {
        let args: Vec<OsString> = args.iter().copied().map(OsString::from).collect();
        let (code, output) = run(&args);
        assert_eq!((code, output.as_deref()), (expected_code, expected_output));
    }

    #[test]
    fn complete_coverage_accepts_reordered_receipts_and_valid_ids() {
        check(&["A-b_1,A,a,-,_", "_,a,-,A,A-b_1"], 0, Some("PASS"));
    }

    #[test]
    fn missing_ids_keep_required_order() {
        check(&["z,b,a", "b"], 1, Some("z,a"));
        check(&["b,a", ""], 1, Some("b,a"));
    }

    #[test]
    fn pass_id_has_distinct_status_for_missing_and_complete_coverage() {
        check(&["PASS", ""], 1, Some("PASS"));
        check(&["PASS", "PASS"], 0, Some("PASS"));
    }

    #[test]
    fn wrong_argument_count_exits_two() {
        check(&[], 2, None);
        check(&["a"], 2, None);
        check(&["a", "a", "extra"], 2, None);
    }

    #[test]
    fn empty_required_list_exits_two() {
        check(&["", ""], 2, None);
    }

    #[test]
    fn empty_elements_in_either_list_exit_two() {
        for csv in [",a", "a,", "a,,b", ","] {
            check(&[csv, ""], 2, None);
            check(&["a,b", csv], 2, None);
        }
    }

    #[test]
    fn duplicate_ids_in_either_list_exit_two() {
        check(&["a,b,a", ""], 2, None);
        check(&["a,b", "a,b,a"], 2, None);
    }

    #[test]
    fn illegal_ids_in_either_list_exit_two() {
        for id in ["a b", "a.b", "é"] {
            check(&[id, ""], 2, None);
            check(&["a", id], 2, None);
        }
    }

    #[test]
    fn unknown_receipts_exit_two_with_or_without_required_coverage() {
        check(&["a", "a,b,c"], 2, None);
        check(&["a,b", "x"], 2, None);
        check(&["a", "A"], 2, None);
    }
}
