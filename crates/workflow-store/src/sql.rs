use super::{
    SqliteLedger,
    journal::{self, Change, Head, UPSERT},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use workflow_application::{Error, Ledger, Row, Tx};

struct Working<'a> {
    db: &'a Connection,
    head: Head,
    writes: Vec<Change>,
}
fn fault(_: rusqlite::Error) -> Error {
    Error::StoreUnavailable
}
impl Tx for Working<'_> {
    fn lineage(&self) -> [u8; 16] {
        self.head.lineage
    }
    fn revision(&self) -> u64 {
        self.head.revision
    }
    fn get(&self, b: &str, k: &str) -> Result<Option<Vec<u8>>, Error> {
        self.db
            .query_row("SELECT v FROM kv WHERE bucket=? AND k=?", [b, k], |r| {
                r.get(0)
            })
            .optional()
            .map_err(fault)
    }
    fn put(&mut self, b: &str, k: &str, v: Vec<u8>) -> Result<(), Error> {
        self.db.execute(UPSERT, params![b, k, &v]).map_err(fault)?;
        self.writes.push((b.into(), k.into(), v));
        Ok(())
    }
    fn buckets(&self) -> Result<Vec<String>, Error> {
        self.db
            .prepare("SELECT DISTINCT bucket FROM kv ORDER BY bucket")
            .map_err(fault)?
            .query_map([], |r| r.get(0))
            .map_err(fault)?
            .collect::<Result<_, _>>()
            .map_err(fault)
    }
    fn scan(&self, b: &str, after: Option<&str>, limit: usize) -> Result<Vec<Row>, Error> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .prepare(
                "SELECT k,v FROM kv WHERE bucket=?1 AND (?2 IS NULL OR k>?2) ORDER BY k LIMIT ?3",
            )
            .map_err(fault)?
            .query_map(params![b, after, limit], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(fault)?
            .collect::<Result<_, _>>()
            .map_err(fault)
    }
}

impl Ledger for SqliteLedger {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        let mut book = self.state.lock().map_err(|_| Error::CommitUnknown)?;
        if book.uncertain {
            return Err(Error::CommitUnknown);
        }
        let head = book.head;
        let tx = book
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fault)?;
        let mut working = Working {
            db: &tx,
            head,
            writes: vec![],
        };
        let value = op(&mut working)?;
        if working.writes.is_empty() {
            return Ok(value);
        }
        let payload = serde_json::to_string(&working.writes).map_err(|_| Error::InvalidData)?;
        let next = head
            .advance(payload.as_bytes())
            .map_err(|_| Error::SequenceExhausted)?;
        journal::record(&tx, next, &payload).map_err(fault)?;
        // SQLite COMMIT 成功但独立锚点未落盘也不能向外部调用者交还执行权。
        // 预写待核标记。若进程在 SQLite 落盘后、更新锚点前退出，旧备份不得越过原库对账。
        if self.prepare(head, next).is_err() {
            drop(tx);
            book.uncertain = true;
            return Err(Error::CommitUnknown);
        }
        if tx.commit().is_err() || self.publish(next).is_err() {
            book.uncertain = true;
            return Err(Error::CommitUnknown);
        }
        book.head = next;
        Ok(value)
    }
}
impl Ledger for &SqliteLedger {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        (*self).transact(op)
    }
}
