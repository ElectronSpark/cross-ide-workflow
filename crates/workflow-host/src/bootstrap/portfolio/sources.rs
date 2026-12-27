//! Join registered roadmap sources to the visible catalog. Never rewrite either original.
use super::*;

fn source_match(source: &str, canonical: &str) -> bool {
    let Some(code) = source.strip_prefix("roadmap/") else {
        return false;
    };

    code.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && code.eq_ignore_ascii_case(canonical)
}

// Only read the two original identifiers. Versions, titles, and claims about a
// source in a brief are not evidence for a link. Keep all candidates for selection.
#[derive(Deserialize)]
struct Sources {
    records: Vec<Source>,
}

#[derive(Deserialize)]
struct Source {
    id: u64,
    source: String,
}

pub(super) fn index(tx: &dyn Tx, rows: &mut [Value]) -> Result<(), Error> {
    let sources = tx
        .get("office", "designs")?
        .map(|raw| serde_json::from_slice::<Sources>(&raw).map_err(|_| Error::InvalidData))
        .transpose()?;
    let records = sources.as_ref().map_or(&[][..], |s| s.records.as_slice());
    for row in rows {
        let code = row["id"].as_str().ok_or(Error::InvalidData)?;
        let ids: Vec<_> = records
            .iter()
            .filter(|r| source_match(&r.source, code))
            .map(|r| r.id)
            .collect();
        row["source_ids"] = json!(ids);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registered_roadmap_codes_fold_ascii_case() {
        assert!(source_match("roadmap/S7d", "S7D"));
        assert!(source_match("roadmap/S7D", "s7d"));
        assert!(source_match("roadmap/Ag-config_01", "AG-CONFIG_01"));
        for source in [
            "ROADMAP/S7d",
            "other/S7D",
            "roadmap/Ｓ7D",
            "roadmap/S7D ",
            "roadmap/S7D/other",
            "S7d",
            "roadmap/S7D2",
            "roadmap/S7.D",
        ] {
            assert!(!source_match(source, "S7D"));
        }
        for code in ["", "7d", "_7D", "SS.1", "S78A\u{0}"] {
            assert!(!source_match(&format!("roadmap/{code}"), code));
        }
    }

    #[test]
    fn ambiguous_history_keeps_every_original_and_has_no_write_effect() {
        let ledger = workflow_store::MemoryLedger::default();
        ledger
            .transact(|tx| {
                let raw = serde_json::to_vec(&json!({"records":[
                    {"id":7,"source":"roadmap/s7D","title":"identical"},
                    {"id":8,"source":"roadmap/S7D","title":"identical"},
                    {"id":9,"source":"other/S7D","title":"identical"}
                ]}))
                .unwrap();
                tx.put("office", "designs", raw.clone())?;
                let mut rows = [
                    json!({"id":"S7D"}),
                    json!({"id":"s7d"}),
                    json!({"id":"S78A"}),
                ];
                index(tx, &mut rows)?;
                assert_eq!(rows[0], json!({"id":"S7D","source_ids":[7,8]}));
                assert_eq!(rows[1], json!({"id":"s7d","source_ids":[7,8]}));
                assert_eq!(rows[2]["source_ids"], json!([]));
                assert_eq!(tx.get("office", "designs")?, Some(raw));
                assert!(tx.get("office", "plan_links")?.is_none());
                Ok(())
            })
            .unwrap();
    }
}
