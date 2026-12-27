//! Trust roots are installed by local CLI only. Keep them out of the
//! workspace, office database, portable backups and public projections.
use super::*;
use std::{io::Read, sync::OnceLock};

#[derive(Clone, Copy)]
pub(in crate::bootstrap) struct Site<'a> {
    pub(in crate::bootstrap) home: &'a Path,
    pub(in crate::bootstrap) cfg: &'a Config,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Trust {
    home: String,
    config: String,
    pub(super) host: String,
    pub(super) manifest: Manifest,
}
fn host() -> R<String> {
    static HOST: OnceLock<R<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        std::env::current_exe()
            .and_then(fs::read)
            .map(|data| digest(&data))
            .map_err(err)
    })
    .clone()
}

impl Site<'_> {
    fn anchor(self) -> R<(PathBuf, String, String)> {
        regular_root(self.home)?;
        let home = self.home.canonicalize().map_err(err)?;
        let root = Path::new(&self.cfg.root).canonicalize().map_err(err)?;
        let parent = home.parent().ok_or(OFFLINE)?;
        if parent.starts_with(&root) || root.starts_with(&home) {
            return Err(OFFLINE.into());
        }
        let key = hash(&home)?;
        let config = hash((&root, &self.cfg.mode, &self.cfg.baseline, &self.cfg.access))?;
        Ok((parent.join(format!(".validation-{key}.json")), key, config))
    }
    pub(super) fn trust(self) -> R<Trust> {
        let (path, key, config) = self.anchor().map_err(|_| OFFLINE)?;
        let raw = codex::read_regular(&path, 128 * 1024).ok_or(OFFLINE)?;
        let trust: Trust = serde_json::from_slice(&raw).map_err(|_| OFFLINE)?;
        let m = &trust.manifest;
        if trust.home != key
            || trust.config != config
            || trust.host != host()?
            || m.project != PROJECT
            || m.schema != 1
            || m.steps != STEPS
            || (m.synthetic && self.cfg.mode != "pilot")
            || !hex(&m.commit, 40)
            || !hex(&m.tree, 64)
            || !hex(&m.runner, 64)
            || m.root
                != Path::new(&self.cfg.root)
                    .canonicalize()
                    .map_err(|_| OFFLINE)?
        {
            return Err(OFFLINE.into());
        }
        Ok(trust)
    }
}
impl Trust {
    pub(super) fn public(&self) -> Value {
        let m = &self.manifest;
        json!({"ready":true,"profile":PROFILE,"synthetic":m.synthetic,"commit":m.commit,
            "tree":m.tree,"runner":m.runner,"host":self.host,"steps":m.steps})
    }
    pub(super) fn verify(&self) -> R<()> {
        runner::verify(&self.manifest.root, &self.manifest)
            .map_err(|_| "核准提交、来源或本机受信工具已变化".to_string())
    }
    pub(super) fn plan(&self, scope: &str, attempt: u64, timeout: u64) -> R<String> {
        hash((self, PROFILE, scope, attempt, timeout))
    }
    pub(super) fn permits(&self, a: &Approval) -> bool {
        self.plan(&a.scope, a.attempt, a.timeout_secs).as_ref() == Ok(&a.plan)
            && self.host == a.host
            && self.manifest.commit == a.commit
            && self.manifest.tree == a.tree
            && self.manifest.runner == a.runner
            && self.manifest.steps == a.steps
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    synthetic: bool,
    paths: BTreeMap<String, PathBuf>,
}
pub(in crate::bootstrap) fn prepare(home: &Path, commit: &str) -> R<()> {
    if !hex(commit, 40) {
        return Err("请指定完整的小写 Git 提交号".into());
    }
    let cfg = Config::load(home)?;
    let site = Site { home, cfg: &cfg };
    let (path, key, config) = site.anchor()?;
    let mut raw = Vec::new();
    std::io::stdin()
        .take(65537)
        .read_to_end(&mut raw)
        .map_err(err)?;
    let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw);
    if raw.len() > 65536 {
        return Err("工具集合过大".into());
    }
    team::filter::strict(raw)?;
    let opts = if let Ok(opts) = serde_json::from_slice::<Options>(raw) {
        opts
    } else {
        Options {
            synthetic: cfg.mode == "pilot",
            paths: serde_json::from_slice(raw).map_err(|_| "工具路径清单无效")?,
        }
    };
    if opts.synthetic && cfg.mode != "pilot" {
        return Err("正式验证禁止合成工程".into());
    }
    let root = Path::new(&cfg.root).canonicalize().map_err(err)?;
    let manifest = runner::prepare(&root, commit, &opts.paths, opts.synthetic)?;
    if manifest.root != root
        || manifest.commit != commit
        || manifest.steps != STEPS
        || manifest.synthetic != opts.synthetic
        || manifest.schema != 1
        || manifest.project != PROJECT
    {
        return Err(OFFLINE.into());
    }
    let trust = Trust {
        home: key,
        config,
        host: host()?,
        manifest,
    };
    save(&path, &serde_json::to_vec(&trust).map_err(err)?)?;
    let confirmed = site.trust()?;
    if confirmed.manifest != trust.manifest {
        return Err(OFFLINE.into());
    }
    println!("{}", confirmed.public());
    Ok(())
}
