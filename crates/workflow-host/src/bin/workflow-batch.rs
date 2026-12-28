//! Versioned stdio protocol for a local Git adapter. No commands from PR text.
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use workflow_host::batch::{Batch, Observation, integrate, is_digest, verdict::verdict};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    batch: Batch,
    suite: String,
    version: u8,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultRow {
    prs: Vec<u64>,
    commit: Option<String>,
    merge: Option<bool>,
    test: Option<bool>,
    proof: String,
}
fn receive<T: serde::de::DeserializeOwned>() -> Result<T, &'static str> {
    let mut line = String::new();
    if io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|_| "missing response")?
        == 0
        || line.len() > 65536
    {
        return Err("invalid response");
    }
    serde_json::from_str(&line).map_err(|_| "invalid integration input")
}
fn send(v: Value) -> Result<(), &'static str> {
    println!("{v}");
    io::stdout().flush().map_err(|_| "cannot deliver")
}
fn execute() -> Result<(), &'static str> {
    let input: Start = receive()?;
    if input.version != 1 || !is_digest(&input.suite, 64) {
        return Err("bad profile");
    }
    let result = integrate(&input.batch, &input.suite, |ids| {
        send(json!({"probe":ids}))?;
        let r: ResultRow = receive()?;
        if r.prs != ids
            || (r.merge != Some(true) && r.test.is_some())
            || (ids.is_empty() && r.commit.as_ref() != Some(&input.batch.base))
        {
            return Err("wrong response");
        }
        let name = String::from("fixed");
        let checks = if r.merge == Some(true) {
            vec![(name.clone(), r.test)]
        } else {
            Vec::new()
        };
        let outcome = verdict(r.merge, Some(true), &checks, &[name]);
        Ok(Observation {
            prs: r.prs,
            outcome: outcome.to_string(),
            commit: r.commit,
            proof: r.proof,
        })
    })?;
    result.validate()?;
    send(json!({"id":result.id(),"report":result}))
}
fn main() -> std::process::ExitCode {
    match execute() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}
