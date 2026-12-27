//! Read-only reconciliation of the S7.6a follow-ups. No delivery or approval inference.
use super::*;

// In docs/design/roadmap.md#followup order, requirement numbers 9 through 19.
// These are limits of the older evidence. The actual criteria come from the register.
const FOLLOWUPS: [(&str, &str, &str); 11] = [
    ("S4A-BOARD", "隔离 HTTP 看板并发检查", "s4a-acceptance.md"),
    ("S4B-EXT", "本机只读 MCP 摘要", "s4b-acceptance.md"),
    (
        "S4B-ROUTE",
        "正式 Codex 通道和单独的按岗取件演练",
        "s4b-acceptance.md、lab-checks.md",
    ),
    ("S5A-POOL", "隔离逻辑池与模拟额度", "s5a-acceptance.md"),
    ("S5B-BASE", "隔离 Git 样本", "s5b-acceptance.md"),
    ("S5C-MOVE", "合成工作树与迁移演练", "s5c-acceptance.md"),
    ("S5D-HANDOFF", "单机账本与合成业务交权", "s5d-acceptance.md"),
    ("S5D-DRILLS", "分阶段隔离复验", "lab-checks.md"),
    ("S6B-UI", "浏览器采样与合成反例", "s6b-acceptance.md"),
    (
        "S6C-REVERT",
        "隔离样式修复与语义差异拒绝",
        "s6c-acceptance.md",
    ),
    (
        "S7F",
        "维护规则与隔离控制器演练",
        "maintenance.md、lab-checks.md",
    ),
];
const GOALS: [u64; 7] = [1, 3, 4, 7, 10, 11, 12];

struct Originals<'a> {
    requirements: [&'a str; FOLLOWUPS.len()],
    goals: [&'a str; GOALS.len()],
}

// Public comparison fingerprints only. Never copy registration or job bodies into the catalog.
const ORIGINALS: Originals<'static> = Originals {
    requirements: [
        "beae430e3dfca8310884708646849630e426c81a5c1ba3e8be497845f587a7b5",
        "7b0e509b36f8faa99267fe50a2b48776a595d7bb8fc4ebb116bfb434e6af4dd9",
        "21c62bb1e222fb1813e7be2368a16eb71d77cd726d52ef369d6018e259c7a31e",
        "55b65619bdff8eed71bfe71162394c1f780c4a4c39a981eb0be33b46f29b2621",
        "4c9c86bffdde3835e7aada306c6d4c56b5186ddcf0f9ff68cb662e49c9199bbf",
        "c50fd8de5a3a4893e62af5d43669bd21547440f58bbf4a029c0f81ef98dbb1ca",
        "cd4acf7f9c79b72d01d738ce22d8de074ae1be8dbdfeef8bbf1f9b6d8dc10583",
        "63199bf676cfbb19a4bcd29b2276df4ab69376e91920db509aeea4bc8f00f94d",
        "65ab8fcf460ee431c412f66ed39269b7f1bfe0bdaae9ec42c7f8dd2580c1e1b5",
        "542772e72048cd0607cb4caf6eee9213a876516365749582b9c8c74d709f403d",
        "abc266f63fc0b08021dd76bae34ceb4c1de6678e8805448873a5b49cb36dd6e1",
    ],
    goals: [
        "581b1f1b845059768afdffdbf75f421a7db9ab31a00e6c15f6bb91d694a1a5d9",
        "1f9a47e7a65e029fe8339d66f95910df611f74921550a141aac0f03a4135acde",
        "7b8deea3e15265d1f753c823f611e43a4acfff1e2d92834dca19bef0921a2ddb",
        "1912a6795e0febaab288427d1f5ae8a1aee8a7209fb905d2b9c3f7aeb1301fa9",
        "a32a8507f3386f5292969c29d72e5c47dc56c2e9b459d71cfb781c3224544b85",
        "7e39e06098b0931d1c77f3dc5cfc6180bb9617ac98a8c3e9e0b46ac17aa72501",
        "882e777f0072f886acea9220754a9958d75b930db5a352acc2c2b46e03e67953",
    ],
};

fn digest(fields: impl Serialize) -> Result<String, Error> {
    let raw = serde_json::to_vec(&fields).map_err(|_| Error::InvalidData)?;
    Ok(format!("{:x}", Sha256::digest(raw)))
}

fn historical_scope(
    conditions: usize,
    proven: usize,
    deferred: bool,
    originals: usize,
) -> &'static str {
    if conditions == 0 || proven > conditions {
        "conflict"
    } else if deferred {
        "deferred"
    } else if originals == 0 {
        "unlinked"
    } else if proven == 0 {
        "missing"
    } else if proven < conditions {
        "partial"
    } else {
        "documented"
    }
}

fn requirement(
    records: &[Value],
    id: u64,
    source: &str,
    expected: &str,
) -> Result<&'static str, Error> {
    let mut candidates = records.iter().filter(|r| {
        r["id"] == id
            || r["source"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(source))
    });
    let Some(r) = candidates.next() else {
        return Ok("missing");
    };
    if candidates.next().is_some() || r["id"] != id || r["source"] != source {
        return Ok("conflict");
    }
    let Some(versions) = r["versions"].as_array().filter(|v| !v.is_empty()) else {
        return Ok("missing");
    };
    let v = &versions[0];
    // Recompute the exact Version::from_body tuple, not just its persisted digest.
    if v["revision"] != 1
        || versions.iter().skip(1).any(|other| other["revision"] == 1)
        || v["digest"] != expected
        || digest((
            id,
            source,
            1,
            &v["title"],
            &v["need"],
            &v["exclude"],
            &v["criteria"],
        ))? != expected
    {
        return Ok("conflict");
    }
    // Anything added to this design needs a separate review. A signed legacy job
    // cannot verify a follow-up, even if the IDs, wording and titles coincide.
    if versions.len() != 1
        || [
            "job",
            "proposal",
            "baseline",
            "disputed",
            "plan",
            "implementation",
        ]
        .iter()
        .any(|&k| !v[k].is_null())
    {
        return Ok("changed");
    }
    Ok("pending")
}

fn goal(s: &Office, links: &Links, id: u64, expected: &str) -> Result<&'static str, Error> {
    let mut candidates = s.items.iter().filter(|j| j.id == id);
    let Some(job) = candidates.next() else {
        return Ok("missing");
    };
    if candidates.next().is_some()
        || job.group != id
        || digest((id, job.group, &job.title, &job.detail))? != expected
    {
        return Ok("conflict");
    }
    Ok(
        if links.active.values().any(|groups| groups.contains(&id)) {
            "linked"
        } else {
            "unlinked"
        },
    )
}

impl Originals<'_> {
    fn review(
        &self,
        s: &Office,
        links: &Links,
        records: &[Value],
        mode: &str,
    ) -> Result<Value, Error> {
        let mut items = Vec::new();
        let mut counts = BTreeMap::from([
            ("pending", 0usize),
            ("changed", 0),
            ("missing", 0),
            ("conflict", 0),
        ]);
        let mut outcomes = BTreeMap::new();
        let mut found = false;
        for (i, (code, scope, evidence)) in FOLLOWUPS.iter().enumerate() {
            let id = 9 + i as u64;
            let source = format!("followup/{code}");
            let status = requirement(records, id, &source, self.requirements[i])?;
            // Each original has one follow-up condition. No earlier evidence verifies
            // this new condition. A changed record requires a fresh scope review.
            let conditions = usize::from(status != "conflict");
            let originals = usize::from(matches!(status, "pending" | "changed"));
            let outcome = historical_scope(conditions, 0, status == "changed", originals);
            *outcomes.entry(outcome).or_insert(0usize) += 1;
            found |= records.iter().any(|r| r["source"] == source);
            *counts.entry(status).or_default() += 1;
            items.push(json!({"id":id,"source":source,"revision":1,"scope":scope,
                "evidence":evidence,"status":status,"outcome":outcome}));
        }
        let mut goals = Vec::new();
        for (id, expected) in GOALS.into_iter().zip(self.goals) {
            let status = goal(s, links, id, expected)?;
            found |= matches!(status, "linked" | "unlinked");
            goals.push(json!({"id":id,"status":status}));
        }
        if !found {
            // An empty pilot or an unrelated project with coinciding numbers has no such backlog.
            return Ok(Value::Null);
        }
        Ok(
            json!({"mode":mode,"items":items,"total":items.len(),"counts":counts,
            "outcomes":outcomes,"goals":goals}),
        )
    }
}

pub(super) fn view(s: &Office, links: &Links, design: &Value, mode: &str) -> Result<Value, Error> {
    let records = design["records"].as_array().ok_or(Error::InvalidData)?;
    ORIGINALS.review(s, links, records, mode)
}

#[cfg(test)]
mod tests;
