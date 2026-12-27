//! S5c 单机隔离演练。入口自行创建夹具，不接收真实工程、账本或旧身份。
//! 交权由外部生命周期开关另行核准。这里始终没有派发或写回旧入口的路径。
use crate::{Fault, disk::regular};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

mod archive;
mod handoff;
mod intake;
mod tree;

type Check<T> = Result<T, Fault>;

fn ensure(ok: bool) -> Check<()> {
    ok.then_some(()).ok_or(Fault::Corrupt)
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

// 重开检查点时禁止 SQLite 隐式创建新库。
fn open(path: &Path, create: bool) -> Check<Connection> {
    if create {
        fs::File::create_new(path)?;
    }
    regular(path, false)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
    )?;
    Ok(db)
}

/// 每个判据都执行正向和拒绝路径，任一失败即停止。只返回脱敏计数。
pub fn exercise() -> Result<Vec<String>, String> {
    trial().map(|(summary, _)| summary)
}

/// 为交权互斥演练重新核对同一组合成输入。输出局部清单 SHA-256，不授予写权。
pub fn verified_manifest() -> Result<[u8; 32], String> {
    trial().map(|(_, digest)| digest)
}

fn trial() -> Result<(Vec<String>, [u8; 32]), String> {
    let tmp = tempfile::tempdir().map_err(|_| "S5c 临时目录不可用")?;
    let root = tmp.path();
    crate::disk::private(root).map_err(|_| "S5c 需要本机非同步临时目录")?;
    let intake = intake::run(root).map_err(|e| format!("A1 {e:?}"))?;
    let (tree, digest) = tree::run(root).map_err(|e| format!("D2 {e:?}"))?;
    let (review, watch) = handoff::run(root, &digest).map_err(|e| format!("D3/D5 {e:?}"))?;
    let archive = archive::run(root, &digest).map_err(|e| format!("D4 {e:?}"))?;
    let mut bytes = [0_u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).map_err(|_| "S5c 清单摘要无效")?;
    }
    Ok((vec![intake, tree, review, archive, watch], bytes))
}

#[cfg(test)]
mod tests {
    #[test]
    fn exercises_only_new_temporary_sources() {
        let (checks, digest) = super::trial().unwrap();
        assert_eq!(super::verified_manifest().unwrap(), digest);
        for (i, id) in ["A1", "D2", "D3", "D4", "D5"].into_iter().enumerate() {
            assert!(checks[i].starts_with(id));
        }
    }
}
