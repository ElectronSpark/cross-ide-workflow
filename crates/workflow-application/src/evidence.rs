//! 原件为私有账本内的不可变二进制对象。先独立封存，再按摘要关联。
//! 不接受路径，未关联的对象不对端侧可见。
use super::*;
use sha2::{Digest, Sha256};

pub const MAX_OBJECT: usize = 4 * 1024 * 1024;

fn object_key(digest: &[u8; 32]) -> String {
    use std::fmt::Write;
    digest.iter().fold(String::with_capacity(64), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}
pub(crate) fn check(tx: &dyn Tx, digest: &[u8; 32]) -> Result<Vec<u8>, Error> {
    let bytes = tx
        .get("objects", &object_key(digest))?
        .ok_or(Error::MissingEvidence)?;
    if bytes.is_empty() || bytes.len() > MAX_OBJECT || Sha256::digest(&bytes)[..] != digest[..] {
        return Err(Error::InvalidData);
    }
    Ok(bytes)
}
pub(crate) fn verify(tx: &dyn Tx, action: &Action) -> Result<(), Error> {
    if tx.synthetic_digests() {
        return Ok(());
    }
    match action {
        Action::Update {
            change: Change::Submit { digest, .. },
            ..
        }
        | Action::TakeReview { digest, .. } => {
            check(tx, digest)?;
        }
        Action::Respond {
            binding, evidence, ..
        } => {
            check(tx, &binding.digest)?;
            check(tx, &evidence.digest)?;
        }
        _ => {}
    }
    Ok(())
}
impl<L: Ledger> Service<L> {
    /// 宿主专用。封存与关联之间发生故障可按同一内容再次封存。
    pub fn seal(&self, bytes: &[u8]) -> Result<[u8; 32], Error> {
        if bytes.is_empty() || bytes.len() > MAX_OBJECT {
            return Err(Error::InvalidData);
        }
        let digest = Sha256::digest(bytes).into();
        let key = object_key(&digest);
        self.0.transact(|tx| {
            if tx.get("objects", &key)?.is_none() {
                tx.put("objects", &key, bytes.to_vec())?;
            }
            if check(tx, &digest)? != bytes {
                return Err(Error::InvalidData);
            }
            Ok(())
        })?;
        self.0.transact(|tx| check(tx, &digest).map(|_| digest))
    }
    /// 仅供受信验收宿主核验原件，切勿直接作为端侧读取接口。
    pub fn verify_object(&self, digest: [u8; 32]) -> Result<usize, Error> {
        self.0
            .transact(|tx| check(tx, &digest).map(|bytes| bytes.len()))
    }
}
