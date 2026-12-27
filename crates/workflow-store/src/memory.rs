use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use workflow_application::{Error, Ledger, Row, Tx};

type Data = BTreeMap<String, BTreeMap<String, Vec<u8>>>;
#[derive(Default)]
struct State {
    revision: u64,
    data: Data,
}
pub struct MemoryLedger {
    state: Mutex<State>,
    lineage: [u8; 16],
    synthetic: bool,
}
impl Default for MemoryLedger {
    fn default() -> Self {
        static ID: AtomicU64 = AtomicU64::new(1);
        let n = ID.fetch_add(1, Ordering::Relaxed);
        Self {
            state: Mutex::default(),
            lineage: u128::from(n).to_be_bytes(),
            synthetic: false,
        }
    }
}
impl MemoryLedger {
    /// 保留 S1 的虚构摘要夹具。默认实现和磁盘实现均要求原件。
    pub fn synthetic() -> Self {
        Self {
            synthetic: true,
            ..Self::default()
        }
    }
}
struct Working<'a> {
    base: &'a State,
    db: &'a MemoryLedger,
    changes: Data,
}
impl Tx for Working<'_> {
    fn lineage(&self) -> [u8; 16] {
        self.db.lineage
    }
    fn revision(&self) -> u64 {
        self.base.revision
    }
    fn synthetic_digests(&self) -> bool {
        self.db.synthetic
    }
    fn get(&self, b: &str, k: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self
            .changes
            .get(b)
            .and_then(|m| m.get(k))
            .or_else(|| self.base.data.get(b)?.get(k))
            .cloned())
    }
    fn put(&mut self, b: &str, k: &str, v: Vec<u8>) -> Result<(), Error> {
        self.changes
            .entry(b.to_string())
            .or_default()
            .insert(k.to_string(), v);
        Ok(())
    }
    fn buckets(&self) -> Result<Vec<String>, Error> {
        Ok(self
            .base
            .data
            .keys()
            .chain(self.changes.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect())
    }
    fn scan(&self, b: &str, after: Option<&str>, limit: usize) -> Result<Vec<Row>, Error> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut found = BTreeMap::new();
        for map in [&self.base.data, &self.changes]
            .into_iter()
            .filter_map(|m| m.get(b))
        {
            found.extend(
                map.range::<str, _>((after.map_or(Unbounded, Excluded), Unbounded))
                    .take(limit),
            );
        }
        Ok(found
            .into_iter()
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }
}
impl Ledger for MemoryLedger {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        let mut state = self.state.lock().map_err(|_| Error::StoreUnavailable)?;
        let mut tx = Working {
            base: &state,
            db: self,
            changes: Data::new(),
        };
        let result = op(&mut tx)?;
        let changes = tx.changes;
        if !changes.is_empty() {
            state.revision = state
                .revision
                .checked_add(1)
                .ok_or(Error::SequenceExhausted)?;
            for (bucket, entries) in changes {
                state.data.entry(bucket).or_default().extend(entries);
            }
        }
        Ok(result)
    }
}
impl Ledger for &MemoryLedger {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        (*self).transact(op)
    }
}
