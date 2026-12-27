//! Reports are rendered only from the caller's freshly projected, complete result.
use super::*;

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    filter::sensitive(text)
        || ["refresh_token", "password:", "-----begin "]
            .iter()
            .any(|s| lower.contains(s))
}

pub(super) fn private_marker(value: &Value) -> bool {
    match value {
        Value::String(s) => sensitive(s),
        Value::Array(a) => a.iter().any(private_marker),
        Value::Object(o) => o.values().any(private_marker),
        _ => false,
    }
}

fn csv_field(input: &str) -> String {
    let trimmed = input.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
    let protect =
        trimmed.starts_with(['=', '+', '-', '@']) || input.starts_with(['\t', '\r', '\n']);
    let mut output = String::with_capacity(input.len() + 3);
    output.push('"');
    if protect {
        output.push('\'');
    }
    for c in input.chars() {
        if c == '"' {
            output.push('"');
        }
        output.push(c);
    }
    output.push('"');
    output
}

fn cell(value: &Value) -> R<String> {
    match value {
        Value::Null => Ok(csv_field("")),
        Value::String(s) => Ok(csv_field(s)),
        Value::Bool(_) | Value::Number(_) => Ok(csv_field(&value.to_string())),
        _ => Err("列中含有未支持的结构，无法导出".into()),
    }
}

fn csv(metadata: &Value, columns: &[Value], rows: &[Value]) -> R<String> {
    // The single metadata cell also describes an empty report.
    let mut output = cell(&json!(metadata.to_string()))?;
    output.push_str("\r\n");
    let header = columns.iter().map(cell).collect::<R<Vec<_>>>()?;
    output.push_str(&header.join(","));
    output.push_str("\r\n");
    for row in rows {
        let line = columns
            .iter()
            .map(|c| cell(&row[c.as_str().ok_or("列名无效")?]))
            .collect::<R<Vec<_>>>()?;
        output.push_str(&line.join(","));
        output.push_str("\r\n");
    }
    Ok(output)
}

pub(super) fn render(
    format: &str,
    spec: &Value,
    page: &Value,
    view: Option<(u64, u64)>,
) -> R<Value> {
    let columns = page["columns"].as_array().ok_or("无法核对结果列")?;
    let source = page["rows"].as_array().ok_or("无法核对结果行")?;
    if columns.first() != Some(&json!("id"))
        || page["total"] != source.len()
        || !page["next"].is_null()
        || page["kind"] != spec["kind"]
        || !page["version"].is_u64()
        || !page["watermark"].is_string()
        || private_marker(spec)
    {
        return Err("结果不完整或含有敏感条件，请重新查询".into());
    }
    let mut ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(source.len());
    for row in source {
        let id = &row["id"];
        if !(id.as_u64().is_some_and(|n| n > 0)
            || id
                .as_str()
                .is_some_and(|v| !v.trim().is_empty() && !sensitive(v)))
        {
            return Err("缺少可核对的原号".into());
        }
        if !ids.insert(id.to_string()) {
            return Err("原号不唯一，请重新查询".into());
        }
        let mut record = json!({});
        for column in columns {
            let name = column.as_str().ok_or("列名无效")?;
            let value = row
                .get(name)
                .filter(|v| !v.is_array() && !v.is_object())
                .ok_or("结果列缺失")?;
            record[name] = if private_marker(value) {
                json!("已遮蔽")
            } else {
                value.clone()
            };
        }
        rows.push(record);
    }
    let mut metadata = json!({"schema":1,"project":page["project"],"kind":page["kind"],
        "view":view.map(|(id,version)|json!({"id":id,"version":version})),
        "version":page["version"],"watermark":page["watermark"],"query":spec,
        "columns":columns,"total":rows.len()});
    let content = match format {
        "json" => {
            metadata["rows"] = Value::Array(rows);
            metadata.to_string()
        }
        "csv" => csv(&metadata, columns, &rows)?,
        _ => return Err("请选择 JSON 或 CSV".into()),
    };
    Ok(
        json!({"format":format,"content":content,"total":page["total"],"columns":columns,
        "version":page["version"],"watermark":page["watermark"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formulas_are_inert_even_after_invisible_prefixes() {
        for prefix in [
            "=",
            "+",
            "-",
            "@",
            "\tA",
            "\rA",
            "\nA",
            " \u{3000}=",
            " \u{7}@",
        ] {
            let input = format!("{prefix}x,\"y\"\nnext");
            assert_eq!(
                cell(&json!(input)).unwrap(),
                format!("\"'{prefix}x,\"\"y\"\"\nnext\"")
            );
        }
        assert_eq!(
            cell(&json!("hello,\"world\"")).unwrap(),
            "\"hello,\"\"world\"\"\""
        );
        assert_eq!(cell(&json!(-3)).unwrap(), "\"'-3\"");
    }

    #[test]
    fn reports_keep_only_named_columns_and_never_publish_credentials_or_cursors() {
        let spec = json!({"schema":1,"kind":"job"});
        let mut page = json!({"version":3,"watermark":"w","kind":"job","columns":["id","title"],
            "total":1,"rows":[{"id":7,"title":"X-Workflow-Seat: private","detail":"invisible"}],
            "next":null,"fields":["invisible"]});
        for format in ["csv", "json"] {
            let result = render(format, &spec, &page, None).unwrap();
            let content = result["content"].as_str().unwrap();
            assert!(!content.contains("private") && !content.contains("invisible"));
            assert!(content.contains("已遮蔽"));
        }
        page["next"] = json!("stale");
        assert!(render("json", &spec, &page, None).is_err());
        page["next"] = Value::Null;
        page["total"] = json!(2);
        assert!(render("csv", &spec, &page, None).is_err());
    }
}
