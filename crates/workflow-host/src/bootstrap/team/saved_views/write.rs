use super::*;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Save {
        name: String,
        spec: Value,
        watermark: String,
    },
    Replace {
        id: u64,
        version: u64,
        name: String,
        spec: Value,
        watermark: String,
    },
    Share {
        id: u64,
        version: u64,
        recipient: u64,
    },
    Revoke {
        id: u64,
        version: u64,
        recipient: u64,
    },
}

pub(in crate::bootstrap::team) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    filter::strict(bytes)?;
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "视图操作字段缺失或无效".into())
}

fn update(items: &mut [Saved], user: Principal, id: u64, version: u64) -> R<&mut Saved> {
    let row = items
        .iter_mut()
        .find(|v| v.id == id && v.version == version && v.owns(user))
        .ok_or(UNAVAILABLE)?;
    row.version = row.version.checked_add(1).ok_or("视图版本已达上限")?;
    Ok(row)
}

fn change(
    tx: &dyn Tx,
    user: Principal,
    epoch: &str,
    pilot: bool,
    cmd: Change,
    items: &mut Vec<Saved>,
) -> R<Value> {
    let row = match cmd {
        Change::Save { .. } | Change::Replace { .. } => {
            let (current, name, mut spec, watermark) = match cmd {
                Change::Save {
                    name,
                    spec,
                    watermark,
                } => (None, name, spec, watermark),
                Change::Replace {
                    id,
                    version,
                    name,
                    spec,
                    watermark,
                } => (Some((id, version)), name, spec, watermark),
                _ => unreachable!(),
            };
            if !valid_name(&name)
                || items.iter().any(|r| {
                    r.owns(user)
                        && current.is_none_or(|(id, _)| r.id != id)
                        && r.name.to_lowercase() == name.to_lowercase()
                })
            {
                return Err("请填写 1 至 60 字的无敏感信息且不重复的名称".into());
            }
            validate_spec(&spec)?;
            let page = filter::query(tx, user.actor, epoch, pilot, false, &spec).map_err(err)??;
            if page["watermark"] != watermark {
                return Err("筛选结果已变化，请重新查询".into());
            }
            // Freeze the authorized columns even when the original query used defaults.
            spec["columns"] = page["columns"].clone();
            if spec.get("limit").is_none() {
                spec["limit"] = json!(25);
            }
            if let Some((id, version)) = current {
                let row = update(items, user, id, version)?;
                row.name = name;
                row.spec = spec;
                row.recipients.clear();
                row
            } else {
                let id = items.len() as u64 + 1;
                items.push(Saved {
                    id,
                    version: 1,
                    owner: user.actor,
                    identity: user.identity,
                    name,
                    spec,
                    recipients: Vec::new(),
                });
                items.last_mut().ok_or(UNAVAILABLE)?
            }
        }
        Change::Share {
            id,
            version,
            recipient,
        }
        | Change::Revoke {
            id,
            version,
            recipient,
        } => {
            if user.actor != 1 || recipient <= 1 {
                return Err("仅主控可向独立岗位管理共享".into());
            }
            let row = update(items, user, id, version)?;
            if matches!(cmd, Change::Share { .. }) {
                if !policy::shareable(&row.spec) {
                    return Err("共享仅限收件、决定或知识的公共列和非敏感条件".into());
                }
                let target = Principal::current(tx, recipient, epoch)
                    .map_err(err)?
                    .ok_or("请先核对目标岗位资格")?;
                // Validate this role's field set without copying any of its result data.
                if filter::query(tx, recipient, epoch, pilot, false, &row.spec)
                    .map_err(err)?
                    .is_err()
                {
                    return Err("目标岗位无法使用该筛选条件".into());
                }
                if row.recipients.contains(&target) {
                    return Err("该岗位已有当前版本的共享".into());
                }
                row.recipients.retain(|p| p.actor != recipient);
                row.recipients.push(target);
            } else {
                if !row.recipients.iter().any(|p| p.actor == recipient) {
                    return Err("没有该岗位的共享记录".into());
                }
                row.recipients.retain(|p| p.actor != recipient);
            }
            row
        }
    };
    Ok(json!({"id":row.id,"version":row.version}))
}

pub(in crate::bootstrap::team) fn apply(
    tx: &mut dyn Tx,
    actor: u64,
    epoch: &str,
    pilot: bool,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Some(user) = Principal::current(tx, actor, epoch)? else {
        return Ok(Err(UNAVAILABLE.into()));
    };
    let Ok(cmd) = serde_json::from_value::<Change>(body.clone()) else {
        return Ok(Err("视图操作参数无效".into()));
    };
    let mut items = load_catalog(tx)?;
    let result = change(tx, user, epoch, pilot, cmd, &mut items);
    if result.is_ok() {
        let catalog = Catalog { schema: 1, items };
        let data = serde_json::to_vec(&catalog).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, Sha256::digest(&data).to_vec())?;
        tx.put("office", KEY, data)?;
    }
    Ok(result)
}
