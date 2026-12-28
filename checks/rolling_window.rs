use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

struct Sample {
    operation: u64,
    running: bool,
    request_ms: u64,
    response_ms: u64,
    version: u64,
}

fn parse_decimal(value: &OsString) -> Option<u64> {
    let text = value.to_str()?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

impl Sample {
    fn parse(args: &[OsString]) -> Option<Self> {
        let [operation, status, request_ms, response_ms, version] = args else {
            return None;
        };

        let operation = parse_decimal(operation)?;
        if operation == 0 {
            return None;
        }

        let running = match status.to_str()? {
            "running" => true,
            "queued" | "done" | "unknown" => false,
            _ => return None,
        };

        Some(Self {
            operation,
            running,
            request_ms: parse_decimal(request_ms)?,
            response_ms: parse_decimal(response_ms)?,
            version: parse_decimal(version)?,
        })
    }
}

fn evaluate(args: &[OsString]) -> (u8, String) {
    if args.len() != 10 {
        return (2, "INVALID".into());
    }
    let (first, second) = args.split_at(5);
    let (Some(first), Some(second)) = (Sample::parse(first), Sample::parse(second)) else {
        return (2, "INVALID".into());
    };

    if first.operation != second.operation {
        return (1, "CHANGED".into());
    }
    if !first.running || !second.running {
        return (1, "INACTIVE".into());
    }
    if first.request_ms > first.response_ms
        || second.request_ms > second.response_ms
        || first.response_ms > second.request_ms
        || first.version > second.version
    {
        return (1, "ORDER".into());
    }
    if first.response_ms == second.request_ms {
        return (1, "EMPTY".into());
    }

    (0, format!("{} {}", first.response_ms, second.request_ms))
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let (code, output) = evaluate(&args);
    println!("{output}");
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: [&str; 10] = ["7", "running", "1", "4", "9", "7", "running", "8", "10", "9"];

    fn check(args: &[&str], code: u8, output: &str) {
        let args: Vec<OsString> = args.iter().copied().map(OsString::from).collect();
        assert_eq!(evaluate(&args), (code, output.to_owned()));
    }

    fn check_changes(changes: &[(usize, &str)], code: u8, output: &str) {
        let mut args = BASE;
        for &(index, value) in changes {
            args[index] = value;
        }
        check(&args, code, output);
    }

    #[test]
    fn returns_inner_interval() {
        check(&BASE, 0, "4 8");
        check_changes(&[(2, "0"), (3, "0"), (4, "0"), (9, "0")], 0, "0 8");
    }

    #[test]
    fn accepts_leading_zeroes_and_compares_numerically() {
        check_changes(&[(0, "007"), (3, "0004"), (7, "008"), (9, "09")], 0, "4 8");
    }

    #[test]
    fn rejects_missing_and_extra_arguments() {
        check(&BASE[..9], 2, "INVALID");
        let mut extra = BASE.to_vec();
        extra.push("0");
        check(&extra, 2, "INVALID");
    }

    #[test]
    fn rejects_invalid_values() {
        for value in ["", "+7", "-7", " 7", "7 ", "7.0", "７"] {
            check_changes(&[(0, value)], 2, "INVALID");
        }
        check_changes(&[(0, "000")], 2, "INVALID");
        check_changes(&[(5, "0")], 2, "INVALID");
        check_changes(&[(1, "Running")], 2, "INVALID");
        check_changes(&[(6, "")], 2, "INVALID");
    }

    #[test]
    fn rejects_overflow_in_each_numeric_field() {
        for index in [0, 2, 3, 4, 5, 7, 8, 9] {
            check_changes(&[(index, "18446744073709551616")], 2, "INVALID");
        }
    }

    #[test]
    fn reports_changed_operation() {
        check_changes(&[(5, "8")], 1, "CHANGED");
    }

    #[test]
    fn reports_each_inactive_status_in_either_sample() {
        for index in [1, 6] {
            for status in ["queued", "done", "unknown"] {
                check_changes(&[(index, status)], 1, "INACTIVE");
            }
        }
    }

    #[test]
    fn reports_each_order_violation() {
        check_changes(&[(2, "5")], 1, "ORDER");
        check_changes(&[(8, "7")], 1, "ORDER");
        check_changes(&[(7, "3")], 1, "ORDER");
        check_changes(&[(9, "8")], 1, "ORDER");
    }

    #[test]
    fn reports_touching_samples_as_empty() {
        check_changes(&[(7, "4")], 1, "EMPTY");
    }

    #[test]
    fn accepts_maximum_values() {
        let max = "18446744073709551615";
        let before_max = "18446744073709551614";
        check(
            &[max, "running", before_max, before_max, max, max, "running", max, max, max],
            0,
            "18446744073709551614 18446744073709551615",
        );
        check(
            &[max, "running", max, max, max, max, "running", max, max, max],
            1,
            "EMPTY",
        );
    }

    #[test]
    fn applies_decision_precedence() {
        check_changes(&[(5, "8"), (6, "done"), (8, "+10")], 2, "INVALID");
        check_changes(&[(5, "8"), (6, "done"), (2, "5")], 1, "CHANGED");
        check_changes(&[(6, "done"), (2, "5"), (7, "4")], 1, "INACTIVE");
        check_changes(&[(7, "4"), (9, "8")], 1, "ORDER");
    }
}
