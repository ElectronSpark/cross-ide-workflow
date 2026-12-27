//! Explicit, bounded exercises. No access to a running workflow or real provider.
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let run = match args.as_slice() {
        [phase] if phase == "s5a" => workflow_application::resources::exercise(),
        [phase] if phase == "s5b" => workflow_host::integration::exercise(),
        [phase] if phase == "s5c" => workflow_store::relocation::exercise(),
        [phase] if phase == "s5d" => workflow_store::cutover::exercise(),
        _ => {
            eprintln!("usage: workflow-lab s5a|s5b|s5c|s5d");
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
