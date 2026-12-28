// checks/rolling_overlap.rs
use std::env;
use std::ffi::OsStr;
use std::process::ExitCode;

fn parse_millis(arg: &OsStr) -> Result<u64, ()> {
    let text = arg.to_str().ok_or(())?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    text.parse::<u64>().map_err(|_| ())
}

fn calculate(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<u64, ()> {
    let mut args = args.into_iter();
    let mut values = [0; 4];
    for value in &mut values {
        let arg = args.next().ok_or(())?;
        *value = parse_millis(arg.as_ref())?;
    }
    if args.next().is_some() {
        return Err(());
    }

    let [verification_start, verification_end, production_start, production_end] = values;
    if verification_start >= verification_end || production_start >= production_end {
        return Err(());
    }

    let start = verification_start.max(production_start);
    let end = verification_end.min(production_end);
    Ok(end.saturating_sub(start))
}

fn main() -> ExitCode {
    match calculate(env::args_os().skip(1)) {
        Ok(overlap) => {
            println!("{overlap}");
            ExitCode::from(if overlap == 0 { 1 } else { 0 })
        }
        Err(()) => ExitCode::from(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containment() {
        assert_eq!(calculate(["10", "100", "20", "80"]), Ok(60));
        assert_eq!(calculate(["20", "80", "10", "100"]), Ok(60));
    }

    #[test]
    fn partial_overlap() {
        assert_eq!(calculate(["10", "50", "40", "90"]), Ok(10));
        assert_eq!(calculate(["40", "90", "10", "50"]), Ok(10));
    }

    #[test]
    fn touching_and_disjoint_intervals() {
        assert_eq!(calculate(["10", "40", "40", "80"]), Ok(0));
        assert_eq!(calculate(["40", "80", "10", "40"]), Ok(0));
        assert_eq!(calculate(["10", "20", "30", "40"]), Ok(0));
        assert_eq!(calculate(["30", "40", "10", "20"]), Ok(0));
    }

    #[test]
    fn rejects_reversed_and_empty_intervals() {
        assert_eq!(calculate(["10", "5", "1", "2"]), Err(()));
        assert_eq!(calculate(["1", "2", "10", "5"]), Err(()));
        assert_eq!(calculate(["1", "1", "0", "2"]), Err(()));
        assert_eq!(calculate(["0", "2", "1", "1"]), Err(()));
    }

    #[test]
    fn rejects_wrong_argument_counts() {
        assert_eq!(calculate(["0", "1", "0"]), Err(()));
        assert_eq!(calculate(["0", "1", "0", "1", "2"]), Err(()));
    }

    #[test]
    fn accepts_leading_zeroes() {
        assert_eq!(calculate(["00", "1", "0", "1"]), Ok(1));
        assert_eq!(calculate(["00", "01", "000", "001"]), Ok(1));
    }

    #[test]
    fn rejects_invalid_decimal_and_overflow() {
        for invalid in ["", "+1", "-1", " 1", "1 ", "12a", "１", "18446744073709551616"] {
            assert_eq!(calculate(["0", invalid, "0", "1"]), Err(()), "{invalid:?}");
        }
    }

    #[test]
    fn extreme_endpoints() {
        let max = "18446744073709551615";
        let below_max = "18446744073709551614";
        assert_eq!(calculate(["0", max, "0", max]), Ok(u64::MAX));
        assert_eq!(calculate(["0", max, "1", below_max]), Ok(u64::MAX - 2));
    }
}
