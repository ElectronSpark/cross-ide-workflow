//! Typed, bounded predicates. Missing values are unknown, even under NOT.
use super::*;

#[derive(Serialize)]
pub(super) struct Field {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub values: &'static [&'static str],
    pub ops: Vec<&'static str>,
}

impl Field {
    pub fn new(name: &'static str, ty: &'static str, values: &'static [&'static str]) -> Self {
        let mut ops = vec!["eq", "ne", "in", "not_in", "exists"];
        match ty {
            "number" | "time" => ops.extend(["lt", "le", "gt", "ge", "between"]),
            "text" => ops.push("contains"),
            _ => {}
        }
        Self {
            name,
            ty,
            values,
            ops,
        }
    }
    fn scalar(&self, v: &Value) -> bool {
        match self.ty {
            "number" | "time" => v.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991),
            "bool" => v.is_boolean(),
            "enum" => v.as_str().is_some_and(|s| self.values.contains(&s)),
            "text" => v
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 1024 && !s.contains('\0')),
            _ => false,
        }
    }
    fn accepts(&self, op: &str, v: &Value) -> bool {
        self.ops.contains(&op)
            && match op {
                "exists" => v.is_boolean(),
                "in" | "not_in" => v.as_array().is_some_and(|a| {
                    (1..=50).contains(&a.len()) && a.iter().all(|v| self.scalar(v))
                }),
                "between" => v.as_array().is_some_and(|a| {
                    a.len() == 2
                        && a.iter().all(|v| self.scalar(v))
                        && a[0].as_u64() <= a[1].as_u64()
                }),
                _ => self.scalar(v),
            }
    }
}

pub(super) fn field<'a>(fields: &'a [Field], name: &str) -> R<&'a Field> {
    fields
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| "字段不可用，请核对类型和查询范围".into())
}

pub(super) enum Predicate<'a> {
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
    Compare(&'a str, &'a str, &'a Value),
}

impl<'a> Predicate<'a> {
    pub fn parse(value: &'a Value, fields: &[Field], depth: u8, count: &mut usize) -> R<Self> {
        *count += 1;
        if depth > 6 || *count > 64 {
            return Err("条件过深或过多".into());
        }
        let obj = value.as_object().ok_or("条件格式无效")?;
        if obj.len() == 1 {
            if let Some(sub) = obj.get("not") {
                return Ok(Self::Not(Box::new(Self::parse(
                    sub,
                    fields,
                    depth + 1,
                    count,
                )?)));
            }
            let elements = obj
                .get("all")
                .or_else(|| obj.get("any"))
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty() && a.len() <= 64)
                .ok_or("条件组合不能为空")?;
            let predicates = elements
                .iter()
                .map(|p| Self::parse(p, fields, depth + 1, count))
                .collect::<R<Vec<_>>>()?;
            return Ok(if obj.contains_key("all") {
                Self::All(predicates)
            } else {
                Self::Any(predicates)
            });
        }
        if obj.len() != 3 {
            return Err("请明确指定字段、运算符和值".into());
        }
        let name = value["field"].as_str().ok_or("字段格式无效")?;
        let op = value["op"].as_str().ok_or("运算符格式无效")?;
        let target = &value["value"];
        if !field(fields, name)?.accepts(op, target) {
            return Err("运算符或条件值与字段类型不符".into());
        }
        Ok(Self::Compare(name, op, target))
    }
    pub fn evaluate(&self, row: &Value) -> Option<bool> {
        let verdict = match self {
            Self::Not(node) => !node.evaluate(row)?,
            Self::All(nodes) | Self::Any(nodes) => {
                let all = matches!(self, Self::All(_));
                let mut result = Some(all);
                for node in nodes {
                    match node.evaluate(row) {
                        Some(value) if value != all => return Some(value),
                        None => result = None,
                        _ => {}
                    }
                }
                return result;
            }
            Self::Compare(name, op, target) => {
                let v = &row[*name];
                if *op == "exists" {
                    return Some(v.is_null() != target.as_bool()?);
                }
                if v.is_null() {
                    return None;
                }
                match *op {
                    "eq" => v == *target,
                    "ne" => v != *target,
                    "in" => target.as_array()?.contains(v),
                    "not_in" => !target.as_array()?.contains(v),
                    "contains" => v
                        .as_str()?
                        .to_lowercase()
                        .contains(&target.as_str()?.to_lowercase()),
                    "lt" => v.as_u64()? < target.as_u64()?,
                    "le" => v.as_u64()? <= target.as_u64()?,
                    "gt" => v.as_u64()? > target.as_u64()?,
                    "ge" => v.as_u64()? >= target.as_u64()?,
                    "between" => (target[0].as_u64()?..=target[1].as_u64()?).contains(&v.as_u64()?),
                    _ => return None,
                }
            }
        };
        Some(verdict)
    }
}
