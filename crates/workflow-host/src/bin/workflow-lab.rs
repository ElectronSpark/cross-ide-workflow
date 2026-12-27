//! Explicit, bounded exercises. No access to a running workflow or real provider.
#[path = "workflow-lab/diagnostics.rs"]
mod diagnostics;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let run = match args.as_slice() {
        [phase] if phase == "s5a" => workflow_application::resources::exercise(),
        [phase] if phase == "s5b" => workflow_host::integration::exercise(),
        [phase] if phase == "s5c" => workflow_store::relocation::exercise(),
        [phase] if phase == "s5d" => workflow_store::cutover::exercise(),
        [phase] if phase == "s6a" => workflow_application::maintenance::exercise(),
        [phase] if phase == "s6b" => diagnostics::exercise(),
        [phase] if phase == "s6c" => workflow_host::remediation::exercise(),
        _ => {
            eprintln!("usage: workflow-lab s5a|s5b|s5c|s5d|s6a|s6b|s6c");
            return ExitCode::from(2);
        }
    };
    match run {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("{}: {reason}", args[0]);
            ExitCode::FAILURE
        }
    }
}
