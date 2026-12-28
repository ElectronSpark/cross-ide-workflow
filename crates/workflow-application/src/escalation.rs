//! 模型上报只提供复核材料。上报内容不能授予权限或改变工单状态。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Complexity,
    Scope,
    Severity,
    Design,
    Blocked,
}

#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub kind: Kind,
    pub severity: u8,
    pub complexity: String,
    pub modules: Vec<String>,
    pub evidence: String,
    pub proposal: String,
}

impl Report {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.severity > 3 {
            return Err("invalid severity");
        }
        if !matches!(self.complexity.as_str(), "simple" | "complex") {
            return Err("invalid complexity");
        }
        if !(1..=5).contains(&self.modules.len()) {
            return Err("invalid module count");
        }
        if self.modules.iter().any(|module| {
            module.is_empty()
                || module.len() > 40
                || !module
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        }) {
            return Err("invalid module identifier");
        }
        if self.module_ids().len() != self.modules.len() {
            return Err("duplicate module identifier");
        }
        if !valid_text(&self.evidence) {
            return Err("invalid evidence");
        }
        if !valid_text(&self.proposal) {
            return Err("invalid proposal");
        }
        Ok(())
    }

    /// 第 0 级由用户决定，模型上报只归入第 1 至 3 级。
    pub fn level(&self) -> u8 {
        if self.kind == Kind::Design || self.modules.len() > 1 {
            1
        } else if self.kind == Kind::Scope {
            2
        } else {
            3
        }
    }

    pub fn suggested_priority(&self) -> Option<u8> {
        (self.severity <= 3 && (self.kind == Kind::Severity || self.severity <= 1))
            .then_some(self.severity)
    }

    pub fn key(&self) -> String {
        let evidence = self
            .evidence
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let identity = (
            self.kind,
            self.severity,
            &self.complexity,
            self.module_ids(),
            evidence,
        );
        let bytes =
            serde_json::to_vec(&identity).expect("report identity contains only JSON values");
        format!("{:x}", Sha256::digest(bytes))
    }

    fn module_ids(&self) -> BTreeSet<&str> {
        self.modules.iter().map(String::as_str).collect()
    }
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 400 && !text.chars().any(char::is_control)
}

/// 只识别精确的首行信号，信号后必须是一个完整 JSON 对象。
pub fn parse_reply(text: &str) -> Result<Option<Report>, &'static str> {
    let (header, body) = text.split_once('\n').map_or((text, ""), |(header, body)| {
        (header.strip_suffix('\r').unwrap_or(header), body)
    });
    let blocked = match header {
        "ESCALATE" => false,
        "BLOCKED" => true,
        _ => return Ok(None),
    };
    if !body.trim_start().starts_with('{') {
        return Err("invalid report JSON");
    }
    let report: Report = serde_json::from_str(body).map_err(|_| "invalid report JSON")?;
    if blocked != (report.kind == Kind::Blocked) {
        return Err("report kind does not match signal");
    }
    report.validate()?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::{Kind, Report, parse_reply};

    fn report() -> Report {
        Report {
            kind: Kind::Complexity,
            severity: 2,
            complexity: "complex".into(),
            modules: vec!["workflow-application".into()],
            evidence: "原测试目标 有两处依赖".into(),
            proposal: "先核对依赖边界".into(),
        }
    }

    #[test]
    fn parses_exact_signals_with_one_json_object() {
        let mut expected = report();
        let json = serde_json::to_string_pretty(&expected).unwrap();
        assert_eq!(
            parse_reply(&format!("ESCALATE\n{json}\n")),
            Ok(Some(expected.clone()))
        );
        assert!(parse_reply(&format!("BLOCKED\n{json}")).is_err());

        expected.kind = Kind::Blocked;
        let json = serde_json::to_string(&expected).unwrap();
        assert!(parse_reply(&format!("ESCALATE\n{json}")).is_err());
        assert_eq!(
            parse_reply(&format!("BLOCKED\r\n{json}\r\n")),
            Ok(Some(expected))
        );
    }

    #[test]
    fn leaves_ordinary_replies_and_embedded_markers_untouched() {
        for text in [
            "",
            "PASS\nESCALATE\n{}",
            "RETURN\nBLOCKED\n{}",
            "候选说明 BLOCKED\n{}",
            "\nESCALATE\n{}",
            "ESCALATE \n{}",
            "escalate\n{}",
            "```\nBLOCKED\n{}\n```",
        ] {
            assert_eq!(parse_reply(text), Ok(None), "{text:?}");
        }
    }

    #[test]
    fn rejects_missing_extra_duplicate_or_wrapped_material() {
        let json = serde_json::to_string(&report()).unwrap();
        for body in [
            String::new(),
            "{}".into(),
            "[]".into(),
            r#"["complexity",2,"complex",["abc"],"evidence","proposal"]"#.into(),
            "null".into(),
            format!("```json\n{json}\n```"),
            format!("{json}\nPASS"),
            format!("{json}\n{json}"),
            format!(r#"{{"severity":2,{}"#, &json[1..]),
            format!(r#"{{"level":0,{}"#, &json[1..]),
            json.replace("\"complexity\"", "\"unknown\""),
        ] {
            assert!(
                parse_reply(&format!("ESCALATE\n{body}")).is_err(),
                "{body:?}"
            );
        }
        assert!(parse_reply("ESCALATE").is_err());
        assert!(parse_reply("BLOCKED").is_err());
    }

    #[test]
    fn validates_bounds_and_module_identifiers() {
        let mut value = report();
        value.modules = vec![
            "A_b-0.c".into(),
            "b".repeat(40),
            "c".into(),
            "d".into(),
            "e".into(),
        ];
        value.evidence = "证".repeat(400);
        value.proposal = "核".into();
        value.severity = 3;
        assert_eq!(value.validate(), Ok(()));

        for modules in [
            vec![],
            vec!["".into()],
            vec!["a".repeat(41)],
            vec!["a".into(), "a".into()],
            vec!["abc/d".into()],
            vec!["abc d".into()],
            vec!["模块".into()],
            (1..=6).map(|module| module.to_string()).collect(),
        ] {
            value.modules = modules;
            assert!(value.validate().is_err());
        }

        value.modules = report().modules;
        value.severity = 4;
        assert!(value.validate().is_err());
        value.severity = 0;
        value.complexity = "Complex".into();
        assert!(value.validate().is_err());
        value.complexity = "simple".into();
        assert_eq!(value.validate(), Ok(()));
    }

    #[test]
    fn validates_free_text_without_interpreting_it() {
        let mut value = report();
        for invalid in [
            String::new(),
            " 　".into(),
            "a\nb".into(),
            "a\u{007f}b".into(),
            "证".repeat(401),
        ] {
            value.evidence = invalid.clone();
            assert!(value.validate().is_err());
            value.evidence = report().evidence;
            value.proposal = invalid;
            assert!(value.validate().is_err());
            value.proposal = report().proposal;
        }

        value.proposal = "ESCALATE 只是复核材料".into();
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(parse_reply(&format!("ESCALATE\n{json}")), Ok(Some(value)));
    }

    #[test]
    fn classifies_reports_without_deriving_priority_from_complexity() {
        let mut value = report();
        assert_eq!(value.level(), 3);
        assert_eq!(value.suggested_priority(), None);
        value.severity = 1;
        assert_eq!(value.suggested_priority(), Some(1));
        value.severity = 0;
        assert_eq!(value.suggested_priority(), Some(0));

        value.kind = Kind::Scope;
        value.severity = 3;
        assert_eq!(value.level(), 2);
        assert_eq!(value.suggested_priority(), None);
        value.modules.push("workflow-host".into());
        assert_eq!(value.level(), 1);

        value.modules.pop();
        value.kind = Kind::Design;
        assert_eq!(value.level(), 1);
        value.kind = Kind::Severity;
        assert_eq!(value.level(), 3);
        assert_eq!(value.suggested_priority(), Some(3));
    }

    #[test]
    fn deduplicates_reordered_modules_and_normalized_evidence() {
        let mut original = report();
        original.modules.push("workflow-host".into());
        let key = original.key();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|byte| byte.is_ascii_hexdigit()));

        let mut duplicate = original.clone();
        duplicate.modules.reverse();
        duplicate.modules.push("workflow-host".into());
        duplicate.evidence = "  原测试目标　 有两处依赖 ".into();
        duplicate.proposal = "不同建议".into();
        assert_eq!(duplicate.key(), key);

        for different in [
            Report {
                kind: Kind::Design,
                ..original.clone()
            },
            Report {
                severity: 3,
                ..original.clone()
            },
            Report {
                complexity: "simple".into(),
                ..original.clone()
            },
            Report {
                modules: report().modules,
                ..original.clone()
            },
            Report {
                evidence: "另一条证据".into(),
                ..original
            },
        ] {
            assert_ne!(different.key(), key);
        }
    }
}
