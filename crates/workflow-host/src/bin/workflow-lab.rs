//! Explicit, bounded exercises. No access to a running workflow or real provider.
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let run = match args.as_slice() {
        [phase] if phase == "s5a" => workflow_application::resources::exercise(),
        _ => {
            eprintln!("usage: workflow-lab s5a");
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
