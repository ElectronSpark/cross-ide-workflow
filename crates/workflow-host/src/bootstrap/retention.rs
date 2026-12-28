//! Only prune exact full backups of the locked instance's own journal.
use super::*;
use serde::de::DeserializeOwned;
use std::io::{self, Read};
use std::path::Component;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    max_snapshots: usize,
}

#[derive(Default, Serialize)]
struct Report {
    max_snapshots: Option<usize>,
    kept: Vec<u64>,
    eligible: Vec<u64>,
    removed: Vec<u64>,
    problems: Vec<String>,
    deferred: usize,
}

pub(super) fn regular_file(path: &Path) -> R<fs::Metadata> {
    let info = path.symlink_metadata().map_err(err)?;
    if !info.is_file() || info.is_symlink() {
        return Err("文件类型不符或含符号链接".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err("文件含重解析点".into());
        }
    }
    Ok(info)
}

fn checked_root(path: &Path) -> R<()> {
    if path.components().any(|part| part == Component::ParentDir) {
        return Err("路径含上级跳转".into());
    }
    let absolute = std::path::absolute(path).map_err(err)?;
    for ancestor in absolute.ancestors() {
        regular_root(ancestor)?;
    }
    Ok(())
}

fn small_file<T: DeserializeOwned>(path: &Path) -> R<T> {
    if regular_file(path)?.len() > 4096 {
        return Err("配置或备份水位文件超限".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    if bytes.len() > 4096 {
        return Err("配置或备份水位文件超限".into());
    }
    serde_json::from_slice(&bytes).map_err(err)
}

fn policy(home: &Path) -> R<Option<Policy>> {
    let path = home.join("backup-retention.json");
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    checked_root(home)?;
    let policy: Policy = small_file(&path).map_err(|_| "备份保留配置无效")?;
    if !(3..=100).contains(&policy.max_snapshots) {
        return Err("max_snapshots 须在 3 至 100 之间".into());
    }
    Ok(Some(policy))
}

fn snapshot_revision(name: &str) -> Option<u64> {
    let sequence = name.strip_prefix("snapshot-")?.parse().ok()?;
    (name == format!("snapshot-{sequence}")).then_some(sequence)
}

fn scan(root: &Path, report: &mut Report) -> R<Vec<u64>> {
    let mut revisions = Vec::new();
    let mut malformed = 0;
    for entry in fs::read_dir(root).map_err(err)? {
        let name = entry.map_err(err)?.file_name();
        if let Some(sequence) = name.to_str().and_then(snapshot_revision) {
            revisions.push(sequence);
        } else if name.to_string_lossy().starts_with("snapshot-") {
            malformed += 1;
        }
    }
    if malformed != 0 {
        report
            .problems
            .push(format!("保留 {malformed} 个名称无效的快照条目"));
    }
    revisions.sort_unstable_by(|a, b| b.cmp(a));
    Ok(revisions)
}

fn consume(records: &[u8], offset: &mut usize, token: &[u8]) -> R<()> {
    if !records[*offset..].starts_with(token) {
        return Err("原全备格式未识别".into());
    }
    *offset += token.len();
    Ok(())
}

fn next<T: DeserializeOwned>(records: &[u8], offset: &mut usize) -> R<T> {
    let mut items = serde_json::Deserializer::from_slice(&records[*offset..]).into_iter();
    let item = items
        .next()
        .ok_or("原全备缺少记录")?
        .map_err(|_| "原全备记录无效")?;
    *offset += items.byte_offset();
    Ok(item)
}

fn tail(head: Head) -> R<String> {
    Ok(format!(
        "],\"tip\":{}}}",
        serde_json::to_string(&head).map_err(err)?
    ))
}

fn prefixes(records: &[u8], trusted: Head) -> R<Vec<(Head, usize)>> {
    let mut offset = 0;
    consume(records, &mut offset, b"{\"base\":")?;
    let mut at: Head = next(records, &mut offset)?;
    if at.revision != 0 || at.lineage != trusted.lineage {
        return Err("原全备水位与实例不符".into());
    }
    consume(records, &mut offset, b",\"entries\":[")?;
    // The export has already passed the ledger's full replay check. Index its
    // canonical byte boundaries without retaining decoded journal payloads.
    let mut heads = vec![(at, offset)];
    while !records[offset..].starts_with(b"]") {
        if at.revision != 0 {
            consume(records, &mut offset, b",")?;
        }
        let (n, payload): (u64, String) = next(records, &mut offset)?;
        if at.revision.checked_add(1) != Some(n) {
            return Err("原全备水位不连续".into());
        }
        let digest = Sha256::new()
            .chain_update(at.digest)
            .chain_update(n.to_be_bytes())
            .chain_update(payload.as_bytes())
            .finalize()
            .into();
        at = Head {
            revision: n,
            digest,
            ..at
        };
        heads.push((at, offset));
    }
    if at != trusted || &records[offset..] != tail(trusted)?.as_bytes() {
        return Err("原全备摘要与实例不符".into());
    }
    Ok(heads)
}

pub(super) fn file_matches(path: &Path, parts: &[&[u8]]) -> R<bool> {
    let length = parts
        .iter()
        .try_fold(0u64, |sum, part| sum.checked_add(part.len() as u64))
        .ok_or("文件长度超限")?;
    if regular_file(path)?.len() != length {
        return Ok(false);
    }
    let mut file = fs::File::open(path).map_err(err)?;
    let mut buffer = [0; 64 * 1024];
    for part in parts {
        for chunk in part.chunks(buffer.len()) {
            let read = &mut buffer[..chunk.len()];
            file.read_exact(read).map_err(err)?;
            if &*read != chunk {
                return Ok(false);
            }
        }
    }
    Ok(file.read(&mut buffer[..1]).map_err(err)? == 0)
}

pub(super) fn file_digest(path: &Path) -> R<[u8; 32]> {
    regular_file(path)?;
    let mut file = fs::File::open(path).map_err(err)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = file.read(&mut buffer).map_err(err)?;
        if size == 0 {
            return Ok(digest.finalize().into());
        }
        digest.update(&buffer[..size]);
    }
}

fn files(dir: &Path) -> R<[fs::Metadata; 2]> {
    regular_root(dir)?;
    let mut found = [false; 2];
    for entry in fs::read_dir(dir).map_err(err)? {
        match entry.map_err(err)?.file_name().to_str() {
            Some("head") => found[0] = true,
            Some("records") => found[1] = true,
            _ => return Err("快照目录含额外文件".into()),
        }
    }
    if !found.into_iter().all(|present| present) {
        return Err("快照不完整".into());
    }
    Ok([
        regular_file(&dir.join("head"))?,
        regular_file(&dir.join("records"))?,
    ])
}

fn verify(dir: &Path, expected: Head, prefix: &[u8]) -> R<()> {
    let head_bytes = serde_json::to_vec(&expected).map_err(err)?;
    if !file_matches(&dir.join("head"), &[&head_bytes]).map_err(|_| "快照水位文件无法核对")?
    {
        return Err("快照不属于实例当前提交历史".into());
    }
    // The host writes a canonical export. Alternate encodings are retained for manual review.
    if !file_matches(&dir.join("records"), &[prefix, tail(expected)?.as_bytes()])
        .map_err(|_| "快照记录无法核对")?
    {
        return Err("快照记录与实例前缀不符".into());
    }
    Ok(())
}

fn remove_snapshot(dir: &Path, original: &[fs::Metadata; 2]) -> R<()> {
    checked_root(dir)?;
    let current = files(dir)?;
    if current.iter().zip(original).any(|(a, b)| {
        a.permissions().readonly() || a.len() != b.len() || a.modified().ok() != b.modified().ok()
    }) {
        return Err("文件只读或验证后已改变".into());
    }
    fs::remove_file(dir.join("records")).map_err(|_| "无法删除已核记录文件")?;
    fs::remove_file(dir.join("head")).map_err(|_| "无法删除已核水位文件，需核对不完整快照")?;
    fs::remove_dir(dir).map_err(|_| "无法移除已清空目录，需保留并核对")?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Automatic,
    Preview,
    Apply,
}

fn run(root: &Path, policy: Policy, trusted: Head, records: &[u8], mode: Mode) -> R<Report> {
    checked_root(root)?;
    let mut report = Report {
        max_snapshots: Some(policy.max_snapshots),
        ..Report::default()
    };
    let revisions = scan(root, &mut report)?;
    if mode == Mode::Automatic && revisions.len() <= policy.max_snapshots {
        return Ok(report);
    }
    let heads = prefixes(records, trusted)?;
    for (index, sequence) in revisions.iter().copied().enumerate() {
        if mode == Mode::Automatic
            && (index >= policy.max_snapshots + 8 || !report.removed.is_empty())
        {
            report.deferred = revisions.len() - index;
            break;
        }
        let dir = root.join(format!("snapshot-{sequence}"));
        let candidate = usize::try_from(sequence)
            .ok()
            .and_then(|n| heads.get(n))
            .copied();
        let (Some((expected, offset)), Ok(info)) = (candidate, files(&dir)) else {
            report
                .problems
                .push(format!("保留 snapshot-{sequence}，水位、目录或文件不符"));
            continue;
        };
        if let Err(reason) = verify(&dir, expected, &records[..offset]) {
            report
                .problems
                .push(format!("保留 snapshot-{sequence}，{reason}"));
            continue;
        }
        if report.kept.len() < policy.max_snapshots {
            report.kept.push(sequence);
            continue;
        }
        report.eligible.push(sequence);
        if mode != Mode::Preview {
            match remove_snapshot(&dir, &info) {
                Ok(()) => report.removed.push(sequence),
                Err(reason) => report
                    .problems
                    .push(format!("snapshot-{sequence} 未完成轮换，{reason}")),
            }
        }
    }
    Ok(report)
}

pub(super) fn inspect(home: &Path, db: &SqliteLedger, apply: bool) -> R<Value> {
    let Some(policy) = policy(home)? else {
        return Ok(json!({"max_snapshots":null,"message":"本实例未配置备份保留策略"}));
    };
    let trusted = db.head().map_err(err)?;
    let records = db.backup(None).map_err(err)?;
    let mode = if apply { Mode::Apply } else { Mode::Preview };
    let report = run(&home.join("backups"), policy, trusted, &records, mode)?;
    serde_json::to_value(report).map_err(err)
}

pub(super) fn after_backup(home: &Path, backup: &FullBackup) {
    if !backup.created {
        return;
    }
    let result = policy(home).and_then(|policy| {
        policy
            .map(|limit| {
                run(
                    &home.join("backups"),
                    limit,
                    backup.head,
                    &backup.records,
                    Mode::Automatic,
                )
            })
            .transpose()
    });
    match result {
        Ok(Some(report)) => {
            for problem in report.problems {
                eprintln!("备份保留策略：{problem}");
            }
            if report.deferred != 0 {
                eprintln!(
                    "备份保留策略：本轮仍有 {} 个条目待核，请在停机后预览并按需办理历史轮换",
                    report.deferred
                );
            }
        }
        Ok(None) => {}
        Err(reason) => eprintln!("备份保留策略未完成：{reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(home: &Path) -> SqliteLedger {
        fs::create_dir_all(home.join("backups")).unwrap();
        SqliteLedger::init(&home.join("ledger"), PROJECT).unwrap()
    }

    fn take_snapshot(home: &Path, db: &SqliteLedger, value: u8) -> FullBackup {
        db.transact(|tx| tx.put("fixture", "value", vec![value]))
            .unwrap();
        write_backup(db, home).unwrap()
    }

    fn configure(home: &Path) {
        fs::write(
            home.join("backup-retention.json"),
            br#"{"max_snapshots":3}"#,
        )
        .unwrap();
    }

    #[test]
    fn automatic_retention_requires_configuration_and_new_complete_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let db = fixture(home);
        for i in 1..=4 {
            let snapshot = take_snapshot(home, &db, i);
            after_backup(home, &snapshot);
        }
        let root = home.join("backups");
        assert!(root.join("snapshot-1").is_dir());
        configure(home);
        let same = write_backup(&db, home).unwrap();
        assert!(!same.created);
        after_backup(home, &same);
        assert!(root.join("snapshot-1").is_dir());
        let next = take_snapshot(home, &db, 5);
        after_backup(home, &next);
        assert!(!root.join("snapshot-2").exists());
        assert!(root.join("snapshot-1").exists());
        for i in 3..=5 {
            assert!(root.join(format!("snapshot-{i}")).is_dir());
        }
        assert_eq!(db.head().unwrap(), next.head);
    }

    #[test]
    fn preview_and_apply_exclude_damaged_foreign_and_unexpected_entries() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("primary");
        let db = fixture(&home);
        let root = home.join("backups");
        for i in 1..=8 {
            take_snapshot(&home, &db, i);
        }
        configure(&home);
        let other = temp.path().join("foreign");
        let other_db = fixture(&other);
        for i in 1..=2 {
            take_snapshot(&other, &other_db, i);
        }
        for file in ["head", "records"] {
            fs::copy(
                other.join("backups/snapshot-2").join(file),
                root.join("snapshot-2").join(file),
            )
            .unwrap();
        }
        fs::write(root.join("snapshot-3/extra"), b"keep").unwrap();
        fs::write(root.join("snapshot-4/records"), b"damaged").unwrap();
        fs::create_dir(root.join("snapshot-005")).unwrap();
        fs::write(root.join("receipt-original"), b"original receipt").unwrap();

        let preview = inspect(&home, &db, false).unwrap();
        assert_eq!(preview["kept"], json!([8, 7, 6]));
        assert_eq!(preview["eligible"], json!([5, 1]));
        assert_eq!(preview["removed"], json!([]));
        assert_eq!(preview["problems"].as_array().unwrap().len(), 4);
        assert!(root.join("snapshot-5/records").is_file());

        let tip = db.head().unwrap();
        let applied = inspect(&home, &db, true).unwrap();
        assert_eq!(applied["removed"], json!([5, 1]));
        for name in ["snapshot-2", "snapshot-3", "snapshot-4", "snapshot-005"] {
            assert!(root.join(name).is_dir());
        }
        assert!(!root.join("snapshot-1").exists());
        assert!(!root.join("snapshot-5").exists());
        assert_eq!(
            fs::read(root.join("receipt-original")).unwrap(),
            b"original receipt"
        );
        assert_eq!(db.head().unwrap(), tip);
    }

    #[test]
    fn invalid_configuration_preserves_backups() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let db = fixture(home);
        for i in 1..=4 {
            take_snapshot(home, &db, i);
        }
        for config in [
            br#"{"max_snapshots":2}"#.as_slice(),
            br#"{"max_snapshots":101}"#,
            br#"{"max_snapshots":3,"max_snapshots":4}"#,
            br#"{"max_snapshots":3,"delete_tree":true}"#,
        ] {
            fs::write(home.join("backup-retention.json"), config).unwrap();
            assert!(inspect(home, &db, true).is_err());
            assert!(home.join("backups/snapshot-1").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_preserved_and_never_pruned_through() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("primary");
        let db = fixture(&home);
        for i in 1..=5 {
            take_snapshot(&home, &db, i);
        }
        configure(&home);
        let root = home.join("backups");
        let original = root.join("snapshot-1/records");
        let outside = temp.path().join("original-records");
        fs::rename(&original, &outside).unwrap();
        symlink(&outside, &original).unwrap();
        assert_eq!(inspect(&home, &db, true).unwrap()["removed"], json!([2]));
        assert!(original.is_symlink());
        assert!(outside.is_file());
        let alias = temp.path().join("linked-root");
        symlink(&home, &alias).unwrap();
        assert!(inspect(&alias, &db, true).is_err());
    }
}
