# 三轮贯穿演练的离线复跑

按[贯穿演练](acceptance.md#贯穿演练)逐轮取证。#98 对应前两轮，#100 对应第三轮。仅在隔离源码副本运行，使用合成身份、审批、资源和费用。演练不授予正式签收、设备控制、派发或发布权限。真实 IDE 轮换、[S7d 跨端换岗](s7d-proposal.md)、正式库迁移和生产热切换均在范围外。

## Windows 准备

在源码根目录打开 PowerShell。准备支持 Rust 2024 和文件锁的 Rust 工具链、编译内置 SQLite 的 C 工具链、锁文件所列依赖的本机缓存及 Git。第三轮另需 Node.js、可由 `require('playwright')` 加载的 Playwright 和安装在 `Program Files` 或 `Program Files (x86)` 下的 Google Chrome。若模块单独安装，在当前进程设置 `NODE_PATH` 指向相应的 `node_modules`。

确认 `TEMP` 和 `TMP` 指向本机可写目录，位于 Git 仓库和同步目录之外。每轮执行命令块时使用全新的 Cargo 目标目录。测试自行创建临时数据，保留脱敏的源码版本、工具版本、命令、标准输出和错误输出。逐轮确认主测试名、`1 passed` 和退出码。零项命中、跳过或缺依赖均不能计为通过。

标为 `ignored` 的进程辅助入口由主测试拉起，勿单独运行或批量执行全部忽略项。第三轮主测试也默认跳过，须按下方命令精确选中。

## 第一轮　跨端办理、迁移与热重启

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo test --locked --offline -p workflow-host --test drill_one -- --exact round_one --nocapture
~~~

[主测试](../../crates/workflow-host/tests/drill_one.rs)让两个模拟岗分别赢得一次竞争。按每次输出的 `01` 至 `05` 核对原票、持有人与租约。回执未明和未结算时均须拒绝让出。结算后保存检查点，高优先级任务只发一票。保留首版退回、第二版双复核、重复咨询与离线升级记录，核实咨询答复后必需复核仍须完成。

SQLite 宿主持锁期间中断并重启协调子进程。核对回传丢失后的原命令、`matching_events=1`、切换代次、水位和临时 Git 两版迁移清单摘要。由签收回执追到后台恢复及下一次实领，核对重放前后水位、两端看板、票据权限、证据索引和模拟余额。

## 第二轮　空队列、故障恢复与续领

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo test --locked --offline -p workflow-host --test drill_two -- --exact empty_to_reconciled_successor --nocapture
~~~

[主测试](../../crates/workflow-host/tests/drill_two.rs)使用两个隔离工程和共享仲裁库。按输出核对三段证据。

- 从 `D2_QUEUE`、`D2_CHECK` 核对撤单、执行岗核实、协调岗批准及唯一补单。旧命令仍回空队列，新命令才领到补单。
- 从 `D2_LOST` 追到 `D2_RECONCILED`，对照原操作、设备租约、预留、迟到回件和单笔模拟扣费。核对撤权后的材料拦截、另一线继续、乙的重复反例升级及甲的集成冲突退回与修订签收。
- 比对 `D2_BOUNDARY`、`D2_GAP`、`D2_RESUME` 和两工程的 `D2_AUDIT`。仅损坏临时库，缺段和乱序须阻断恢复。补齐后核对水位、余额、接管范围、仍有效的停令和未停线的新领取回执。重复领取和发布意图均应为零。升级与回退只做规则预演。

## 第三轮　导出错配、复验与回退

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo test --locked --offline -p workflow-host --test drill_export -- --ignored --exact third_round --nocapture
~~~

[主测试](../../crates/workflow-host/tests/drill_export.rs)在[评审页](index.html)副本交换两个主题的意见。用离线 Chrome 核对实际下载的主题、选项和意见，保留以下证据。

1. [观察与诊断](../../crates/workflow-host/tests/drill_export/queue.rs)分别核对。观察时三次保存按事件号去重，重复送达不改记录，`runnable=0`，未启动浏览器。获准诊断后同范围三次新保存合并为一次检查，`queued=1`。报告、截图、修复及其派生保存不得自触发。
2. 对照模拟输入中断后的浏览器回执、让出检查点、高优先级业务实领和新租约复核。按提交核对测试计划、环境、下载摘要及双复核证据。原版须稳定复现错配，候选须覆盖空白意见、窄窗和重复导出，放宽断言须被拒绝。
3. 在无远端的临时 Git 仓库分别核对导出和样式分支。目标前移后旧候选和旧许可均须失效。重建并复验后，导出语义修订需模拟单次人工批准，窄屏换行仅限样式预授权。写入进程中断后由独立进程按原号查回执，每次获准操作只生效一次。
4. 核对复发重开、无回退权时拒绝、另批回退后保留后续提交及业务续领。原错配仍能复现时须保留未解记录，跟踪再次修订和观察结果。分列 `matrix=export`、`matrix=style` 的检出、误报、间歇失败和重复样本，核对最终未解数及 `releases=0`。

计时按[运行指标](acceptance.md#真实能力和运行指标)保留样本数和单位。关闭维护、让出和回退后的业务等待各为单次合成样本。时延、恢复和预算门槛尚未核定，不能据此判定生产达标或开放维护能力。
