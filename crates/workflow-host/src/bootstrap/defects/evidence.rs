use super::*;

fn digest(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_owned())
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0)
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    pub id: u64,
    pub job: u64,
    pub attempt: u64,
    pub run: u64,
    pub approval: u64,
    pub until: u64,
    pub passed: bool,
    commit: String,
    tree: String,
    runner: String,
    host: String,
    plan: String,
    candidate: String,
    review: String,
    test_program: String,
    test_input: String,
    test_output: String,
    test_cases: String,
    gui_program: String,
    gui_input: String,
    gui_output: String,
}

impl Proof {
    // A failed build, harness error or loss of isolation is not evidence
    // that the agreed counterexample was reproduced.
    pub fn read(r: &Value) -> Option<Self> {
        Self::read_at(r, now())
    }
    pub fn read_at(r: &Value, at: u64) -> Option<Self> {
        let until = number(&r["until"])?;
        if r["trusted"] != true
            || r["reclaimed"] != true
            || r["unchanged"] != true
            || r["revoked"] != false
            || !r["error"].is_null()
            || at >= until
            || r["ended"].as_u64()? >= until
            || r["ended"].as_u64()? < r["started"].as_u64()?
        {
            return None;
        }
        let passed = match r["status"].as_str()? {
            "passed" => true,
            "failed" => false,
            _ => return None,
        };
        let steps = r["steps"].as_array()?;
        let kinds = [
            "scope", "format", "test", "clippy", "build", "gui", "diff", "boundary", "cleanup",
        ];
        if steps.len() != kinds.len() {
            return None;
        }
        for (step, kind) in steps.iter().zip(kinds) {
            let ok = kind != "test" || passed;
            if step["kind"] != kind
                || step["plan"] != r["plan"]
                || step["passed"] != ok
                || step["code"] != if ok { 0 } else { 101 }
            {
                return None;
            }
        }
        let commit = r["commit"].as_str()?;
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let test = &steps[2];
        let gui = &steps[5];
        if test["cases"].as_object()?.is_empty() {
            return None;
        }
        Some(Self {
            id: number(&r["id"])?,
            job: number(&r["job"])?,
            attempt: number(&r["attempt"])?,
            run: number(&r["run"])?,
            approval: number(&r["approval"])?,
            until,
            passed,
            commit: commit.to_owned(),
            tree: digest(&r["tree"])?,
            runner: digest(&r["runner"])?,
            host: digest(&r["host"])?,
            plan: digest(&r["plan"])?,
            candidate: digest(&r["candidate"])?,
            review: digest(&r["review"])?,
            test_program: digest(&test["program"])?,
            test_input: digest(&test["input"])?,
            test_output: digest(&test["output"])?,
            test_cases: format!("{:x}", Sha256::digest(test["cases"].to_string())),
            gui_program: digest(&gui["program"])?,
            gui_input: digest(&gui["input"])?,
            gui_output: digest(&gui["output"])?,
        })
    }
    pub fn follows(&self, older: &Self) -> bool {
        self.id > older.id
            && self.approval > older.approval
            && self.job == older.job
            && self.commit != older.commit
            && self.tree != older.tree
            && self.plan != older.plan
            && self.test_program == older.test_program
            && self.gui_program == older.gui_program
            && self.runner == older.runner
            && self.host == older.host
            && ((self.run == older.run
                && self.attempt == older.attempt
                && self.candidate == older.candidate
                && self.review == older.review)
                || self.run > older.run && self.attempt > older.attempt)
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    pub proofs: BTreeMap<u64, Proof>,
    pub cases: BTreeMap<u64, Value>,
    pub unresolved: BTreeSet<u64>,
}

impl Catalog {
    pub fn load(tx: &dyn Tx, s: &Office) -> Result<Self, Error> {
        let mut c = Self::default();
        let jobs = s.items.iter().map(|j| j.id).collect::<BTreeSet<_>>();
        let sound = command_center::order_audit_ok(tx)?;
        for j in &s.items {
            if !sound || matches!(j.state.as_str(), "running" | "reviewing" | "uncertain") {
                c.unresolved.insert(j.id);
            }
        }
        for r in validation::verification_records(tx, 0)? {
            let job = number(&r["job"])
                .filter(|id| jobs.contains(id))
                .ok_or(Error::InvalidData)?;
            if matches!(r["status"].as_str(), Some("running" | "uncertain")) {
                c.unresolved.insert(job);
            }
            if let Some(proof) = Proof::read(&r) {
                c.cases.insert(proof.id, r["steps"][2]["cases"].clone());
                if c.proofs.insert(proof.id, proof).is_some() {
                    return Err(Error::InvalidData);
                }
            }
        }
        Ok(c)
    }
    pub fn check_cases(&self, proof: &Proof, original: &Original) -> R<()> {
        let cases = self.cases.get(&proof.id).ok_or("保护用例缺少原始结果")?;
        let key = |name: &str| format!("{:x}", Sha256::digest(name.as_bytes()));
        if original.guard == original.adjacent
            || cases[key(&original.guard)] != proof.passed
            || cases[key(&original.adjacent)] != true
        {
            return Err("请核对保护用例、相邻用例的完整测试名及其同次运行结果".into());
        }
        Ok(())
    }
    pub fn pending(&self, case: &Defect) -> bool {
        self.unresolved.contains(&case.original.job)
            || case.proofs().any(|r| self.proofs.get(&r.id) != Some(r))
    }
    pub fn proof(&self, id: u64) -> R<Proof> {
        self.proofs
            .get(&id)
            .cloned()
            .ok_or_else(|| "请选用可复核的受控运行，未决、撤权或边界异常不能作为证据".into())
    }
}
