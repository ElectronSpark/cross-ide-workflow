//! 每笔非空事务一个序号。业务事件数、命令提交数均不能替代此水位。
use super::disk::Fault;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) type Change = (String, String, Vec<u8>);
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Head {
    pub lineage: [u8; 16],
    pub revision: u64,
    pub digest: [u8; 32],
}

impl Head {
    pub(crate) fn genesis(project: &str, lineage: [u8; 16]) -> Self {
        let digest = Sha256::new()
            .chain_update(b"workflow-s2/v1")
            .chain_update(lineage)
            .chain_update(project.as_bytes())
            .finalize()
            .into();
        Head {
            lineage,
            revision: 0,
            digest,
        }
    }
    pub(crate) fn advance(self, payload: &[u8]) -> Result<Self, Fault> {
        let revision = self.revision.checked_add(1).ok_or(Fault::Corrupt)?;
        let digest = Sha256::new()
            .chain_update(self.digest)
            .chain_update(revision.to_be_bytes())
            .chain_update(payload)
            .finalize()
            .into();
        Ok(Head {
            revision,
            digest,
            ..self
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Segment {
    pub base: Head,
    pub entries: Vec<(u64, String)>,
    pub tip: Head,
}

pub(crate) fn load(db: &Connection, base: Head, tip: Head) -> Result<Segment, Fault> {
    let mut stmt = db.prepare("SELECT seq,payload FROM journal WHERE seq>? ORDER BY seq")?;
    let entries = stmt
        .query_map([base.revision], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Segment { base, entries, tip })
}

impl Segment {
    /// 调用者在隔离事务内重放键值。无命令处理器、适配器或时钟。
    pub fn replay(
        &self,
        mut head: Head,
        mut apply: impl FnMut(Head, &str, Vec<Change>) -> Result<(), Fault>,
    ) -> Result<Head, Fault> {
        if head != self.base {
            return Err(Fault::Gap);
        }
        for (n, payload) in &self.entries {
            head = head.advance(payload.as_bytes())?;
            if head.revision != *n {
                return Err(Fault::Gap);
            }
            let values: Vec<Change> = serde_json::from_str(payload)?;
            if values.is_empty() {
                return Err(Fault::Corrupt);
            }
            apply(head, payload, values)?;
        }
        if head.revision != self.tip.revision {
            return Err(Fault::Gap);
        }
        if head != self.tip {
            return Err(Fault::Corrupt);
        }
        Ok(head)
    }
}

pub(crate) const UPSERT: &str = "INSERT INTO kv(bucket,k,v) VALUES (?1,?2,?3)
    ON CONFLICT(bucket,k) DO UPDATE SET v=excluded.v";
pub(crate) fn record(db: &Connection, head: Head, payload: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO journal(seq,payload) VALUES (?,?)",
        params![head.revision, payload],
    )?;
    let n = db.execute(
        "UPDATE meta SET seq=?,digest=? WHERE seq=? AND lineage=?",
        params![head.revision, head.digest, head.revision - 1, head.lineage],
    )?;
    if n != 1 {
        return Err(rusqlite::Error::StatementChangedRows(n));
    }
    Ok(())
}

/// 只有完整历史与独立锚点吻合，才能修复落后的键值投影。
pub(crate) fn verify(db: &Connection, zero: Head, witness: Head) -> Result<Head, Fault> {
    check(db, zero, witness, true)
}

/// 隔离副本必须精确命中目标，回读时不允许自行修复损坏。
pub(super) fn verify_copy(db: &Connection, zero: Head, trusted: Head) -> Result<(), Fault> {
    if check(db, zero, trusted, false)? != trusted {
        return Err(Fault::Gap);
    }
    Ok(())
}

fn check(db: &Connection, zero: Head, witness: Head, repair: bool) -> Result<Head, Fault> {
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" {
        return Err(Fault::Corrupt);
    }
    let head = db.query_row("SELECT lineage,seq,digest FROM meta WHERE id=1", [], |r| {
        Ok(Head {
            lineage: r.get(0)?,
            revision: r.get(1)?,
            digest: r.get(2)?,
        })
    })?;
    if head.lineage != zero.lineage {
        return Err(Fault::WrongProject);
    }
    if head.revision < witness.revision {
        return Err(Fault::Gap);
    }
    let mut projection = BTreeMap::new();
    let mut anchored = zero == witness;
    load(db, zero, head)?.replay(zero, |at, _, values| {
        if at == witness {
            anchored = true
        }
        for (b, k, v) in values {
            projection.insert((b, k), v);
        }
        Ok(())
    })?;
    if !anchored {
        return Err(Fault::Corrupt);
    }
    let mut stmt = db.prepare("SELECT bucket,k,v FROM kv ORDER BY bucket,k")?;
    let mut rows = stmt.query([])?;
    let mut equal = true;
    while let Some(row) = rows.next()? {
        let key = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
        if projection.get(&key) != Some(&row.get::<_, Vec<u8>>(2)?) {
            equal = false;
            break;
        }
    }
    drop(rows);
    let count: usize = db.query_row("SELECT count(*) FROM kv", [], |r| r.get(0))?;
    if !equal || count != projection.len() {
        if !repair {
            return Err(Fault::Corrupt);
        }
        db.execute("DELETE FROM kv", [])?;
        for ((b, k), v) in projection {
            db.execute(UPSERT, params![b, k, v])?;
        }
    }
    Ok(head)
}
