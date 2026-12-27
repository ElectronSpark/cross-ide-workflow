//! A local installation gets one dedicated, revocable work seat. The project
//! contains only launch instructions. Credentials are rotated at every boot.
use super::*;

pub(super) const ACTOR: u64 = 40004;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    root: String,
    port: u16,
    actor: u64,
    epoch: String,
    seat: String,
}

#[derive(Default)]
pub(super) struct Link {
    digest: Option<String>,
    seen: u64,
    transport: &'static str,
    fault: bool,
    guard: u64,
}
impl Link {
    pub fn boot(home: &Path, cfg: &Config) -> Self {
        let mut link = Self::default();
        let path = home.join("antigravity.json");
        let load = || -> R<bool> {
            if !path.try_exists().map_err(err)? {
                return Ok(false);
            }
            let meta = fs::symlink_metadata(&path).map_err(err)?;
            if !meta.is_file() || meta.len() > 16384 {
                return Err("接入文件无效".into());
            }
            let data: Value =
                serde_json::from_slice(&fs::read(&path).map_err(err)?).map_err(err)?;
            if data == json!({"disabled":true}) {
                return Ok(false);
            }
            let b: Binding = serde_json::from_value(data).map_err(err)?;
            if !(b.actor == ACTOR
                && b.port == cfg.port
                && b.root == cfg.root
                && b.seat.len() == 64
                && b.epoch.len() == 24
                && b.seat
                    .bytes()
                    .chain(b.epoch.bytes())
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
            {
                return Err("本机岗位与工程不符".into());
            }
            Ok(true)
        };
        match load() {
            Ok(false) => (),
            Ok(true) => {
                if link.configure(home, cfg, true).is_err() {
                    link.fault = true
                }
            }
            Err(_) => link.fault = true,
        }
        link
    }
    pub fn change(
        &mut self,
        home: &Path,
        cfg: &Config,
        enabled: bool,
        guard: Option<u64>,
    ) -> R<Value> {
        if guard != Some(self.guard) {
            return Err("接入状态已变化，请刷新工作台".into());
        }
        self.configure(home, cfg, enabled)
    }
    fn configure(&mut self, home: &Path, cfg: &Config, enabled: bool) -> R<Value> {
        regular_root(home)?;
        let guard = self.guard.checked_add(1).ok_or("请重启工作台")?;
        let path = home.join("antigravity.json");
        let (data, digest) = if enabled {
            if !Path::new(&cfg.root).is_dir() || !Path::new(&cfg.root).is_absolute() {
                return Err("原工程根目录不可用".into());
            }
            let key = secret()?;
            let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
            let b = Binding {
                root: cfg.root.clone(),
                actor: ACTOR,
                port: cfg.port,
                seat: key,
                epoch: secret()?[..24].to_owned(),
            };
            (serde_json::to_value(&b).map_err(err)?, Some(digest))
        } else {
            (json!({"disabled":true}), None)
        };
        save(&path, &serde_json::to_vec(&data).map_err(err)?)
            .map_err(|_| "无法保存岗位接入状态，未改变现有授权")?;
        *self = Self {
            digest,
            guard,
            ..Self::default()
        };
        Ok(json!({"ok":true}))
    }
    pub fn accepts(&self, hash: &str) -> bool {
        self.digest.as_deref() == Some(hash)
    }
    pub fn observed(&mut self, bytes: &[u8]) {
        let Ok(payload) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if payload["area"] != "summary" {
            return;
        }
        self.transport = match payload["body"]["surface"].as_str() {
            Some("antigravity.stdio") => "stdio",
            Some("antigravity.local") => "local",
            _ => return,
        };
        self.seen = now()
    }
    pub fn render(&self, v: &mut Value) {
        let enabled = self.digest.is_some();
        let active = v["team"]["inbox"]["roles"].as_array().is_some_and(|roles| {
            roles
                .iter()
                .any(|r| r["role"] == ACTOR && r["active"] == true)
        });
        let connected = enabled && active && self.seen > 0 && now().saturating_sub(self.seen) < 300;
        let gate = &mut v["team"]["gateway"];
        gate["antigravity"] = json!({"actor":ACTOR,"enabled":enabled,"connected":connected,"last_seen":self.seen,"transport":self.transport,
            "active":active,"fault":self.fault,"guard":self.guard});
        if let Some(row) = gate["surfaces"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|r| r["name"] == "Antigravity"))
        {
            row["status"] = json!(if self.fault {
                "绑定异常"
            } else if !enabled {
                "未启用"
            } else if !active {
                "收件岗位未启用"
            } else if connected {
                "近期核验"
            } else {
                "等待接入"
            });
            row["detail"] = json!("本机岗位 40004 · MCP 或同权命令 · 只按岗取件，不自动派发");
        }
    }
}
