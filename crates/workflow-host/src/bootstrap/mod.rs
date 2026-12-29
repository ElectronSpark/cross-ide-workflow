use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use workflow_application::{Error, Ledger, Tx};
use workflow_store::{Head, SqliteLedger};
mod agents;
mod antigravity;
mod batches;
mod codex;
mod codex_rebind;
mod command_center;
mod deepseek;
mod defects;
mod design;
mod engine;
mod escalation;
mod filter_client;
mod gateway;
mod planning;
mod portfolio;
pub mod recovery;
mod resource_center;
mod retention;
mod scheduler;
mod sprint;
mod team;
mod validation;
mod web;
mod workflow;

/// Canonical digest of an original controller command. Private coordinator
/// recovery records never need a copy of a ticket body or a reason.
pub fn controller_digest(team_command: bool, bytes: &[u8]) -> Result<String, String> {
    if team_command {
        team::controller_digest(bytes)
    } else {
        engine::controller_digest(bytes)
    }
}

const PROJECT: &str = "workflow-35";
const BUILD: &str = "5.55.0";
const REPLAY_DISPUTE_REASON: &str = "重测摘要不一致，暂停新领取";
const REPLAY_DISPUTE_ACTION: &str = "保留原回报和两份报告，先核对差异，禁止重复派发";
const ORDER_FLOOR: &[u8] = b"1+order";
// Resource layout 1 with a reader requirement. A 5.25 reader would silently
// discard a seat withdrawal and could permit an obsolete decision to pass.
const ROSTER_FLOOR: &[u8] = b"1+roster";
const PRODUCT: &str = "KMOrchestrator（KanaMemoryOrchestrator）";
const FORMAT: u32 = 1;
type R<T> = Result<T, String>;
fn err(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn secret() -> R<String> {
    let mut data = [0; 32];
    getrandom::fill(&mut data).map_err(err)?;
    Ok(format!("{:x}", Sha256::digest(data)))
}
fn save(path: &Path, bytes: &[u8]) -> R<()> {
    let tmp = path.with_extension(format!("pending-{}", &secret()?[..10]));
    let mut f = fs::File::create_new(&tmp).map_err(err)?;
    f.write_all(bytes).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    fs::rename(tmp, path).map_err(err)
}
#[derive(Serialize, Deserialize, Clone)]
struct Config {
    format: u32,
    mode: String,
    root: String,
    baseline: String,
    port: u16,
    codex: PathBuf,
    #[serde(default)]
    codex_digest: String,
    access: String,
}
impl Config {
    fn load(home: &Path) -> R<Self> {
        let c: Self = serde_json::from_slice(&fs::read(home.join("config.json")).map_err(err)?)
            .map_err(err)?;
        if c.format != FORMAT
            || !matches!(c.mode.as_str(), "pilot" | "selfhost")
            || c.access.len() != 64
            || !c.codex.is_absolute()
            || (c.mode == "selfhost" && c.codex_digest.len() != 64)
        {
            return Err("配置无效，停止启动".into());
        }
        Ok(c)
    }
    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Log {
    time: u64,
    message: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
struct Job {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    maker: Option<deepseek::Ticket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<workflow_application::model_policy::Pick>,
    #[serde(default)]
    split: bool,
    #[serde(default)]
    plan: team::Plan,
    id: u64,
    group: u64,
    title: String,
    detail: String,
    origin: String,
    state: String,
    attempt: u64,
    owner: String,
    author: String,
    reviewer: String,
    candidate: String,
    review: String,
    reason: String,
    error: String,
    updated: u64,
    task: u64,
    run: u64,
    phase: String,
    checks: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow: Option<workflow::Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal: Option<(u64, String)>,
    binding: Option<workflow_application::domain::review::ReviewBinding>,
    prior: Vec<Value>,
}
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
struct Office {
    #[serde(skip)]
    replay_disputes: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    orders: Vec<planning::Order>,
    #[serde(default)]
    native: gateway::Budget,
    #[serde(default)]
    board: team::Board,
    revision: u64,
    paused: bool,
    items: Vec<Job>,
    history: Vec<Log>,
    backlog: Vec<Value>,
    #[serde(
        alias = "serial_s77",
        alias = "serial_s79",
        alias = "serial_s79_delivery",
        alias = "serial_s79_stages",
        alias = "serial_features"
    )]
    serial: u64,
    issue: String,
}
// Once durable evidence exists, a pre-S7.9 reader must never be able to
// process a receipt or grant using the old identity semantics.
fn needs_trust_reader(tx: &dyn Tx) -> Result<bool, Error> {
    if let Some(v) = tx.get("office", "receipt_version")? {
        return if v == b"1" {
            Ok(true)
        } else {
            Err(Error::InvalidData)
        };
    }
    for key in ["review_sessions", "seat_registry"] {
        if tx.get("office", key)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}
// A partial restore must not erase a decision or silently turn new goals into legacy ones.
fn delivery_floor(tx: &dyn Tx) -> Result<(bool, bool), Error> {
    let decisions = tx.get("office", "implementation")?.is_some();
    let evidence = tx.get("office", "delivery")?.is_some();
    if !decisions && evidence {
        return Err(Error::InvalidData);
    }
    Ok((decisions, evidence))
}

// One mandatory serial for additive features. A reader must prove that its
// own list of understood features is identical, including on a partial restore.
fn reader_features(tx: &dyn Tx, trust: bool, delivery: bool, stages: bool) -> Result<Value, Error> {
    let mut features = Vec::new();
    if tx.get("office", "batches_v1")?.is_some() {
        features.push("batches-v1");
    }
    if tx.get("office", batches::REPAIR_KEY)?.is_some() {
        if !features.contains(&"batches-v1") {
            return Err(Error::InvalidData);
        }
        features.push("batch-repairs-v1");
    }
    if tx.get("office", batches::REPLAY_KEY)?.is_some() {
        if !features.contains(&"batch-repairs-v1") {
            return Err(Error::InvalidData);
        }
        features.push("batch-replay-reports-v1");
    }
    if let Some(version) = tx.get("office", batches::pr_inbox::KEY)? {
        if version != b"1" || !features.contains(&"batches-v1") {
            return Err(Error::InvalidData);
        }
        features.push("batch-pr-observations-v1");
    }
    if let Some(version) = tx.get("office", "priority_version")? {
        if version != b"1" {
            return Err(Error::InvalidData);
        }
        features.push("rank-v1");
    }
    if tx.get("office", "saved_views_tip")?.is_some() || tx.get("office", "saved_views")?.is_some()
    {
        features.push("views-v1");
    }
    if tx.get("office", "workflows_tip")?.is_some() || tx.get("office", "workflows")?.is_some() {
        features.push("workflow-v1");
    }
    if tx.get("office", "sprints_tip")?.is_some() || tx.get("office", "sprints")?.is_some() {
        features.push("sprint-v1");
    }
    if tx.get("office", "validation_tip")?.is_some() || tx.get("office", "validation")?.is_some() {
        features.push("validation-v1");
    }
    if tx.get("office", "defects_tip")?.is_some() || tx.get("office", "defects")?.is_some() {
        features.push("defects-v1");
    }
    if tx.get("office", "retrieval_tip")?.is_some() || tx.get("office", "retrieval")?.is_some() {
        features.push("retrieval-v1");
    }
    if tx.get("office", "proposal_tip")?.is_some() || tx.get("office", "proposals")?.is_some() {
        features.push("proposal-v1");
    }
    if let Some(v) = tx.get("office", "model_schema")? {
        if v != b"1" {
            return Err(Error::InvalidData);
        }
        features.push("model-policy-v1");
    }
    if tx.get("office", "dual_v1")?.is_some() {
        features.push("dual-v1");
    }
    if let Some(version) = tx.get("office", resource_center::models::ROLE_POLICY_KEY)? {
        if version != [resource_center::models::ROLE_POLICY_VERSION] {
            return Err(Error::InvalidData);
        }
        features.push("model-roles-v2");
    }
    if tx.get("office", escalation::KEY)?.is_some() {
        features.push("escalation-v1");
    }
    if let Some(version) = tx.get("office", escalation::parent::KEY)? {
        if version != b"1" || !features.contains(&"escalation-v1") {
            return Err(Error::InvalidData);
        }
        features.push("parent-checks-v1");
    }
    if let Some(version) = tx.get("office", resource_center::REPAIR_DELEGATION_VERSION_KEY)? {
        if version != b"1" {
            return Err(Error::InvalidData);
        }
        features.push("repair-delegation-v1");
    }
    if let Some(version) = tx.get("office", "cost_pending_v1")? {
        if version != b"1" {
            return Err(Error::InvalidData);
        }
        features.push("cost-pending-v1");
    }
    if tx.get("office", codex_rebind::KEY)?.is_some() {
        features.push("codex-rebind-v1");
    }
    Ok(if features.is_empty() {
        Value::Null
    } else {
        json!({"features":features,"trust":trust,"delivery":delivery,"stages":stages})
    })
}

impl Office {
    fn log(&mut self, m: impl Into<String>) {
        self.history.insert(
            0,
            Log {
                time: now(),
                message: m.into(),
            },
        );
        self.history.truncate(150);
    }
    fn get(tx: &dyn Tx) -> Result<Self, Error> {
        let data = tx.get("office", "v1")?.ok_or(Error::InvalidData)?;
        let raw: Value = serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
        let floor = tx.get("office", "resource_schema")?;
        let trust = needs_trust_reader(tx)?;
        let (delivery, stages) = delivery_floor(tx)?;
        let features = reader_features(tx, trust, delivery, stages)?;
        let legacy = features.is_null();
        if raw["reader_features"] != features
            || raw.get("serial_features").is_some() == legacy
            || raw.get("serial_s79_stages").is_some() != (legacy && stages)
            || raw.get("serial_s79_delivery").is_some() != (legacy && delivery && !stages)
            || raw.get("serial_s79").is_some() != (legacy && trust && !delivery)
            || raw.get("serial_s77").is_some() != (legacy && floor.is_some() && !trust && !delivery)
            || ((!legacy || trust || delivery) && floor.is_none())
            || floor
                .as_deref()
                .is_some_and(|f| f != b"1" && f != ROSTER_FLOOR && f != ORDER_FLOOR)
        {
            return Err(Error::InvalidData);
        }
        let mut state: Self = serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
        if let Some(version) = state.native.role_policy
            && (version != resource_center::models::ROLE_POLICY_VERSION
                || tx
                    .get("office", resource_center::models::ROLE_POLICY_KEY)?
                    .as_deref()
                    != Some(&[version]))
        {
            return Err(Error::InvalidData);
        }
        if state.has_order() != (floor.as_deref() == Some(ORDER_FLOOR)) || !state.check_orders() {
            return Err(Error::InvalidData);
        }
        state.replay_disputes = batches::verify_replays(tx, &state)?;
        Ok(state)
    }
    fn put(&mut self, tx: &mut dyn Tx) -> Result<(), Error> {
        if self.native.models.is_some() && tx.get("office", "model_schema")?.is_none() {
            tx.put("office", "model_schema", b"1".to_vec())?;
        }
        if self.native.dual.is_some() && tx.get("office", "dual_v1")?.is_none() {
            tx.put("office", "dual_v1", b"1".to_vec())?;
        }
        if self.native.role_policy == Some(resource_center::models::ROLE_POLICY_VERSION)
            && tx
                .get("office", resource_center::models::ROLE_POLICY_KEY)?
                .is_none()
        {
            tx.put(
                "office",
                resource_center::models::ROLE_POLICY_KEY,
                vec![resource_center::models::ROLE_POLICY_VERSION],
            )?;
        }
        sprint::refresh(tx, self, now())?;
        self.write_revision(tx)
    }
    fn write_revision(&mut self, tx: &mut dyn Tx) -> Result<(), Error> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        // A legacy reader ignores new optional fields. Retire the mandatory
        // legacy serial on the first incompatible commit, keeping the API stable.
        if self.has_order() {
            if !self.check_orders() {
                return Err(Error::InvalidData);
            }
            if tx.get("office", "resource_schema")?.as_deref() != Some(ORDER_FLOOR) {
                tx.put("office", "resource_schema", ORDER_FLOOR.to_vec())?;
            }
        }
        let tagged = tx.get("office", "resource_schema")?.is_some();
        let mut data = serde_json::to_value(&*self).map_err(|_| Error::InvalidData)?;
        let trust = needs_trust_reader(tx)?;
        let (delivery, stages) = delivery_floor(tx)?;
        let features = reader_features(tx, trust, delivery, stages)?;
        let advanced = !features.is_null();
        if tagged
            || advanced
            || delivery
            || trust
            || tx.get("office", "resource_center")?.is_some()
            || tx.buckets()?.iter().any(|b| b.starts_with("office-group/"))
        {
            if !tagged {
                tx.put("office", "resource_schema", b"1".to_vec())?
            }
            let fields = data.as_object_mut().ok_or(Error::InvalidData)?;
            let serial = fields.remove("serial").ok_or(Error::InvalidData)?;
            if advanced {
                fields.insert("reader_features".into(), features);
            }
            fields.insert(
                if advanced {
                    "serial_features"
                } else if stages {
                    "serial_s79_stages"
                } else if delivery {
                    "serial_s79_delivery"
                } else if trust {
                    "serial_s79"
                } else {
                    "serial_s77"
                }
                .into(),
                serial,
            );
        }
        tx.put(
            "office",
            "v1",
            serde_json::to_vec(&data).map_err(|_| Error::InvalidData)?,
        )
    }
    fn snapshot(db: &impl Ledger) -> R<Self> {
        db.transact(|tx| Self::get(tx)).map_err(err)
    }
}

fn regular_root(home: &Path) -> R<()> {
    let md = fs::symlink_metadata(home).map_err(err)?;
    if !md.is_dir() || md.is_symlink() {
        return Err("运行根无效".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x400 != 0 {
            return Err("拒绝重解析点".into());
        }
    }
    Ok(())
}
fn init(home: &Path, mode: &str, root: &str, baseline: &str, port: u16, codex: &str) -> R<()> {
    if !matches!(mode, "pilot" | "selfhost")
        || !Path::new(root).is_absolute()
        || !Path::new(root).is_dir()
        || !Path::new(codex).is_absolute()
        || !Path::new(codex).is_file()
        || port < 1024
        || baseline.len() != 40
        || !baseline.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("init 参数无效".into());
    }
    let parent = home
        .parent()
        .ok_or("缺少本机运行区")?
        .canonicalize()
        .map_err(err)?;
    let root_path = Path::new(root).canonicalize().map_err(err)?;
    if parent.starts_with(root_path)
        || ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"]
            .iter()
            .filter_map(std::env::var_os)
            .filter_map(|s| PathBuf::from(s).canonicalize().ok())
            .any(|p| parent.starts_with(p))
    {
        return Err("运行目录须置于开发目录和同步区之外".into());
    }
    fs::create_dir(home).map_err(err)?;
    regular_root(home)?;
    let db = SqliteLedger::init(&home.join("ledger"), PROJECT).map_err(err)?;
    let cfg = Config {
        format: FORMAT,
        mode: mode.into(),
        root: root.into(),
        baseline: baseline.into(),
        port,
        codex: codex.into(),
        codex_digest: format!("{:x}", Sha256::digest(fs::read(codex).map_err(err)?)),
        access: secret()?,
    };
    for name in ["runs", "backups"] {
        fs::create_dir(home.join(name)).map_err(err)?;
    }
    let data = serde_json::to_vec_pretty(&cfg).map_err(err)?;
    save(&home.join("config.json"), &data)?;
    db.transact(|tx| {
        let mut state = Office::default();
        state.log(format!("建立 {mode} 运行区，基线 {}", &baseline[..10]));
        tx.put("office", "binding", Sha256::digest(&data).to_vec())?;
        state.put(tx)
    })
    .map_err(err)?;
    let entry = format!(
        r#"<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>工作流 · 本机入口</title><script>location.replace("{}/#connect={}")</script>"#,
        cfg.origin(),
        cfg.access
    );
    save(&home.join("打开工作台.html"), entry.as_bytes())?;
    println!("初始化完成 {} · {}", cfg.mode, cfg.origin());
    Ok(())
}
fn open(home: &Path) -> R<SqliteLedger> {
    regular_root(home)?;
    let db = SqliteLedger::open(&home.join("ledger"), PROJECT).map_err(err)?;
    let expected = Sha256::digest(fs::read(home.join("config.json")).map_err(err)?).to_vec();
    if db.transact(|tx| tx.get("office", "binding")).map_err(err)? != Some(expected) {
        return Err("运行环境绑定已改变，禁止启动".into());
    }
    resource_center::preflight(&db)?;
    db.transact(|tx| batches::pr_inbox::preflight(tx))
        .map_err(err)?;
    Ok(db)
}
struct FullBackup {
    name: String,
    head: Head,
    records: Vec<u8>,
    created: bool,
}

#[cfg(test)]
fn backup(db: &SqliteLedger, home: &Path) -> R<String> {
    Ok(write_backup(db, home)?.name)
}

fn write_backup(db: &SqliteLedger, home: &Path) -> R<FullBackup> {
    let head = db.head().map_err(err)?;
    let records = db.backup(None).map_err(err)?;
    let dir = home.join("backups");
    regular_root(&dir)?;
    let name = format!("snapshot-{}", head.revision);
    let dest = dir.join(&name);
    if !dest.exists() {
        fs::create_dir(&dest).map_err(err)?
    }
    regular_root(&dest)?;
    let meta = serde_json::to_vec(&head).map_err(err)?;
    let mut created = false;
    for (name, data) in [("records", records.as_slice()), ("head", meta.as_slice())] {
        let file = dest.join(name);
        match file.symlink_metadata() {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                save(&file, data)?;
                created = true;
            }
            Err(e) => return Err(err(e)),
        }
        if !retention::file_matches(&file, &[data])? {
            return Err("备份与原件不符".into());
        }
    }
    Ok(FullBackup {
        name,
        head,
        records,
        created,
    })
}
fn restore(home: &Path, seq: u64) -> R<()> {
    let dir = home.join("backups").join(format!("snapshot-{seq}"));
    regular_root(&dir)?;
    let head: Head =
        serde_json::from_slice(&fs::read(dir.join("head")).map_err(err)?).map_err(err)?;
    if head.revision != seq {
        return Err("备份版本不符".into());
    }
    let db = SqliteLedger::restore(
        &home.join("ledger"),
        PROJECT,
        head,
        &[&fs::read(dir.join("records")).map_err(err)?],
    )
    .map_err(err)?;
    Office::snapshot(&db)?;
    println!("已在新代次核验恢复，水位 {seq}");
    Ok(())
}
fn hidden(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    let _ = command;
}
pub fn run(a: Vec<String>) -> R<()> {
    if a.len() == 1 && matches!(a[0].as_str(), "-h" | "--help" | "-V" | "--version") {
        println!("{PRODUCT} {BUILD}");
        if matches!(a[0].as_str(), "-h" | "--help") {
            println!(
                "workflow init DIR pilot|selfhost ROOT BASELINE PORT CODEX\nworkflow start|status|backup DIR\nworkflow preview-retention|apply-retention DIR\nworkflow restore DIR REV\nworkflow filter DIR|--seat < query.json\nworkflow trust-validation DIR COMMIT < tools.json"
            );
        }
        return Ok(());
    }
    if a.len() < 2 {
        return Err(format!("{PRODUCT} · workflow --help"));
    }
    if a[0] == "filter" && a.len() == 2 {
        return filter_client::run(&a[1]);
    }
    let home = Path::new(&a[1]);
    if !home.is_absolute() {
        return Err("使用绝对运行路径".into());
    }
    match a[0].as_str() {
        "trust-validation" if a.len() == 3 => validation::prepare(home, &a[2]),
        "agent" if matches!(a.len(), 4 | 6) => {
            codex::agent(home, a[2].parse().map_err(err)?, &a[3], &a[4..])
        }
        "rebind-codex" | "revert-codex" => {
            codex_rebind::change(home, &a[2..], a[0] == "revert-codex")
        }
        "init" if a.len() == 7 => {
            init(home, &a[2], &a[3], &a[4], a[5].parse().map_err(err)?, &a[6])
        }
        "restore" if a.len() == 3 => restore(home, a[2].parse().map_err(err)?),
        "backup" => {
            let db = open(home)?;
            let snapshot = write_backup(&db, home)?;
            println!("{}", snapshot.name);
            retention::after_backup(home, &snapshot);
            Ok(())
        }
        "preview-retention" | "apply-retention" if a.len() == 2 => {
            let db = open(home)?;
            println!(
                "{}",
                retention::inspect(home, &db, a[0] == "apply-retention")?
            );
            Ok(())
        }
        "status" => {
            let db = open(home)?;
            let s = Office::snapshot(&db)?;
            let cfg = codex_rebind::effective(home, &db)?;
            println!(
                "{}",
                json!({"head":db.head().map_err(err)?.revision,"paused":s.paused,"tasks":s.items.len(),"backlog":s.backlog.len(),"build":BUILD,"codex":cfg.codex,"codex_digest":cfg.codex_digest})
            );
            Ok(())
        }
        "start" => {
            let exe = std::env::current_exe().map_err(err)?;
            loop {
                let mut child = Command::new(&exe);
                hidden(&mut child);
                let status = child.arg("serve").arg(home).status().map_err(err)?;
                if status.code() == Some(75) {
                    continue;
                }
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("宿主退出 {status}，保持停写并检查现场"))
                };
            }
        }
        "serve" => {
            let db = open(home)?;
            let cfg = codex_rebind::effective(home, &db)?;
            let again = web::serve(home, cfg, db)?;
            if again {
                std::process::exit(75)
            }
            Ok(())
        }
        _ => Err("未知命令或缺少参数".into()),
    }
}

#[cfg(test)]
mod delivery_reader_tests {
    use super::*;
    use workflow_store::MemoryLedger;

    #[test]
    fn incompatible_rank_capability_cannot_be_dropped_or_forged() {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            let mut s = Office::default();
            s.put(tx)?;
            tx.put("office", "priority_version", b"1".to_vec())?;
            assert!(Office::get(tx).is_err());
            s.put(tx)?;
            assert_eq!(Office::get(tx)?, s);
            let raw = tx.get("office", "v1")?.unwrap();
            let mut doc: Value = serde_json::from_slice(&raw).unwrap();
            assert!(doc.get("serial").is_none());
            doc["reader_features"]["features"] = json!(["unknown"]);
            tx.put("office", "v1", serde_json::to_vec(&doc).unwrap())?;
            assert!(Office::get(tx).is_err());
            tx.put("office", "v1", raw)?;
            tx.put("office", "priority_version", b"2".to_vec())?;
            assert!(Office::get(tx).is_err());
            Ok(())
        })
        .unwrap()
    }
    #[test]
    fn partial_delivery_restore_is_never_legacy() {
        let original = MemoryLedger::default();
        let checkpoint = original
            .transact(|tx| {
                let mut s = Office::default();
                tx.put("office", "implementation", b"{}".to_vec())?;
                s.put(tx)?;
                assert_eq!(Office::get(tx)?, s);
                tx.put("office", "delivery", b"{}".to_vec())?;
                assert!(Office::get(tx).is_err());
                s.put(tx)?;
                assert_eq!(Office::get(tx)?, s);
                tx.get("office", "v1")?.ok_or(Error::InvalidData)
            })
            .unwrap();
        for retained in [
            vec![],
            vec!["implementation"],
            vec!["delivery"],
            vec!["implementation", "delivery"],
        ] {
            let db = MemoryLedger::default();
            db.transact(|tx| {
                tx.put("office", "v1", checkpoint.clone())?;
                tx.put("office", "resource_schema", b"1".to_vec())?;
                for key in &retained {
                    tx.put("office", key, b"{}".to_vec())?;
                }
                assert_eq!(Office::get(tx).is_ok(), retained.len() == 2);
                Ok(())
            })
            .unwrap();
        }
    }
}
