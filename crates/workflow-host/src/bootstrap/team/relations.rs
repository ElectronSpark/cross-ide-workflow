//! On-demand navigation over the same visible result set as the flat list.
//! Only canonical nodes contribute to totals. References never own children.
use super::*;
mod jobs;
mod resources;
mod waits;

fn ancestors(id: u64, parents: &[(u64, Option<u64>)]) -> Option<Vec<u64>> {
    let mut nodes = std::collections::HashMap::with_capacity(parents.len());
    for &(node, parent) in parents {
        if node == 0 || nodes.insert(node, parent).is_some() {
            return None;
        }
    }
    let mut path = Vec::new();
    let mut current = id;
    loop {
        let parent = nodes.remove(&current)?;
        path.push(current);
        match parent {
            Some(next) => current = next,
            None => break,
        }
    }
    path.reverse();
    Some(path)
}

// Numeric ordinals are private to this already-filtered projection. They never
// replace the typed job or resource ID transmitted by the flat list.
fn path(nodes: &[Value], kind: &str, focus: &Value) -> Result<Vec<String>, Error> {
    let mut ordinals = BTreeMap::new();
    let mut parents = Vec::with_capacity(nodes.len());
    let mut selected = None;
    for (i, node) in nodes.iter().enumerate() {
        let key = name(&node["key"])?;
        let parent = match node["parent"].as_str().ok_or(Error::InvalidData)? {
            "" => None,
            key => Some(*ordinals.get(key).ok_or(Error::InvalidData)?),
        };
        let ordinal = i as u64 + 1;
        if ordinals.insert(key, ordinal).is_some() {
            return Err(Error::InvalidData);
        }
        parents.push((ordinal, parent));
        if node["kind"] == kind && node["id"] == *focus && selected.replace(ordinal).is_some() {
            return Err(Error::InvalidData);
        }
    }
    ancestors(selected.ok_or(Error::InvalidData)?, &parents)
        .ok_or(Error::InvalidData)?
        .into_iter()
        .map(|n| name(&nodes[n as usize - 1]["key"]).map(str::to_owned))
        .collect()
}

fn rows(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn number(value: &Value) -> Result<u64, Error> {
    value
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or(Error::InvalidData)
}

fn name(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(Error::InvalidData)
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Value>,
    keys: BTreeSet<String>,
}

impl Tree {
    fn node(
        &mut self,
        key: &str,
        parent: &str,
        kind: &str,
        label: &str,
        mut value: Value,
    ) -> Result<(), Error> {
        if (!parent.is_empty() && !self.keys.contains(parent)) || !self.keys.insert(key.to_owned())
        {
            return Err(Error::InvalidData);
        }
        value["key"] = json!(key);
        value["parent"] = json!(parent);
        value["kind"] = json!(kind);
        value["label"] = json!(label);
        self.nodes.push(value);
        Ok(())
    }

    fn reference(&mut self, parent: &str, target: &str, label: &str) -> Result<(), Error> {
        if !self.keys.contains(target) {
            return Err(Error::InvalidData);
        }
        let key = format!("ref:{}", self.nodes.len());
        self.node(&key, parent, "reference", label, json!({"target":target}))
    }

    fn finish(self, summary: Value) -> Value {
        json!({"nodes":self.nodes,"summary":summary})
    }
}

pub(super) fn query<const WAITS: bool>(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
    pilot: bool,
    read_only: bool,
    body: &Value,
) -> Result<R<Value>, Error> {
    if actor != 1 || read_only || !matches!(body["kind"].as_str(), Some("job" | "resource")) {
        return Ok(Err("仅限主控查询本工程的工单与资源关系".into()));
    }
    let mut query = body.clone();
    let focus = query
        .as_object_mut()
        .ok_or(Error::InvalidData)?
        .remove("focus");
    let mut result = match filter::all(tx, actor, epoch, pilot, read_only, &query)? {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    let s = Office::get(tx)?;
    let matches = result["rows"].as_array().ok_or(Error::InvalidData)?;
    if focus
        .as_ref()
        .is_some_and(|id| !matches.iter().any(|hit| hit["id"] == *id))
    {
        return Ok(Err("请从本次查询结果选择原号".into()));
    }
    if WAITS {
        let board = project(tx, &s, &design::view(tx, &s)?)?;
        let center = resource_center::view(tx, &s, epoch)?;
        result["waits"] = waits::build(
            matches,
            name(&body["kind"])?,
            focus.as_ref(),
            &s,
            &center,
            &board,
            epoch,
        )?;
        return Ok(Ok(result));
    }
    let mut tree = if matches.is_empty() {
        Tree::default().finish(json!({}))
    } else if body["kind"] == "job" {
        let design = design::view(tx, &s)?;
        let board = project(tx, &s, &design)?;
        let plans = portfolio::view(
            tx,
            &s,
            &board,
            &design,
            if pilot { "pilot" } else { "selfhost" },
        )?;
        jobs::build(matches, &s, &board, &plans)?
    } else {
        resources::build(matches, &resource_center::view(tx, &s, epoch)?)?
    };
    tree["path"] = if let Some(id) = focus
        .as_ref()
        .or_else(|| matches.first().map(|hit| &hit["id"]))
    {
        json!(path(
            tree["nodes"].as_array().ok_or(Error::InvalidData)?,
            name(&body["kind"])?,
            id
        )?)
    } else {
        json!([])
    };
    result["tree"] = tree;
    Ok(Ok(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestry_stops_at_a_missing_hidden_or_cyclic_parent() {
        assert_eq!(ancestors(2, &[(9, None), (2, Some(9))]), Some(vec![9, 2]));
        for bad in [
            vec![(2, Some(4))],
            vec![(2, Some(0))],
            vec![(2, None), (0, None)],
            vec![(2, None), (2, None)],
            vec![(2, Some(3)), (3, Some(2))],
        ] {
            assert_eq!(ancestors(2, &bad), None);
        }
    }
}
