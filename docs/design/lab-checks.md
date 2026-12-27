# 从工作台派单到隔离复验

[路线图及各阶段命令](roadmap.md) · [交权验收](s5d-acceptance.md) · [实际评审页回归](gui-export.md) · [样式修复与回退](s6c-acceptance.md)

## 如何判断任务已被领取

本轮在已绑定的 Antigravity 图形工程中试了两条路径。内容均为合成反例，原工作台未切换版本。切换前等其他工程的前台回合结束。没有替其他会话确认权限、修改订阅或启用后台唤醒。

| 路径 | 做法 | 判据和本次结果 |
| --- | --- | --- |
| 直接交办 | 在框架的图形会话中请求审阅候选交权 | Gemini 返回空领取推进提交水位、旧水位拒绝交权、追平后仍受停令约束等断言。只将其用作审阅意见 |
| 工作台按岗投递 | 工作台先发一项需要取件的设备仲裁题。图形会话获准后经项目 MCP 握手、查收件、按号领取、查原回执和重读收件 | 投递后未取件。图形端操作后工作台同号收件变为已取，路径为 stdio。图形端报告原号已找到且获准登记，并给出单持有者、迟到释放、重复扣费和栅栏递增的反例 |

两条路径共用一次明确的图形指令。工作台投递本身不唤醒 IDE。未在后台向模型自动派发，也没有证据支持把近期握手当作持续在线。订阅到期、账号受限或出现额外付费要求时停止使用该端，先对账已有收件。不可用时不代其提交回执。

## 分支交叉复核

- **资源、换代与下一单**　[联合回归](../../crates/workflow-host/tests/cutover_pool.rs)使用 SQLite 实际重开。第一次切换因费用未决被拒，第二次因释放未确认被拒，第三次核实释放后成功。核对旧票、迟到计费与后继领取。
- **治理与维护**　业务与维护竞争逻辑席位。撤权前未发送的预留须由独立岗核准清理。已经发出的未知操作只能按原号对账。复验代码见[控制器](../../crates/workflow-application/src/maintenance/control.rs)。
- **界面和修复**　[浏览器诊断](s6b-acceptance.md)与[修复演练](s6c-acceptance.md)使用相同驱动。真实评审页的错配反例另用内存副本注入。Git 演练只操作新临时仓库。复发时保留旧记录，回退只撤授权差异。
- **证据边界**　子进程重启、无头 Chrome、真实文件与 Git、合成授权和逻辑时钟分别报告。隔离上下文的新进程不替代独立人员签认。各阶段测试不能合并计为三轮贯穿实操全部通过。尚未核定生产维护成本或恢复时限。

## 本地复验

使用 Rust 2024 工具链、本机 Git 和独立目标目录。GUI 部分另需 Node.js、本机 Chrome 及能通过模块解析找到的 Playwright。若测试运行时单独安装，在当前进程设置 `NODE_PATH`。未安装这些依赖的机器可以只运行 Rust 测试。浏览器进程启动失败须保留为未通过。

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo test --workspace --locked
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo build --locked -p workflow-host --bin workflow-lab
foreach ($phase in 's5a','s5b','s5c','s5d','s6a','s6b','s6c') {
    & "$env:CARGO_TARGET_DIR/debug/workflow-lab.exe" $phase
    if ($LASTEXITCODE) { throw "验收未通过 $phase" }
}
node checks/gui_export.cjs
~~~

## 仍保持关闭的能力

本轮未对运行中的 Web 服务做热切换，没有搬迁业务库或旧工作树，未连接真实资源控制器，未更改模型额度。额外的自动计划、真实发布、生产自动修复和桌面抢占均未启用。任何正式接入仍须核定受信身份、资源、停令和独立恢复路径。
