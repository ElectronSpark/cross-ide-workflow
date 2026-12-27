//! 存储端口只交给可信宿主。回调内不允许调用外部适配器。
use super::*;
use serde::{Serialize, de::DeserializeOwned};

pub type Row = (String, Vec<u8>);
pub trait Tx {
    fn lineage(&self) -> [u8; 16];
    fn revision(&self) -> u64;
    fn get(&self, bucket: &str, key: &str) -> Result<Option<Vec<u8>>, Error>;
    fn put(&mut self, bucket: &str, key: &str, value: Vec<u8>) -> Result<(), Error>;
    /// key 升序，after 为开区间。仅核验和导出时读全部。
    fn scan(&self, bucket: &str, after: Option<&str>, limit: usize) -> Result<Vec<Row>, Error>;
    fn buckets(&self) -> Result<Vec<String>, Error>;
    /// 只允许无持久状态的 S1 合成夹具提供虚构摘要。
    fn synthetic_digests(&self) -> bool {
        false
    }
}

pub trait Ledger {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error>;
    fn snapshot(&self) -> Result<Project, Error> {
        self.transact(|tx| {
            let mut commits: Vec<Commitment> =
                rows(tx, "commands")?.into_iter().map(|(_, c)| c).collect();
            commits.sort_by_key(|c| c.outcome.commit_seq);
            let mut all = BTreeMap::new();
            for b in tx.buckets()? {
                all.insert(b.clone(), tx.scan(&b, None, usize::MAX)?);
            }
            Ok(Project {
                revoked: rows(tx, "revoked")?
                    .into_iter()
                    .map(|(key, v)| Ok((ActorId(key.parse().map_err(|_| Error::InvalidData)?), v)))
                    .collect::<Result<_, Error>>()?,
                items: rows::<Item>(tx, "items")?
                    .into_iter()
                    .map(|(_, i)| (i.task(), i))
                    .collect(),
                events: rows(tx, "events")?.into_iter().map(|(_, e)| e).collect(),
                commits,
                all,
            })
        })
    }
}

/// 全量导出仅用于离线核验，业务命令不构建 Project。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Project {
    revoked: BTreeMap<ActorId, u64>,
    items: BTreeMap<TaskId, Item>,
    commits: Vec<Commitment>,
    events: Vec<Event>,
    all: BTreeMap<String, Vec<Row>>,
}
impl std::fmt::Debug for Project {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Project")
            .field("buckets", &self.all.keys())
            .field("commits", &self.commits.len())
            .field("events", &self.events.len())
            .finish()
    }
}
impl Project {
    pub fn revocations(&self) -> &BTreeMap<ActorId, u64> {
        &self.revoked
    }
    pub fn commitments(&self) -> &[Commitment] {
        &self.commits
    }
    pub fn events(&self) -> &[Event] {
        &self.events
    }
    pub fn get(&self, task: TaskId) -> Option<&Item> {
        self.items.get(&task)
    }
}
pub(crate) fn read<T: DeserializeOwned>(
    tx: &dyn Tx,
    bucket: &str,
    key: &str,
) -> Result<Option<T>, Error> {
    tx.get(bucket, key)?
        .map(|v| serde_json::from_slice(&v).map_err(|_| Error::InvalidData))
        .transpose()
}
pub(crate) fn write<T: Serialize + ?Sized>(
    tx: &mut dyn Tx,
    bucket: &str,
    key: &str,
    value: &T,
) -> Result<(), Error> {
    tx.put(
        bucket,
        key,
        serde_json::to_vec(value).map_err(|_| Error::InvalidData)?,
    )
}
pub(crate) fn rows<T: DeserializeOwned>(
    tx: &dyn Tx,
    bucket: &str,
) -> Result<Vec<(String, T)>, Error> {
    tx.scan(bucket, None, usize::MAX)?
        .into_iter()
        .map(|(key, v)| {
            Ok((
                key,
                serde_json::from_slice(&v).map_err(|_| Error::InvalidData)?,
            ))
        })
        .collect()
}
pub(crate) fn counter(tx: &dyn Tx, key: &str) -> Result<u64, Error> {
    Ok(read(tx, "counters", key)?.unwrap_or(0))
}
pub(crate) fn item(tx: &dyn Tx, task: TaskId) -> Result<Item, Error> {
    read(tx, "items", &key(task.0))?.ok_or(Error::UnknownTask)
}
pub(crate) fn key(n: u64) -> String {
    format!("{n:020}")
}
pub(crate) fn check_access(tx: &dyn Tx, caller: Caller) -> Result<(), Error> {
    if tx.get("revoked", &key(caller.actor.0))?.is_some() {
        return Err(Error::NotAuthorized);
    }
    Ok(())
}
pub(crate) fn check_write(tx: &dyn Tx, caller: Caller) -> Result<(), Error> {
    check_access(tx, caller)?;
    if tx.get("read_only", &key(caller.actor.0))?.is_some() {
        return Err(Error::NotAuthorized);
    }
    Ok(())
}
