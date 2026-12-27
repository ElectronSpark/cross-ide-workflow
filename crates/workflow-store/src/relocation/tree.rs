//! 受控平面工作树。基线对象包、索引差异和工作区原始字节分开落地。
//! 只用自建 Git 仓库，屏蔽父工程、全局配置、模板和钩子。
use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
};
use workflow_application::domain::continuity::{
    ManifestCounts, ManifestRow, Mode, SourceItem, Treatment, Verification, check_manifest,
};

const BLOCK: usize = 4096;
const PUBLIC: &[u8] = b"# Synthetic template\n";
const EXPECTED: &[&str] = &[
    ".gitignore",
    "README.md",
    "mixed",
    "renamed",
    "bytes",
    "notes",
    "keep.tmp",
    "omit.tmp",
];

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Check<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).env_clear();
    for key in ["PATH", "SystemRoot", "TEMP", "TMP", "ComSpec"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00+0000")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00+0000")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            dir.parent()
                .ok_or(Fault::UnsafeLocation)?
                .join("empty-config"),
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    let sent = child.stdin.take().ok_or(Fault::Io)?.write_all(input);
    let result = child.wait_with_output()?;
    sent?;
    ensure(result.status.success())?;
    Ok(result.stdout)
}

fn init(dir: &Path) -> Check<()> {
    fs::create_dir(dir)?;
    git(
        dir,
        &[
            "init",
            "--template=",
            "--initial-branch=main",
            "--object-format=sha1",
        ],
        &[],
    )?;
    Ok(())
}

fn fixture(dir: &Path) -> Check<()> {
    init(dir)?;
    fs::write(dir.join(".gitignore"), "*.tmp\n")?;
    fs::write(dir.join("README.md"), PUBLIC)?;
    fs::write(dir.join("mixed"), "baseline\n")?;
    fs::write(dir.join("old"), "rename\n")?;
    fs::write(dir.join("deleted"), "gone\n")?;
    fs::write(dir.join("bytes"), [0, 1, 255])?;
    git(dir, &["add", "."], &[])?;
    git(dir, &["commit", "-m", "baseline"], &[])?;
    fs::rename(dir.join("old"), dir.join("renamed"))?;
    fs::remove_file(dir.join("deleted"))?;
    fs::write(dir.join("mixed"), "index\n")?;
    fs::write(dir.join("bytes"), [0, 2, 255])?;
    git(dir, &["add", "-A"], &[])?;
    fs::write(dir.join("mixed"), "working\r\n")?;
    fs::write(dir.join("notes"), "untracked\n")?;
    fs::write(dir.join("bytes"), vec![0x81; BLOCK * 3 + 1])?;
    fs::write(dir.join("keep.tmp"), "required\n")?;
    fs::write(dir.join("omit.tmp"), "cache\n")?;
    Ok(())
}

// 窄格式只允许单层 ASCII 文件，明确拒绝目录、链接、路径折叠和未声明项目。
fn files(dir: &Path, repo: bool) -> Check<BTreeMap<String, Vec<u8>>> {
    regular(dir, true)?;
    let mut found = BTreeMap::new();
    let mut folded = BTreeSet::new();
    for row in fs::read_dir(dir)? {
        let entry = row?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Fault::UnsafeLocation)?;
        if repo && name == ".git" {
            regular(&entry.path(), true)?;
            continue;
        }
        regular(&entry.path(), false)?;
        ensure(EXPECTED.contains(&name.as_str()) && folded.insert(name.to_ascii_lowercase()))?;
        found.insert(name, fs::read(entry.path())?);
    }
    Ok(found)
}

type Objects = BTreeMap<String, Vec<u8>>;

struct Plan {
    objects: Objects,
    proof: String,
    cache: String,
    clean: bool,
}
impl Plan {
    fn read(src: &Path, proof: &Path, clean: bool) -> Check<Self> {
        let mut data = files(src, true)?;
        ensure(data.len() == EXPECTED.len() && data["README.md"] == PUBLIC)?;
        regular(proof, false)?;
        let proof = hash(&fs::read(proof)?);
        ensure(proof == hash(b"controlled"))?;
        let cache = hash(&data.remove("omit.tmp").ok_or(Fault::Missing)?);
        // 所有被排除的来源仍绑定在清单上，不进入干净目标。
        let head = git(src, &["rev-parse", "HEAD"], &[])?;
        ensure(git(src, &["ls-files", "--unmerged"], &[])?.is_empty())?;
        let mut objects: Objects = data
            .into_iter()
            .map(|(k, v)| (format!("file/{k}"), v))
            .collect();
        objects.insert(
            "base".into(),
            git(src, &["pack-objects", "--stdout", "--revs"], &head)?,
        );
        objects.insert("head".into(), head);
        objects.insert(
            "index".into(),
            git(
                src,
                &["diff", "--cached", "--binary", "--full-index", "HEAD"],
                &[],
            )?,
        );
        Ok(Self {
            objects,
            proof,
            cache,
            clean,
        })
    }

    fn digest(&self) -> Check<String> {
        let rows: Vec<_> = self.objects.iter().map(|(k, v)| (k, hash(v))).collect();
        Ok(hash(&serde_json::to_vec(&(
            "v1",
            self.clean,
            &self.proof,
            &self.cache,
            rows,
        ))?))
    }

    fn included(&self, id: &str) -> bool {
        if self.clean {
            id == "file/README.md"
        } else {
            id != "cache"
        }
    }

    fn counts(&self, complete: bool) -> Check<ManifestCounts> {
        let mut sources = Vec::new();
        let mut rows = Vec::new();
        let digests: BTreeMap<_, _> = self
            .objects
            .iter()
            .map(|(id, data)| (id.as_str(), hash(data)))
            .collect();
        for id in self
            .objects
            .keys()
            .map(String::as_str)
            .chain(["proof", "cache"])
        {
            let keep = self.included(id);
            let reference = id == "proof";
            sources.push(SourceItem {
                id,
                required: keep,
                restricted: reference,
                depends: &[],
            });
            rows.push(ManifestRow {
                id,
                custodian: "fixture-owner",
                treatment: if keep {
                    Treatment::Include {
                        mode: if reference {
                            Mode::Reference
                        } else {
                            Mode::Copy
                        },
                        target_ref: id,
                        verification: complete.then_some(Verification {
                            evidence_ref: "candidate-readback",
                            digest: digests.get(id).map(String::as_str),
                        }),
                    }
                } else {
                    Treatment::Exclude {
                        reason: if self.clean {
                            "template allowlist"
                        } else {
                            "rebuildable cache"
                        },
                    }
                },
            });
        }
        check_manifest(&sources, &rows).map_err(|_| Fault::Corrupt)
    }

    fn selected(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        self.objects.iter().filter(|(k, _)| self.included(k))
    }

    fn verify(&self, src: &Path, target: &Path, proof: &Path) -> Check<()> {
        self.verify_target(src, target)?;
        // 目标不包含外部原件及排除项。验收时另核完整来源，防止续传后换证。
        ensure(Plan::read(src, proof, self.clean)?.digest()? == self.digest()?)
    }

    fn verify_target(&self, src: &Path, target: &Path) -> Check<()> {
        let actual = files(target, !self.clean)?;
        let expected: BTreeMap<_, _> = self
            .selected()
            .filter_map(|(key, data)| {
                key.strip_prefix("file/")
                    .map(|name| (name.to_owned(), data.clone()))
            })
            .collect();
        ensure(actual == expected)?;
        if !self.clean {
            for args in [
                &["rev-parse", "HEAD"][..],
                &["ls-files", "--stage", "-z"],
                &["status", "--porcelain=v1", "--untracked-files=all", "-z"],
                &["diff", "--binary"],
                &["diff", "--cached", "--binary"],
            ] {
                ensure(git(src, args, &[])? == git(target, args, &[])?)?;
            }
        }
        Ok(())
    }
}

// 一次校验一块。每块和断点同一条记录，重开后从头比对，并只补缺块。
fn transfer(db: &mut Connection, plan: &Plan, limit: usize) -> Check<(usize, Option<Objects>)> {
    let digest = plan.digest()?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS batch (id INTEGER PRIMARY KEY CHECK(id=1), digest TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS blocks (item TEXT, n INTEGER, data BLOB NOT NULL, PRIMARY KEY(item,n));"
    )?;
    tx.execute("INSERT OR IGNORE INTO batch VALUES (1,?)", [&digest])?;
    let bound: String = tx.query_row("SELECT digest FROM batch", [], |r| r.get(0))?;
    ensure(bound == digest)?;
    tx.commit()?;
    let mut result = BTreeMap::new();
    let (mut added, mut count) = (0, 0);
    for (name, source) in plan.selected() {
        let mut data = Vec::new();
        for (n, part) in source.chunks(BLOCK).enumerate() {
            let previous = db
                .query_row(
                    "SELECT data FROM blocks WHERE item=? AND n=?",
                    params![name, n],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            let bytes = if let Some(saved) = previous {
                saved
            } else {
                if added == limit {
                    return Ok((added, None));
                }
                db.execute("INSERT INTO blocks VALUES (?,?,?)", params![name, n, part])?;
                added += 1;
                db.query_row(
                    "SELECT data FROM blocks WHERE item=? AND n=?",
                    params![name, n],
                    |r| r.get(0),
                )?
            };
            ensure(bytes.len() == part.len() && hash(&bytes) == hash(part))?;
            data.extend(bytes);
            count += 1usize;
        }
        ensure(hash(&data) == hash(source))?;
        result.insert(name.clone(), data);
    }
    ensure(count == db.query_row("SELECT count(*) FROM blocks", [], |r| r.get::<_, usize>(0))?)?;
    Ok((added, Some(result)))
}

fn land(target: &Path, clean: bool, objects: &Objects) -> Check<()> {
    if clean {
        fs::create_dir(target)?;
    } else {
        init(target)?;
        git(target, &["unpack-objects"], &objects["base"])?;
        let head = std::str::from_utf8(&objects["head"])
            .map_err(|_| Fault::Corrupt)?
            .trim();
        ensure(head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()))?;
        git(target, &["update-ref", "HEAD", head], &[])?;
        git(target, &["read-tree", "HEAD"], &[])?;
        if !objects["index"].is_empty() {
            git(
                target,
                &["apply", "--cached", "--binary", "-"],
                &objects["index"],
            )?;
        }
    }
    for (id, data) in objects {
        if let Some(name) = id.strip_prefix("file/") {
            ensure(
                EXPECTED.contains(&name) && (!clean || (name == "README.md" && data == PUBLIC)),
            )?;
            let mut f = fs::File::create_new(target.join(name))?;
            f.write_all(data)?;
            f.sync_all()?;
        }
    }
    Ok(())
}

// 调用方持有映射互斥。执行时核对入队原件，拒绝在改址后沿旧意图写入任一目录。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mapping<'a> {
    version: u64,
    tree: &'a Path,
}

fn execute(
    queued: Mapping<'_>,
    active: Mapping<'_>,
    write: impl FnOnce(&Path) -> Check<()>,
) -> Check<()> {
    if queued != active {
        return Err(Fault::Gap);
    }
    write(queued.tree)
}

pub(super) fn run(root: &Path) -> Check<(String, String)> {
    let src = root.join("source");
    let proof = root.join("external");
    fixture(&src)?;
    fs::write(&proof, "controlled")?;
    let mut result = None;
    for (name, clean) in [("clean", true), ("local", false)] {
        let dest = root.join(name);
        let checkpoint = root.join(format!("{name}.sqlite"));
        let plan = Plan::read(&src, &proof, clean)?;
        let initial = plan.counts(false)?;
        let mut db = open(&checkpoint, true)?;
        let limit = if clean { 0 } else { 5 };
        let (first, partial) = transfer(&mut db, &plan, limit)?;
        ensure(first == limit && partial.is_none() && initial.pending > 0)?;
        drop(db);
        let resumed = Plan::read(&src, &proof, clean)?;
        let mut db = open(&checkpoint, false)?;
        let (more, data) = transfer(&mut db, &resumed, usize::MAX)?;
        let data = data.ok_or(Fault::Gap)?;
        land(&dest, clean, &data)?;
        resumed.verify(&src, &dest, &proof)?;
        ensure(transfer(&mut db, &resumed, 0)? == (0, Some(data)))?;
        let final_state = resumed.counts(true)?;
        ensure(
            final_state.pending == 0
                && final_state.total == final_state.verified + final_state.excluded,
        )?;
        if !clean {
            let queued = Mapping {
                version: 1,
                tree: &src,
            };
            let current = Mapping {
                version: 2,
                tree: &dest,
            };
            let filename = "late-intent";
            ensure(
                execute(queued, current, |dir| {
                    fs::File::create_new(dir.join(filename))?;
                    Ok(())
                }) == Err(Fault::Gap),
            )?;
            ensure(!src.join(filename).try_exists()? && !dest.join(filename).try_exists()?)?;
            execute(current, current, |dir| regular(&dir.join("notes"), false))?;
            ensure(
                first + more
                    == resumed
                        .selected()
                        .map(|(_, v)| v.len().div_ceil(BLOCK))
                        .sum::<usize>(),
            )?;
            result = Some((
                format!(
                    "D2 干净副本 1 件，局部清单 {} 件，验证 {}，排除 {}，续传新增 {more} 块，重跑新增 0",
                    final_state.total, final_state.verified, final_state.excluded
                ),
                resumed.digest()?,
            ));
        }
    }
    result.ok_or(Fault::Gap)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_checkpoint_and_source_drift_do_not_resume() {
        let mut plan = Plan {
            objects: BTreeMap::from([("file/bytes".into(), vec![3; BLOCK * 2])]),
            proof: "fixture".into(),
            cache: "fixture".into(),
            clean: false,
        };
        let mut db = Connection::open_in_memory().unwrap();
        assert_eq!(transfer(&mut db, &plan, 1).unwrap(), (1, None));
        plan.objects.get_mut("file/bytes").unwrap()[BLOCK] = 4;
        assert!(transfer(&mut db, &plan, 2).is_err());
        plan.objects.get_mut("file/bytes").unwrap()[BLOCK] = 3;
        db.execute("UPDATE blocks SET data=zeroblob(?)", [BLOCK])
            .unwrap();
        assert!(transfer(&mut db, &plan, 2).is_err());
    }

    #[test]
    fn existing_target_missing_unknown_and_changed_files_block_landing() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("target");
        let plan = Plan {
            objects: BTreeMap::from([("file/README.md".into(), PUBLIC.to_vec())]),
            proof: "fixture".into(),
            cache: "fixture".into(),
            clean: true,
        };
        land(&dest, true, &plan.objects).unwrap();
        assert!(land(&dest, true, &plan.objects).is_err());
        let empty = tmp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(plan.verify_target(tmp.path(), &empty).is_err());
        for path in ["README.md", "unknown"] {
            fs::write(dest.join(path), "edit").unwrap();
            assert!(plan.verify_target(tmp.path(), &dest).is_err());
            fs::write(dest.join("README.md"), PUBLIC).unwrap();
        }
        assert!(plan.verify_target(tmp.path(), tmp.path()).is_err());
    }

    #[test]
    fn evidence_and_exclusions_are_rechecked_after_transfer() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dest = tmp.path().join("candidate");
        let proof = tmp.path().join("proof");
        fixture(&src).unwrap();
        fs::write(&proof, b"controlled").unwrap();
        let plan = Plan::read(&src, &proof, true).unwrap();
        let selected = plan
            .selected()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        land(&dest, true, &selected).unwrap();
        plan.verify(&src, &dest, &proof).unwrap();
        fs::write(&proof, b"changed").unwrap();
        assert!(plan.verify(&src, &dest, &proof).is_err());
        fs::write(&proof, b"controlled").unwrap();
        fs::write(src.join("omit.tmp"), b"drift").unwrap();
        assert!(plan.verify(&src, &dest, &proof).is_err());
    }
}
