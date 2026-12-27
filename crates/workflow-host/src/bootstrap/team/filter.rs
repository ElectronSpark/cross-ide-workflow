//! A single read path for current, saved and related views.
use super::*;
use std::cmp::Ordering;
mod language;
mod projection;
mod strict;
use language::{Predicate, field};
pub(in crate::bootstrap) use projection::sensitive;
pub(in crate::bootstrap) use strict::strict;

#[derive(Serialize)]
struct Scope<'a> {
    actor: u64,
    epoch: &'a str,
    pilot: bool,
    read_only: bool,
    binding: Option<(u64, u64, u64)>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sort {
    field: String,
    #[serde(default)]
    desc: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Query {
    schema: u8,
    kind: String,
    filter: Option<Value>,
    columns: Option<Vec<String>>,
    #[serde(default)]
    sort: Vec<Sort>,
    group: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(skip_serializing)]
    cursor: Option<String>,
    #[serde(skip_serializing)]
    watermark: Option<String>,
}
fn default_limit() -> usize {
    25
}

fn digest<T: Serialize>(value: T) -> R<String> {
    let data = serde_json::to_vec(&value).map_err(err)?;
    Ok(format!("{:x}", Sha256::digest(data)))
}

fn page_ids(
    rows: &[(u64, i64)],
    offset: usize,
    limit: usize,
    descending: bool,
) -> Option<Vec<u64>> {
    if !(1..=100).contains(&limit) {
        return None;
    }
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    for &(id, _) in rows {
        if id == 0 || !seen.insert(id) {
            return None;
        }
    }
    if offset >= rows.len() {
        return Some(Vec::new());
    }
    let mut sorted = rows.to_vec();
    sorted.sort_by(|a, b| {
        let order = if descending {
            b.1.cmp(&a.1)
        } else {
            a.1.cmp(&b.1)
        };
        order.then_with(|| a.0.cmp(&b.0))
    });
    Some(
        sorted
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(id, _)| id)
            .collect(),
    )
}

fn compare(a: &Value, b: &Value, desc: bool) -> Ordering {
    if a.is_null() || b.is_null() {
        return a.is_null().cmp(&b.is_null());
    }
    let ordering = match (a, b) {
        (Value::Number(_), Value::Number(_)) => a.as_u64().cmp(&b.as_u64()),
        (Value::String(l), Value::String(r)) => l.cmp(r),
        _ => a.as_bool().cmp(&b.as_bool()),
    };
    if desc { ordering.reverse() } else { ordering }
}

fn page<'a>(
    rows: &'a mut [Value],
    sort: &[Sort],
    offset: usize,
    limit: usize,
) -> R<Vec<&'a Value>> {
    // Use the original numeric paging rule for scalar keys. Compound and nullable
    // keys have the same final id tie-break, with nulls last in either direction.
    if sort.len() <= 1 && limit <= 100 {
        let key = sort.first().map_or("id", |s| s.field.as_str());
        let numeric = rows
            .iter()
            .map(|r| Some((r["id"].as_u64()?, r[key].as_u64()?.try_into().ok()?)))
            .collect::<Option<Vec<_>>>();
        if let Some(keys) = numeric {
            let ids = page_ids(&keys, offset, limit, sort.first().is_some_and(|s| s.desc))
                .ok_or("查询原号冲突")?;
            let lookup: BTreeMap<_, _> = rows.iter().map(|r| (r["id"].as_u64(), r)).collect();
            return Ok(ids.into_iter().map(|id| lookup[&Some(id)]).collect());
        }
    }
    rows.sort_by(|a, b| {
        for key in sort {
            let ordering = compare(&a[&key.field], &b[&key.field], key.desc);
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        compare(&a["id"], &b["id"], false)
    });
    Ok(rows.iter().skip(offset).take(limit).collect())
}

fn render(q: Query, scope: &Scope<'_>, snapshot: projection::Snapshot, whole: bool) -> R<Value> {
    let projection::Snapshot {
        fields,
        mut rows,
        version,
    } = snapshot;
    let watermark = digest((PROJECT, &q.kind, scope, version, &rows))?;
    if q.watermark.as_ref().is_some_and(|w| w != &watermark) {
        return Err("可见范围或数据已变化，请重新查询".into());
    }
    let condition = q
        .filter
        .as_ref()
        .map(|v| Predicate::parse(v, &fields, 1, &mut 0))
        .transpose()?;
    let mut columns = vec!["id"];
    if let Some(names) = &q.columns {
        let mut seen = BTreeSet::new();
        if names.is_empty() || names.len() > fields.len() {
            return Err("请核对显示列".into());
        }
        for name in names {
            let col = field(&fields, name)?.name;
            if !seen.insert(col) {
                return Err("显示列重复".into());
            }
            if col != "id" {
                columns.push(col);
            }
        }
    } else {
        columns.extend(fields.iter().map(|f| f.name).filter(|&key| key != "id"));
    }
    let mut sorted = BTreeSet::new();
    for order in &q.sort {
        if !sorted.insert(field(&fields, &order.field)?.name) || sorted.len() > 4 {
            return Err("排序重复或过多".into());
        }
    }
    let cursor = |offset: usize| -> R<String> {
        Ok(format!(
            "{}.{}",
            offset,
            digest((scope, &watermark, &q, offset))?
        ))
    };
    let mut ids = BTreeSet::new();
    if !rows.iter().all(|r| ids.insert(r["id"].to_string())) {
        return Err("查询原号冲突".into());
    }
    if let Some(predicate) = condition {
        rows.retain(|row| predicate.evaluate(row) == Some(true));
    }
    let total = rows.len();
    let mut groups = Vec::new();
    if let Some(name) = q.group.as_deref() {
        field(&fields, name)?;
        let mut counts = BTreeMap::new();
        for row in &rows {
            let (_, n) = counts
                .entry(row[name].to_string())
                .or_insert((&row[name], 0usize));
            *n += 1;
            if counts.len() > 200 {
                return Err("分组过多，请缩小查询范围".into());
            }
        }
        groups.extend(counts.values().map(|(v, n)| json!({"value":v,"count":n})));
    }
    let offset = if let Some(c) = q.cursor.as_deref() {
        let pos = c
            .split_once('.')
            .and_then(|(p, _)| p.parse::<usize>().ok())
            .unwrap_or(0);
        if whole || pos == 0 || pos >= total || cursor(pos)? != c {
            return Err("游标无效或已过期，请重新查询".into());
        }
        pos
    } else {
        0
    };
    if whole && total > 5000 {
        return Err("命中超过 5000 条，请缩小范围".into());
    }
    let limit = if whole { 5000 } else { q.limit };
    let next = (offset + limit < total)
        .then(|| cursor(offset + limit))
        .transpose()?;
    let output = page(&mut rows, &q.sort, offset, limit)?
        .into_iter()
        .map(|row| {
            let mut data = json!({});
            for &key in &columns {
                data[key] = row[key].clone();
            }
            data
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"schema":1,"project":PROJECT,"kind":q.kind,"version":version,"watermark":watermark,
        "total":total,"groups":groups,"columns":columns,"rows":output,"next":next,"fields":fields}),
    )
}

fn execute(
    tx: &dyn Tx,
    mut scope: Scope<'_>,
    body: &Value,
    whole: bool,
) -> Result<R<Value>, Error> {
    let Ok(q) = serde_json::from_value::<Query>(body.clone()) else {
        return Ok(Err("查询字段或类型错误".into()));
    };
    if q.schema != 1
        || !(1..=100).contains(&q.limit)
        || body.get("filter").is_some_and(Value::is_null)
    {
        return Ok(Err(
            "仅接受查询版本 1，每页 1 至 100 条，条件不能为空".into()
        ));
    }
    if scope.actor != 1 && !scope.read_only && q.kind != "summary" {
        scope.binding = reviewer(tx, scope.actor, scope.epoch)?.binding();
        if scope.binding.is_none() {
            return Ok(Err("请核对当前岗位的授权和凭据代次".into()));
        }
    }
    let Some(snapshot) = projection::load(tx, &scope, &q.kind)? else {
        return Ok(Err("此类型或岗位不可查询".into()));
    };
    Ok(render(q, &scope, snapshot, whole))
}

pub(in crate::bootstrap) fn query(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
    pilot: bool,
    read_only: bool,
    body: &Value,
) -> Result<R<Value>, Error> {
    execute(
        tx,
        Scope {
            actor,
            epoch,
            pilot,
            read_only,
            binding: None,
        },
        body,
        false,
    )
}

pub(in crate::bootstrap) fn all(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
    pilot: bool,
    read_only: bool,
    body: &Value,
) -> Result<R<Value>, Error> {
    execute(
        tx,
        Scope {
            actor,
            epoch,
            pilot,
            read_only,
            binding: None,
        },
        body,
        true,
    )
}

// Deliberately narrower than the original knowledge projection.
pub(super) fn narrow_retrieval(rows: &mut Vec<Value>, value: &Value) -> R<()> {
    use language::Field;
    let fields = [
        Field::new("id", "number", &[]),
        Field::new("source", "number", &[]),
        Field::new("revision", "number", &[]),
        Field::new("job", "number", &[]),
        Field::new("expires", "time", &[]),
        Field::new(
            "kind",
            "enum",
            &["standard", "history", "template", "counterexample", "skill"],
        ),
        Field::new("purpose", "enum", &["reference", "validation"]),
    ];
    let predicate = Predicate::parse(value, &fields, 1, &mut 0)?;
    rows.retain(|row| predicate.evaluate(row) == Some(true));
    Ok(())
}

#[cfg(test)]
mod tests;
