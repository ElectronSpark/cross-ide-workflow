use super::*;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Lookup {
    List {},
    Open {
        id: u64,
        version: u64,
        cursor: Option<String>,
    },
    Export {
        id: Option<u64>,
        version: Option<u64>,
        spec: Option<Value>,
        format: String,
        watermark: String,
    },
}

fn resolve(items: &[Saved], user: Principal, id: u64, version: u64) -> R<&Saved> {
    items
        .iter()
        .find(|v| v.id == id && v.version == version && v.visible(user))
        .ok_or_else(|| UNAVAILABLE.into())
}

fn summary(tx: &dyn Tx, epoch: &str, row: &Saved, user: Principal) -> R<Value> {
    let owned = row.owns(user);
    let mut item = json!({"id":row.id,"version":row.version,"owned":owned,"kind":row.spec["kind"]});
    if owned {
        item["name"] = json!(row.name);
        if user.actor == 1 {
            item["shareable"] = json!(policy::shareable(&row.spec));
            let mut recipients = Vec::new();
            for &p in &row.recipients {
                let active = Principal::current(tx, p.actor, epoch).map_err(err)? == Some(p);
                recipients.push(json!({"actor":p.actor,"active":active}));
            }
            item["recipients"] = json!(recipients);
        }
    } else {
        item["name"] = json!(format!("共享筛选 #{}", row.id));
    }
    Ok(item)
}

fn read(tx: &dyn Tx, user: Principal, epoch: &str, pilot: bool, lookup: Lookup) -> R<Value> {
    let items = load_catalog(tx).map_err(err)?;
    match lookup {
        Lookup::List {} => {
            let visible = items
                .iter()
                .filter(|row| row.visible(user))
                .map(|r| summary(tx, epoch, r, user))
                .collect::<R<Vec<_>>>()?;
            Ok(json!({"version":Office::get(tx).map_err(err)?.revision,"items":visible}))
        }
        Lookup::Open {
            id,
            version,
            cursor,
        } => {
            let row = resolve(&items, user, id, version)?;
            let mut query = row.spec.clone();
            if let Some(cursor) = cursor {
                query["cursor"] = json!(cursor);
            }
            let page =
                filter::query(tx, user.actor, epoch, pilot, false, &query).map_err(err)??;
            Ok(json!({"id":row.id,"version":row.version,"spec":row.spec,"page":page}))
        }
        Lookup::Export {
            id,
            version,
            spec,
            format,
            watermark,
        } => {
            let (mut query, view) = match (id, version, spec) {
                (Some(id), Some(version), None) => (
                    resolve(&items, user, id, version)?.spec.clone(),
                    Some((id, version)),
                ),
                (None, None, Some(spec)) => (spec, None),
                _ => return Err("请选择当前查询或指定视图版本".into()),
            };
            validate_spec(&query)?;
            query["watermark"] = json!(watermark);
            let page = filter::all(tx, user.actor, epoch, pilot, false, &query).map_err(err)??;
            if page["watermark"] != watermark {
                return Err("结果已过期，请重新查询".into());
            }
            query.as_object_mut().ok_or("查询无效")?.remove("watermark");
            report::render(&format, &query, &page, view)
        }
    }
}

pub(in crate::bootstrap::team) fn query(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
    pilot: bool,
    bytes: &[u8],
) -> Result<R<Value>, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        area: String,
        body: Lookup,
    }
    if let Err(reason) = filter::strict(bytes) {
        return Ok(Err(reason));
    }
    let Ok(cmd) = serde_json::from_slice::<Envelope>(bytes) else {
        return Ok(Err("视图查询字段缺失或无效".into()));
    };
    let Some(user) = Principal::current(tx, actor, epoch)? else {
        return Ok(Err(UNAVAILABLE.into()));
    };
    if cmd.area != "view_query" {
        return Ok(Err("无效查询".into()));
    }
    Ok(read(tx, user, epoch, pilot, cmd.body))
}
