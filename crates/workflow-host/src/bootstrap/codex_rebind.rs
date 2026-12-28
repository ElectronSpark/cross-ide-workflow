//! Cold-only, append-only changes to the effective CLI. Never edit the bootstrap
//! config, its binding, a reservation, or a receipt. Old readers must fail closed.
use super::*;

pub(super) const KEY: &str = "codex_rebind_v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    build: String,
    time: u64,
    head: u64,
    binding: Vec<u8>,
    previous: PathBuf,
    previous_digest: String,
    target: PathBuf,
    digest: String,
    revert: bool,
}

fn version(path: &Path) -> R<[u16; 4]> {
    let invalid = "必须为本机 WindowsApps 原包族 Codex CLI 固定路径";
    let text = path.to_str().ok_or(invalid)?;
    let number = text
        .strip_prefix(r"C:\Program Files\WindowsApps\OpenAI.Codex_")
        .and_then(|s| s.strip_suffix(r"_x64__2p2nqsd0c76g0\app\resources\codex.exe"))
        .ok_or(invalid)?;
    let mut parts = number.split('.');
    let mut result = [0; 4];
    for digit in &mut result {
        let field = parts.next().ok_or(invalid)?;
        *digit = field.parse::<u16>().map_err(|_| invalid)?;
        if field != digit.to_string() {
            return Err(invalid.into());
        }
    }
    if parts.next().is_some() {
        return Err(invalid.into());
    }
    Ok(result)
}

fn valid_digest(d: &str) -> bool {
    d.len() == 64
        && d.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn apply(cfg: &mut Config, path: &Path, digest: &str) -> R<()> {
    if !cfg!(windows)
        || cfg.mode != "selfhost"
        || cfg.port != 17836
        || !valid_digest(digest)
        || !valid_digest(&cfg.codex_digest)
        || version(path)? <= version(&cfg.codex)?
    {
        return Err("仅限本工程自托管实例，同包族升级及完整摘要".into());
    }
    cfg.codex = path.to_owned();
    cfg.codex_digest = digest.into();
    Ok(())
}

pub(super) fn effective(home: &Path, db: &SqliteLedger) -> R<Config> {
    let mut cfg = Config::load(home)?;
    let Some(bytes) = db.transact(|tx| tx.get("office", KEY)).map_err(err)? else {
        return Ok(cfg);
    };
    let change: Change = serde_json::from_slice(&bytes).map_err(err)?;
    if change.binding != Sha256::digest(fs::read(home.join("config.json")).map_err(err)?).to_vec()
        || change.head >= db.head().map_err(err)?.revision
    {
        return Err("换绑记录与原配置或水位冲突".into());
    }
    if !change.revert {
        apply(&mut cfg, &change.target, &change.digest)?;
    } else if cfg.codex != change.target || cfg.codex_digest != change.digest {
        return Err("撤销记录与原配置冲突".into());
    }
    Ok(cfg)
}

fn verify_file(path: &Path, digest: &str) -> R<()> {
    version(path)?;
    for parent in path.ancestors().skip(1) {
        regular_root(parent)?;
    }
    let bytes = codex::read_regular(path, 1024 * 1024 * 1024)
        .ok_or("目标程序缺失、不是常规文件或超过上限")?;
    if bytes.is_empty() || format!("{:x}", Sha256::digest(bytes)) != digest {
        return Err("目标程序摘要不符".into());
    }
    Ok(())
}

pub(super) fn change(home: &Path, args: &[String], revert: bool) -> R<()> {
    if args.len() != if revert { 5 } else { 6 } {
        return Err("需要 ROOT BASELINE HEAD CURRENT_SHA256 [NEW_EXE] TARGET_SHA256".into());
    }
    let original = Config::load(home)?;
    if !cfg!(windows)
        || original.mode != "selfhost"
        || original.port != 17836
        || Path::new(&original.root).canonicalize().map_err(err)?
            != Path::new(&args[0]).canonicalize().map_err(err)?
        || original.baseline != args[1]
        || args[1].len() != 40
        || !args[1].bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("不是预期项目、端口或建库基线".into());
    }
    let head = args[2].parse::<u64>().map_err(err)?;
    let db = open(home)?;
    let current = effective(home, &db)?;
    if head != db.head().map_err(err)?.revision
        || current.codex_digest != args[3].to_ascii_lowercase()
    {
        return Err("原水位或当前入口摘要已变化".into());
    }
    let mut target = original.clone();
    if revert {
        if current.codex == original.codex || original.codex_digest != args[4].to_ascii_lowercase()
        {
            return Err("撤销只允许还原最初登记的配置".into());
        }
    } else {
        target = current.clone();
        apply(
            &mut target,
            Path::new(&args[4]),
            &args[5].to_ascii_lowercase(),
        )?;
        if current.codex.try_exists().map_err(err)? {
            return Err("原入口仍在，禁止换绑".into());
        }
        verify_file(&target.codex, &target.codex_digest)?;
    }
    if engine::executor_seat(&db)?["state"] != "free" {
        return Err("执行席占用或状态不明".into());
    }
    let record = Change {
        build: BUILD.into(),
        time: now(),
        head,
        revert,
        binding: Sha256::digest(fs::read(home.join("config.json")).map_err(err)?).to_vec(),
        previous: current.codex,
        previous_digest: current.codex_digest,
        target: target.codex,
        digest: target.codex_digest,
    };
    let bytes = serde_json::to_vec(&record).map_err(err)?;
    db.transact(|tx| {
        let mut office = Office::get(tx)?;
        if !command_center::order_audit_ok(tx)?
            || office.native.order_locked("")
            || (office.native.recorded_scope().is_some() && office.native.expires() > now())
            || tx.get("office", "binding")?.as_ref() != Some(&record.binding)
        {
            return Err(Error::InvalidData);
        }
        tx.put("office", KEY, bytes)?;
        // Do not refresh Sprint clocks or mutate historical office log entries.
        office.write_revision(tx)
    })
    .map_err(err)?;
    println!(
        "{}",
        json!({"head":db.head().map_err(err)?.revision, "change":record})
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    const OLD: &str = r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0.0.0_x64__2p2nqsd0c76g0\app\resources\codex.exe";
    #[test]
    fn reject_lookalikes() {
        assert_eq!(version(Path::new(OLD)).unwrap(), [1, 0, 0, 0]);
        for bad in [
            OLD.replace("1.0", "01.0"),
            OLD.replace("1.0", "1.0.0"),
            OLD.replace("app", "app\\..\\app"),
            OLD.replace("2p2n", "2p2o"),
            OLD.replace("C:", "D:"),
            OLD.replace("1.0", "65536.0"),
        ] {
            assert!(version(Path::new(&bad)).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed WindowsApps CLI path and approved SHA256, never executes CLI"]
    fn cold_change_and_revert() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let root = std::env::current_dir().unwrap().display().to_string();
        let baseline = "a".repeat(40);
        let old_hash = "b".repeat(64);
        let path = std::env::var("KM_TEST_CODEX_PATH").unwrap();
        let hash = std::env::var("KM_TEST_CODEX_SHA256")
            .unwrap()
            .to_ascii_lowercase();
        let cfg = Config {
            format: FORMAT,
            mode: "selfhost".into(),
            root: root.clone(),
            baseline: baseline.clone(),
            port: 17836,
            codex: OLD.into(),
            codex_digest: old_hash.clone(),
            access: secret().unwrap(),
        };
        let bytes = serde_json::to_vec_pretty(&cfg).unwrap();
        save(&home.join("config.json"), &bytes).unwrap();
        let db = SqliteLedger::init(&home.join("ledger"), PROJECT).unwrap();
        db.transact(|tx| {
            tx.put("office", "binding", Sha256::digest(&bytes).to_vec())?;
            let mut s = Office {
                paused: true,
                ..Default::default()
            };
            s.log("evidence");
            s.put(tx)
        })
        .unwrap();
        let mut expected = Office::snapshot(&db).unwrap();
        let mut args = [
            root,
            baseline,
            "1".into(),
            old_hash.clone(),
            path.clone(),
            hash.clone(),
        ];
        assert!(change(home, &args, false).unwrap_err().contains("Busy"));
        drop(db);
        for (index, bad) in [
            (0, home.display().to_string()),
            (1, "e".repeat(40)),
            (2, "0".into()),
            (3, "f".repeat(64)),
            (4, OLD.into()),
            (4, path.replace("x64", "x86")),
            (5, "f".repeat(64)),
        ] {
            let mut negative = args.clone();
            negative[index] = bad;
            assert!(change(home, &negative, false).is_err());
        }
        change(home, &args, false).unwrap();
        assert!(change(home, &args, false).is_err());
        let db = open(home).unwrap();
        let new = effective(home, &db).unwrap();
        assert_eq!(new.codex, Path::new(&path));
        assert_eq!(new.codex_digest, hash);
        expected.revision += 1;
        assert_eq!(expected, Office::snapshot(&db).unwrap());
        assert_eq!(
            team::view(&db, &expected, "epoch", &new).unwrap()["gateway"]["codex_binding_sha256"],
            hash
        );
        assert_eq!(fs::read(home.join("config.json")).unwrap(), bytes);
        drop(db);
        args[2] = "2".into();
        args[3] = hash;
        args[4] = old_hash;
        change(home, &args[..5], true).unwrap();
        let db = open(home).unwrap();
        expected.revision += 1;
        assert_eq!(expected, Office::snapshot(&db).unwrap());
        assert_eq!(effective(home, &db).unwrap().codex, Path::new(OLD));
        assert_eq!(fs::read(home.join("config.json")).unwrap(), bytes);
        assert_eq!(db.head().unwrap().revision, 3);
    }
}
