//! Standalone inspector. No host startup or connection to an executor.
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] {
        println!(
            "workflow-recover inspect ABS_TRUSTED_MANIFEST ABS_VAULT\nworkflow-recover compare ABS_TRUSTED_MANIFEST ABS_VAULT ABS_STOPPED_HOME\nworkflow-recover rebuild ABS_TRUSTED_MANIFEST ABS_VAULT ABS_NEW_PRIVATE_DIRECTORY\nworkflow-recover drill ABS_REPORT"
        );
        return;
    }
    let answer = workflow_host::bootstrap::recovery::main_entry(&args).unwrap_or_else(
        |_| serde_json::json!({"covered":false,"transfer":false,"blocker":"invalid"}),
    );
    println!("{answer}");
    if answer["covered"] != true {
        std::process::exit(1)
    }
}
