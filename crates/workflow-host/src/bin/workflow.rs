//! 固定的本机启动入口。启动器只负责冷启动，业务状态全部由单写宿主持有。
#[path = "../bootstrap/mod.rs"]
mod bootstrap;
fn main() {
    if let Err(e) = bootstrap::run(std::env::args().skip(1).collect()) {
        eprintln!("workflow: {e}");
        std::process::exit(1);
    }
}
