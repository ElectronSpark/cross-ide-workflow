use super::*;

const BUCKET: &str = "agent-observation-v1";
const REQUESTS: &str = "agent-observation-requests-v1";
const CAPACITY: usize = 256;
const MAX_DEPTH: usize = 8;
const STALE_AFTER: u64 = 90;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Role {
    Coordinator,
    Worker,
    Reviewer,
    Tester,
    Maintenance,
    Check,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Provider {
    Codex,
    DeepseekHarness,
    Antigravity,
    ClaudeCode,
    Other,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Effort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Tier {
    Standard,
    Default,
    Auto,
    Flex,
    Priority,
    Fast,
    Scale,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Activity {
    Running,
    Waiting,
    Blocked,
    Idle,
    Ended,
    Failed,
}

impl Activity {
    fn ended(self) -> bool {
        matches!(self, Self::Ended | Self::Failed)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    // Present on the wire only. Committed request IDs are indexed as digests.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<String>,
    role: Role,
    provider: Provider,
    model: Option<String>,
    effort: Option<Effort>,
    tier: Option<Tier>,
    job: Option<u64>,
    parent: Option<String>,
    activity: Activity,
    branch: Option<String>,
    worktree: Option<String>,
    resource: Option<String>,
}

impl Registration {
    fn valid(&self) -> bool {
        !self.activity.ended()
            && self.job != Some(0)
            && self.parent.as_deref().is_none_or(|id| index(id).is_some())
            && self.model.as_deref().is_none_or(|v| alias(v, 40, true))
            && [&self.branch, &self.worktree, &self.resource]
                .into_iter()
                .all(|v| v.as_deref().is_none_or(|v| alias(v, 24, false)))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Update {
    request: String,
    id: String,
    version: u64,
    activity: Activity,
    usage: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Register(Registration),
    Heartbeat(Update),
    Progress(Update),
    Finish(Update),
}

impl Command {
    fn request(&self) -> &str {
        match self {
            Self::Register(v) => v.request.as_deref().unwrap_or_default(),
            Self::Heartbeat(v) | Self::Progress(v) | Self::Finish(v) => &v.request,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    index: usize,
    version: u64,
    fingerprint: [u8; 32],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    registration: Registration,
    version: u64,
    epoch: String,
    activity: Activity,
    started: u64,
    heartbeat: u64,
    progress: Option<u64>,
    usage: Option<u64>,
}

impl Record {
    fn valid(&self) -> bool {
        self.registration.request.is_none()
            && self.registration.valid()
            && self.version > 0
            && !self.epoch.is_empty()
            && self.started <= self.heartbeat
            && self
                .progress
                .is_none_or(|p| self.started <= p && p <= self.heartbeat)
            && (self.version > 1
                || (!self.activity.ended()
                    && self.started == self.heartbeat
                    && self.progress.is_none()
                    && self.usage.is_none()))
    }

    fn view(&self, i: usize, epoch: &str, at: u64) -> Value {
        let liveness = if self.activity.ended() {
            "ended"
        } else if self.epoch != epoch
            || at
                .checked_sub(self.heartbeat)
                .is_none_or(|age| age > STALE_AFTER)
        {
            "stale"
        } else {
            "fresh"
        };
        let reg = &self.registration;
        json!({
            "id": id(i), "version": self.version, "parent": reg.parent, "source": "registered",
            "role": reg.role, "provider": reg.provider, "model": reg.model,
            "effort": reg.effort, "tier": reg.tier, "job": reg.job, "run": null,
            "activity": self.activity, "liveness": liveness, "heartbeat": self.heartbeat,
            "progress": self.progress, "updated": self.heartbeat, "started": self.started,
            "alerts": [], "usage": self.usage, "branch": reg.branch, "worktree": reg.worktree,
            "resource": reg.resource, "sprint": null
        })
    }
}

fn request_id(v: &str) -> bool {
    v.len() == 32 && v.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn alias(v: &str, max: usize, model: bool) -> bool {
    let lower = v.to_ascii_lowercase();
    v.len() <= max
        && !v.ends_with('.')
        && !v.contains("..")
        && v.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && v.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_') || (model && c == b'.'))
        && ![
            "sk-",
            "ghp-",
            "ghp_",
            "github_pat_",
            "akia",
            "xoxb-",
            "xoxp-",
            "eyj",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn id(index: usize) -> String {
    format!("A{}", index + 1)
}

fn index(id: &str) -> Option<usize> {
    let digits = id.strip_prefix('A')?;
    if digits.starts_with('0') || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let number: usize = digits.parse().ok()?;
    (1..=CAPACITY).contains(&number).then(|| number - 1)
}

fn key(index: usize) -> String {
    format!("{:03}", index + 1)
}

fn load(tx: &dyn Tx) -> Result<Vec<Record>, Error> {
    let stored = tx.scan(BUCKET, None, CAPACITY + 1)?;
    if stored.len() > CAPACITY {
        return Err(Error::InvalidData);
    }
    let mut records: Vec<Record> = Vec::with_capacity(stored.len());
    for (i, (stored_key, raw)) in stored.into_iter().enumerate() {
        let row: Record = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
        if stored_key != key(i)
            || !row.valid()
            || parent_depth(
                &records,
                row.registration.parent.as_deref(),
                !row.activity.ended(),
            )
            .is_err()
        {
            return Err(Error::InvalidData);
        }
        records.push(row);
    }
    Ok(records)
}

fn parent_depth<'a>(records: &'a [Record], mut parent: Option<&'a str>, active: bool) -> R<()> {
    for _ in 1..MAX_DEPTH {
        let Some(parent_id) = parent else {
            return Ok(());
        };
        let row = index(parent_id)
            .and_then(|i| records.get(i))
            .ok_or("上级记录不存在")?;
        if active && row.activity.ended() {
            return Err("上级记录已结束".into());
        }
        parent = row.registration.parent.as_deref();
    }
    if parent.is_some() {
        return Err("代理层级超过八级".into());
    }
    Ok(())
}

fn fingerprint(command: &Command) -> Result<[u8; 32], Error> {
    let bytes = serde_json::to_vec(command).map_err(|_| Error::InvalidData)?;
    Ok(Sha256::digest(bytes).into())
}

fn result(index: usize, version: u64) -> Value {
    json!({"id": id(index), "version": version})
}

fn request_key(request: &str) -> String {
    format!("{:x}", Sha256::digest(request.as_bytes()))
}

fn replay(
    tx: &dyn Tx,
    records: &[Record],
    request: &str,
    digest: [u8; 32],
) -> Result<Option<R<Value>>, Error> {
    let Some(raw) = tx.get(REQUESTS, request)? else {
        return Ok(None);
    };
    let receipt: Receipt = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
    let row = records.get(receipt.index).ok_or(Error::InvalidData)?;
    if receipt.version == 0 || receipt.version > row.version {
        return Err(Error::InvalidData);
    }
    Ok(Some(if receipt.fingerprint == digest {
        Ok(result(receipt.index, receipt.version))
    } else {
        Err("请求号已用于其他内容".into())
    }))
}

fn register(
    tx: &dyn Tx,
    records: &[Record],
    mut value: Registration,
    epoch: &str,
    at: u64,
) -> Result<R<(usize, Record)>, Error> {
    if !value.valid() {
        return Ok(Err("登记字段超出允许范围".into()));
    }
    if records.len() == CAPACITY {
        return Ok(Err("代理观测登记已满（256 条）".into()));
    }
    if let Err(reason) = parent_depth(records, value.parent.as_deref(), true) {
        return Ok(Err(reason));
    }
    if let Some(id) = value.job
        && (tx.get("office", "v1")?.is_none()
            || !Office::get(tx)?.items.iter().any(|job| job.id == id))
    {
        return Ok(Err("关联工单不存在".into()));
    }
    value.request = None;
    Ok(Ok((
        records.len(),
        Record {
            activity: value.activity,
            registration: value,
            version: 1,
            epoch: epoch.into(),
            started: at,
            heartbeat: at,
            progress: None,
            usage: None,
        },
    )))
}

fn update(
    mut records: Vec<Record>,
    value: Update,
    epoch: &str,
    at: u64,
    progress: bool,
) -> R<(usize, Record)> {
    let i = index(&value.id)
        .filter(|i| *i < records.len())
        .ok_or("代理记录不存在")?;
    if value.activity.ended()
        && records.iter().any(|r| {
            !r.activity.ended() && r.registration.parent.as_deref() == Some(value.id.as_str())
        })
    {
        return Err("仍有未结束的下级代理".into());
    }
    let mut row = records.swap_remove(i);
    if row.version != value.version || row.activity.ended() {
        return Err("记录版本已变或已结束".into());
    }
    if at < row.heartbeat {
        return Err("宿主时间回退，暂不能更新观测".into());
    }
    if let Some(usage) = value.usage {
        if usage > 9_007_199_254_740_991 {
            return Err("累计用量超过可精确展示的上限".into());
        }
        if row.usage.is_some_and(|previous| usage < previous) {
            return Err("累计用量不能减少".into());
        }
        row.usage = Some(usage);
    }
    row.version = row.version.checked_add(1).ok_or("代理记录版本已满")?;
    row.epoch = epoch.into();
    row.activity = value.activity;
    row.heartbeat = at;
    if progress {
        row.progress = Some(at);
    }
    Ok((i, row))
}

pub(super) fn write(db: &SqliteLedger, bytes: &[u8], epoch: &str, at: u64) -> R<Value> {
    if bytes.len() > 1024 || epoch.is_empty() {
        return Err("代理观测请求不可用".into());
    }
    let command: Command = serde_json::from_slice(bytes).map_err(|_| "代理观测字段或类型无效")?;
    if !request_id(command.request()) {
        return Err("请求号须为 32 位小写十六进制".into());
    }
    let digest = fingerprint(&command).map_err(err)?;
    let request = request_key(command.request());
    db.transact(|tx| {
        let records = load(tx)?;
        if let Some(previous) = replay(tx, &records, &request, digest)? {
            return Ok(previous);
        }
        let change = match command {
            Command::Register(value) => register(tx, &records, value, epoch, at)?,
            Command::Heartbeat(value) if !value.activity.ended() => {
                update(records, value, epoch, at, false)
            }
            Command::Progress(value) if !value.activity.ended() => {
                update(records, value, epoch, at, true)
            }
            Command::Finish(value) if value.activity.ended() => {
                update(records, value, epoch, at, false)
            }
            _ => Err("操作与活动状态不匹配".into()),
        };
        match change {
            Ok((i, row)) => {
                let raw = serde_json::to_vec(&row).map_err(|_| Error::InvalidData)?;
                let receipt = Receipt {
                    index: i,
                    version: row.version,
                    fingerprint: digest,
                };
                let receipt = serde_json::to_vec(&receipt).map_err(|_| Error::InvalidData)?;
                tx.put(BUCKET, &key(i), raw)?;
                tx.put(REQUESTS, &request, receipt)?;
                Ok(Ok(result(i, row.version)))
            }
            Err(reason) => Ok(Err(reason)),
        }
    })
    .map_err(err)?
}

pub(super) fn rows(db: &SqliteLedger, epoch: &str, at: u64) -> R<Vec<Value>> {
    db.transact(|tx| {
        Ok(load(tx)?
            .iter()
            .enumerate()
            .map(|(i, row)| row.view(i, epoch, at))
            .collect())
    })
    .map_err(err)
}

#[cfg(test)]
mod tests;
