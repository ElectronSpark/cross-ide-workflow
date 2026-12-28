//! No caller-supplied driver, page or URL. Match Git blobs against compiled fixtures.
use super::*;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const ORIGINAL: &str = include_str!("../../../../docs/design/index.html");
const EXPORT: &[u8] = include_bytes!("../../../../checks/gui_export.cjs");
const STYLE: &[u8] = include_bytes!("../../../../checks/gui_lab.cjs");
const MAPPING: &str = "topics:topics.map(t=>({topic:t,...notes[t]}))};";
const SWAP: &str = "\n const first=result.topics.find(row=>row.topic==='优先级');\n const second=result.topics.find(row=>row.topic==='抢占');\n [first.note,second.note]=[second.note,first.note];";
const FIX1: &str = "topics:topics.map(t=>({topic:t,vote:notes[t].vote,note:notes[t].note}))};";
const FIX2: &str = "topics:topics.map(topic=>({topic,...notes[topic]}))};";

pub fn frozen() {
    for (name, data) in [
        ("checks/gui_export.cjs", EXPORT),
        ("checks/gui_lab.cjs", STYLE),
        ("docs/design/index.html", ORIGINAL.as_bytes()),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(name);
        assert!(path.symlink_metadata().unwrap().is_file());
        assert_eq!(
            digest(fs::read(path).unwrap()),
            digest(data),
            "frozen input changed: {name}"
        );
    }
}

pub fn page(mode: &str) -> String {
    assert_eq!(ORIGINAL.matches(MAPPING).count(), 1);
    let replacement = match mode {
        "injected" => format!("{MAPPING}{SWAP}"),
        "first" => FIX1.into(),
        "second" => FIX2.into(),
        "recurrence" => format!("{FIX1}{SWAP}"),
        _ => panic!("unknown export fixture"),
    };
    ORIGINAL.replace(MAPPING, &replacement)
}

fn driver(name: &str, mode: &str) -> Command {
    let mut node = Command::new("node");
    node.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOME",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "NODE_PATH",
    ] {
        if let Some(v) = std::env::var_os(key) {
            node.env(key, v);
        }
    }
    node.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")
        .args([name, mode]);
    node
}
#[path = "interrupt.rs"]
mod interrupt;
pub use interrupt::stop_after_first;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
enum Stage {
    Replay,
    Independent,
    Observation,
}

#[derive(Serialize)]
struct Receipt {
    sequence: usize,
    stage: Stage,
    commit: String,
    source: String,
    exercised: String,
    mode: String,
    response: [u8; 32],
}

impl Receipt {
    fn observes(&self, review: &Self) -> bool {
        review.stage == Stage::Independent
            && self.stage == Stage::Observation
            && self.sequence == review.sequence + 1
            && self.matches(&review.commit, &review.mode)
    }

    fn matches(&self, commit: &str, mode: &str) -> bool {
        self.commit == commit
            && self.mode == mode
            && self.source == digest(page(mode))
            && self.exercised == self.source
    }
}

#[derive(Default)]
pub struct Matrix {
    pub plan: String,
    pub environment: String,
    pub input: String,
    pub red: String,
    pub green: String,
    receipts: Vec<Receipt>,
    detected: usize,
    injected: usize,
    normal: usize,
    false_alarm: usize,
    intermittent: usize,
    repeats: usize,
}

fn stable(slot: &mut String, value: &Value) {
    let hash = value.as_str().unwrap();
    assert!(hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()));
    if slot.is_empty() {
        *slot = hash.to_string();
    }
    assert_eq!(slot, hash);
}

impl Matrix {
    pub fn last_receipt(&self, commit: &str, mode: &str) -> [u8; 32] {
        let (last, earlier) = self.receipts.split_last().unwrap();
        assert!(last.matches(commit, mode));
        if mode == "second" {
            assert!(last.observes(earlier.last().unwrap()));
        }
        // Refuse both an earlier revision (including a passing one) and
        // a stale receipt for the same bytes on another commit.
        let stale = earlier
            .iter()
            .find(|r| {
                r.mode
                    == if mode == "second" {
                        "first"
                    } else {
                        "injected"
                    }
            })
            .unwrap();
        assert_ne!(stale.commit, commit);
        assert!(!stale.matches(commit, mode));
        assert!(!last.matches(&stale.commit, mode));
        hash(last)
    }
    fn samples(&mut self, values: &Value, normal: bool) {
        let samples = values.as_array().unwrap();
        let failed = samples.iter().filter(|v| !v.as_bool().unwrap()).count();
        if normal {
            self.normal += samples.len();
            self.false_alarm += failed;
        } else {
            self.injected += samples.len();
            self.detected += failed;
        }
        if failed > 0 && failed < samples.len() {
            self.intermittent += failed;
        }
    }
    pub fn report(&self, kind: &str) {
        println!(
            "matrix={kind} detected={}/{} false_alarm={}/{} intermittent={}/{} same_session_repeats={}",
            self.detected,
            self.injected,
            self.false_alarm,
            self.normal,
            self.intermittent,
            self.injected + self.normal,
            self.repeats
        );
    }
    // Every call uses a new browser, with fresh contexts even for repeated red samples.
    pub fn probe(&mut self, mode: &str, commit: &str, blob: &[u8]) -> Value {
        let stage = if matches!(mode, "first" | "second") {
            Stage::Independent
        } else {
            Stage::Replay
        };
        self.run(mode, commit, blob, stage)
    }

    pub fn observe(&mut self, mode: &str, commit: &str, blob: &[u8]) -> [u8; 32] {
        let before = self.receipts.len();
        let review = self.receipts.last().unwrap();
        assert!(review.matches(commit, mode) && review.stage == Stage::Independent);
        assert!(!review.observes(review), "missing post-merge probe");
        let observation = self.run(mode, commit, blob, Stage::Observation);
        assert_eq!(self.receipts.len(), before + 1);
        let review = &self.receipts[before - 1];
        let fresh = &self.receipts[before];
        assert!(fresh.observes(review));
        assert_eq!(review.response, fresh.response);
        assert_ne!(hash(review), hash(fresh));
        let accepts = |evidence: &Value| {
            evidence["probe"] == json!(fresh) && hash(&evidence["result"]) == fresh.response
        };
        let reused = json!({"probe": review, "result": observation["result"]});
        assert!(!accepts(&reused));
        assert!(accepts(&observation));
        println!(
            "commit={commit} independent={} observation={} stale=denied",
            review.sequence, fresh.sequence
        );
        hash(observation)
    }

    fn run(&mut self, mode: &str, commit: &str, blob: &[u8], stage: Stage) -> Value {
        let started = Instant::now();
        frozen();
        let style = mode.starts_with("--");
        let name = if style {
            "checks/gui_lab.cjs"
        } else {
            "checks/gui_export.cjs"
        };
        let node = driver(name, mode);
        let response = invoke(node, if style { &[] } else { blob });
        frozen();
        assert!(response.len() < 8192);
        let v: Value = serde_json::from_slice(&response).unwrap();
        stable(&mut self.plan, &v["test_plan_digest"]);
        stable(&mut self.environment, &v["environment_digest"]);
        if style {
            assert_eq!(v["schema"], "workflow-repair-proof-v1");
            assert_eq!(v["assertion"], "narrow-label-visible");
            assert_eq!(v["baseline_digest"], digest(BAD));
            assert_eq!(v["candidate_digest"], digest(GOOD));
            assert_eq!(v["red"], json!([false, false]));
            assert_eq!(v["green"], json!([true, true]));
            assert_eq!(v["controls"], json!([false, false]));
            assert_eq!(v["adjacent"], json!([true, true]));
            for key in ["red", "controls", "green", "adjacent"] {
                self.samples(&v[key], matches!(key, "green" | "adjacent"));
            }
            let expected = if mode == "--repair-proof" { BAD } else { GOOD };
            assert_eq!(digest(blob), digest(expected));
        } else {
            let pass = matches!(mode, "first" | "second");
            assert_eq!(v["schema"], "workflow-drill-export-v1");
            assert_eq!(v["assertion"], "feedback-topic-vote-note");
            assert_eq!(v["topics"], 38);
            assert_eq!(v["unreviewed"], 36);
            assert_eq!(v["drill"], mode);
            assert_eq!(v["script_digest"], digest(EXPORT));
            assert_eq!(v["source_digest"], digest(blob));
            assert_eq!(v["exercised_digest"], digest(page(mode)));
            assert_eq!(v["original_digest"], digest(ORIGINAL));
            stable(&mut self.input, &v["input_digest"]);
            assert_eq!(v["results"].as_array().unwrap().len(), 2);
            for (i, (width, height)) in [(320, 640), (1280, 800)].into_iter().enumerate() {
                let row = &v["results"][i];
                assert_eq!(row["width"], width);
                assert_eq!(row["height"], height);
                assert_eq!(row["passes"], json!([pass, pass]));
                assert_eq!(row["repeated"], pass);
                self.samples(&row["passes"], pass);
                self.repeats += usize::from(row["repeated"].as_bool().unwrap());
                stable(
                    if pass { &mut self.green } else { &mut self.red },
                    &row["download"],
                );
            }
            if pass {
                assert!(!self.red.is_empty() && self.red != self.green);
            }
            self.receipts.push(Receipt {
                sequence: self.receipts.len() + 1,
                stage,
                commit: commit.into(),
                source: digest(blob),
                exercised: v["exercised_digest"].as_str().unwrap().to_owned(),
                mode: mode.into(),
                response: hash(&v),
            });
        }
        println!(
            "browser commit={commit} blob={} mode={mode} elapsed_ms={} receipt={v}",
            digest(blob),
            started.elapsed().as_millis()
        );
        if style {
            v
        } else {
            json!({"probe":self.receipts.last().unwrap(), "result":v})
        }
    }
}
