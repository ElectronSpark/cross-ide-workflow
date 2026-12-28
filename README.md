# KMOrchestrator（KanaMemoryOrchestrator）

原有仓库地址、`workflow` 命令、协议名称、工程标识和运行目录继续使用，无需迁移历史数据。使用 `workflow --help` 查看入口。

KMOrchestrator 用一个本机 Web 工作台管理多个 AI 代理的工单、独立复核和断线恢复。Rust 宿主把请求和回执写入 SQLite，遇到结果不明的操作时保留原单，供操作者核对后接续。

A local Rust and SQLite workbench for AI agent handoffs, independent review and recovery across IDEs. The interface and most documentation are in Chinese. [MIT License](LICENSE).

## 并行开发与验证

[桌面工作台与并行回归](docs/design/desktop-parallel.md)介绍五组折叠导航和桌面测试入口。开发者可以继续修改自己的工作树，验收者用独立构建启动最多三个临时实例，分别检查页面操作与接口结果。

[冒烟测试、并行 Git 工作树和批量集成操作指南](docs/design/batch-integration.md)介绍固定套件、工单与 PR 关联、失败隔离和新基线修订。工作台入口在“隔离验证 → 多分支集成”。

## 隔离演练

`workflow-lab` 支持 `s5a` 到 `s5d` 和 `s6a` 到 `s6c`。例如运行 `s5a` 可以观察两个工程竞争同一席位，以及断线恢复后怎样核销重复回执。Git 演练需要本机 Git。最后两个阶段还需 Node.js、可由 Node 解析的 Playwright 和本机浏览器，已完整验证 Chrome。参阅[实际结果与开放边界](docs/design/lab-checks.md)。

在仓库根目录执行下方命令。实验入口只使用合成数据或一次性目录，失败返回非零状态。各阶段的开放范围和未验项见[路线图](docs/design/roadmap.md)。

~~~powershell
cargo run --locked -p workflow-host --bin workflow-lab -- s5a
~~~

## 在本机工作台上处理任务

源码中的[宿主版本](crates/workflow-host/src/bootstrap/mod.rs)为 5.53.0。先在运行维护核对实际版本、构建和暂停状态。首次访问从总览进入，计划队首和实际调度可能不同。[Agent 会话中心](docs/design/agent-sessions.md)可回查执行操作和控制器登记的会话，排查阻塞时还要核对原单、审批和操作审计。

1. 在工单中心输入完整的 `#编号` 定位原单。查看排队原因，也可以问“现在进展如何？”或“下一步要我做什么？”。从需求、清单和看板打开原单，浏览器后退可回到先前位置。
2. 「待我批准」按申请计数。答复后点「已批准待启用」检查本次目标和额度。审批或启用入口在通知之前，翻页和查看不改变已读状态。
3. 看到资源等待时先核对前置路径。若已批的前置目标被未批目标挡住，先更正依赖或另行审批。不要跳过未批目标。资源许可号和通道授权号分开查询，通过操作号核对租约、答复和撤销理由。
4. 临时配对在服务重启后失效时，在原标签重新配对。核对原件后再行动，不重交旧表单。离开前下载反馈，只导出主动填写的主题及版本、构建和时间。

[5.30 五段实测与边界](docs/design/s78-validation.md) · [资源恢复设计](docs/design/s78.md)。显式配置了恢复步骤的隔离仲裁器可以重验配置、复用有效结果，并按依赖仅重做失效部分。正式单席不抢占运行中的任务。

## 资源中心与原单接续

自 5.25.0 起，正式 Web 工作台可按工单号或资源池查看容量、临时使用许可、前置、优先级、等待原因与租约历史。先从工单详情打开「查看阶段需求与资源」，选择制作、自检或独验，填写所需的池、数量和动作。未知池会保留为待登记。进入资源中心可登记逻辑池、设置在线状态、核准本单使用或收回已有许可。

- 资源使用许可与执行通道额度分别核对。全部条件满足时，宿主在同一事务中占用整组资源和原执行席，随后启动。缺资源时，已获准的其他独立目标可以先办。
- 逻辑池只约束参与框架的执行者。真实设备、其他工程的资源和外部供应商不会自动加入调度。运行中的程序不会被高优先级任务强停。
- 分组计划或资源记录写入后，早于资源版的宿主不能打开。首次记录决定的岗位失权后，5.25 也会拒绝接管，避免旧读者忽略失权。不兼容时保留当前数据，使用相容的新版本向前修复，禁止用旧快照覆盖已交付工单。

参阅[资源中心](docs/design/s77.md)、[分阶段验收与部署证据](docs/design/s77-validation.md)和[离线交互原型](docs/design/index.html)。

## 从指令到审批

自 5.15.0 起，正式 Web 工作台提供「指挥与审批」。先选择工单，再问进度、原因、目标或验收结果。本机查询使用当前工单事实。需要新的分析或工作时，明确选择转单并核对范围。

1. 检查原申请、证据和受影响工单。同因归并只方便查阅，每个目标分别作答。
2. 在问卷中明确批准、拒绝、暂缓或补充说明。提交后核对答复，再确认订阅与执行条件并启用所选范围。制作、自检和独验分别占一次额度。收窄与撤销不会退还已预扣的次数。
3. 在通知中补读离线期间的变化。用工单号、操作号、资源许可号或通道授权号查询审计记录。旧库缺少的操作链会单列，不能仅凭包装进程启动判断交付成功。

参阅[模块与边界](docs/design/s76.md)、[分段实测](docs/design/s76-validation.md)和[交互原型](docs/design/index.html)。

## 从需求到验收计划

5.8.0 的 Web 工作台增加了[设计中心](docs/design/s75.md)。按来源查找或登记需求，比较经独立复核的方案，签认本版并生成逐条验收的待批草案。预演变更可查看哪些工单和证据需要重新核对。实施需要另行核准。

[S7.9 路线与工单](docs/design/s79.md) · [离线交互原型](docs/design/index.html#s79) · [逐单验收方案](docs/design/acceptance.md#s79-checks) · [分轮实测记录](docs/design/s79-validation.md)。5.31 引入明确排程，5.32 增加原件、复核身份和[离线恢复检查](docs/design/s79-recovery.md)。运行版本请从工作台核对。

看一个实际案例　[S7d 方案与原型](docs/design/s7d-proposal.md) · [五阶段验收记录](docs/design/s75-validation.md) · [交互原型源码](docs/design/index.html)

## 快速试用

**查看界面**　下载并解压仓库，用浏览器打开 [docs/design/index.html](docs/design/index.html)。离线原型使用示例数据，无需账号或服务。原型包含规划中的功能，实际接入范围见下表。

| 入口 | 当前可用范围 |
| --- | --- |
| Rust 本机工作台 | 单工程、清单关联、宿主内串行续领、工单看板、收件、决定、备份与冷恢复 |
| Codex CLI | 按目标、期限和次数核准。制作与复核使用不同会话，先自检再交件 |
| [DeepSeek Harness](docs/design/deepseek-harness.md) | 普通新单首版制作在原单获准且满足条件时优先使用 DeepSeek V4 Pro。复杂处理、自检和独验使用 Codex Astra |
| [项目协调器](docs/design/project-coordinator.md) | 可选本机程序，按已核准的私有策略调用宿主 API。常驻监督须另行启动 |
| Antigravity | 通过项目 MCP 或本机备用命令接入专岗。真实图形会话已验证工具发现和握手 |
| Claude Code 及其他 IDE | 提供适配器示例与[接入向导](docs/extension-kit/workflow-ide-onboard/SKILL.md)。尚未完成真实端验收 |

**运行本机验证**　在 Windows 的 PowerShell 中使用 Rust 2024 工具链、MSVC C++ 生成工具与 Python 3.12。以下命令从仓库根目录运行。首次构建会下载锁定的依赖。最后一条命令用临时数据库启动本机工作台，跑完合成工单后退出，不调用模型。

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo test --workspace --locked
cargo build --locked -p workflow-host --bins
python -I -B -X utf8 checks/s4_web.py "$env:CARGO_TARGET_DIR/debug/workflow.exe"
~~~

**部署与数据边界**　参阅[初始化与运行说明](docs/design/bootstrap.md)。将私有运行目录放在源码与同步目录之外，勿上传工作台入口文件、运行库、密钥和会话记录。仓库不附带任何账号或已绑定的运行环境。第三方依赖沿用各自许可。

本仓库从经检查的源码快照开始。验收文档中较早的工单号、版本标签及构建摘要仅用于说明开发过程，不对应 GitHub 上的发布包。

## KMOrchestrator 功能与接入

**S4 · 本机协作与入口**　[S4a 协作与看板](docs/design/s4a-acceptance.md) · [S4b 本机入口与通道](docs/design/s4b-acceptance.md) · [工作台入口与配对](docs/design/bootstrap.md) · [工作台源码](crates/workflow-host/src/office.html)。[5.0 自托管升级与验收](docs/design/selfhost-rollout.md)在 S4b 基础上增加了单项目 Codex 逻辑执行席。复制仓库不会启动服务，导入清单没有派发权。运行数据、访问凭据、模型会话均保存在仓外。机器相关的本地入口路径仅写入忽略目录。

**[Antigravity 一句话接入](docs/design/antigravity.md)**　在已绑定的本工程根目录创建项目，输入「请按根目录 GEMINI.md 接入协作工作台，核验本岗全部接口并报告状态，暂不领取任务。」正式工作台的“入口与通道”可复制这句话、查看最近核验或撤销本岗接入。

**前序阶段**　[S3.5 首次自托管](docs/design/s35-acceptance.md) · [S3 单目标自治与验收](docs/design/s3-acceptance.md) · [S2.1 缺陷历史](docs/design/s21-acceptance.md) · [S2 持久化与冷恢复](docs/design/s2-acceptance.md) · [S1 内存验收](docs/design/s1-acceptance.md) · [架构复审与七项复现](docs/design/architecture-review.md) · [分阶段开发与验收计划](docs/design/roadmap.md)

**[S7 状态和恢复](docs/design/s7-validation.md)**　5.3.0 可在“项目清单”查看目标与原件。在“入口与通道”核准目标组、期限和次数。宿主运行期间，即使关闭页面也会接续已获准且满足前置条件的工单。关闭浏览器不能停派。要停止发出新操作，请暂停派发或撤销授权。已发出的操作仍按原号处理。

**日常指挥**　进入本机私有运行目录，打开“打开工作台.html”。首次访问会将接入凭据交给当前浏览器，该浏览器可以按站点保留它。请使用个人浏览器配置，勿分享入口文件或复制连接片段。工单中心负责批准、处置和签收。运行维护负责暂停、备份、冷重启与停止。服务健康时经此入口指挥。执行器不会自动改写源码，签收的补丁需在开发副本上应用、测试，再单独切换程序。切勿把凭据或无关历史粘进工单。

**协作与授权**　先核对活动宿主版本。S4a 的“协作看板”按原工单显示进度和目标缺口，“协作收件”管理岗位与名单，“决定与知识”分别核对咨询、必需复核与引用效力。模拟竞争不占用真实设备，决定签认不会代签工单。

**真实派发**　S4b 接入已绑定的 Codex CLI。后续版本按[模型策略](docs/design/s711.md)和[岗位分工](docs/design/s712.md)核对原单执行端。核对订阅与执行能力后，在“入口与通道”设置本机派发次数上限、期限和依据。制作、自检、独验分别预占一次，上限不代表供应商余额。重启后先在待核工单中“核对原操作”，确认原回件后再核准当前代次的上限。结果不明时保留原件，不换号重发。

**接续与停派**　宿主负责单写、预扣、实领和收件。项目协调器的可选 `supervise` 模式 监督一个 `watch` 子进程，由子进程按策略复查原单。协调器的 `STOP` 仅阻止后续提交，已有授权与在途仍须在宿主核查。[费用待核](docs/design/charge-retirement.md)与执行席占用分开查证。

**验证边界**　G5、G6、E4、I2 仅按本机模拟核验。真实 Codex 另列证据。Antigravity 本机专岗已通过[真实图形会话握手](docs/design/antigravity.md)，仅核对接口与工具，未派发业务材料。未启用 ACP、rmcp、Inspector、Conformance。

**查看演练**　打开[离线 HTML](docs/design/index.html)进入“首次自托管”，再到“三端接入”按入口查看能力和工具计划。页面含示例数据，不读写 Rust 账本。三端接入、插件和开源工具的采纳条件见[接入计划](docs/design/integration-plan.md)。

**回溯一个 Bug**　查看[历史规则和接口](docs/design/defect-history.md)，或打开[HTML 原型](docs/design/index.html)，进入“缺陷历史”，搜索 S2-01。可演练新需求关联、旧版本上报和复发重开。

**新 IDE 接入设计**　[插件与 Skill 如何协作](docs/design/plugins.md) · [给未支持 IDE 的接入向导](docs/extension-kit/workflow-ide-onboard/SKILL.md)。向导和示例位于文档目录，未安装。[本机 MCP stdio 代理](crates/workflow-host/src/bin/workflow-mcp.rs)只提供按岗读取摘要的 `workflow_summary`。代理没有派单权，不能接管现有会话。

**第四版设计**　[可选并行维护](docs/design/maintenance.md) · [总体流程](docs/design/README.md) · [自治与代理](docs/design/autonomy.md) · [外部操作与容灾](docs/design/operations.md)

**从这里开始**　[Rust 模块划分与迁移边界](docs/design/rust-modules.md) · [离线维护中心与交互演示](docs/design/index.html) · [78 项验收方案](docs/design/acceptance.md)

第四版在设计中保留五个包，扩展到 20 个逻辑模块。新维护线按对象选择开启，默认关闭。缺陷历史使用前期发现的五个问题作为离线示例。维护中心以合成样例展示 GUI 探索、修复前后对比、独立复验与恢复。该演示不操作真实桌面、不派单、不写仓、不自动合入。

## Rust 主线

工程根目录的 [Cargo.toml](Cargo.toml) 管理五个库包。框架采用 Rust 2024。内存与私有 SQLite 共用工单、复核、证据和收发件事务。[单目标驱动器](crates/workflow-host/src/driver.rs)保留 S3 的验证边界。[本机宿主](crates/workflow-host/src/bootstrap/)复用同一应用服务，按原单授权串行使用绑定的执行端，生成候选后先自检，再按复核原号续接。空队列不调用模型。未注册系统计划任务。

| 模块 | 核心职责 |
| --- | --- |
| [workflow-domain](crates/workflow-domain/src/) | 工单、缺陷历史、关系、调度、协作、健康、迁移与重启的纯规则 |
| [workflow-application](crates/workflow-application/src/lib.rs) | 命令终局、逐版复核、证据、权限裁剪、收发件、未决对账、停令接管、缺陷回溯与独立确认。[协作规则](crates/workflow-application/src/team/)与[模拟通道](crates/workflow-application/src/routes.rs)分开处理 |
| [workflow-store](crates/workflow-store/src/lib.rs) | 内存与 SQLite、提交链、备份与冷恢复、合成旧库只读比对 |
| [workflow-adapters](crates/workflow-adapters/src/lib.rs) | 三种 IDE 的进程内模拟入口及可扩展的只读接口 |
| [workflow-host](crates/workflow-host/src/lib.rs) | [本机入口](crates/workflow-host/src/bin/workflow.rs)、Web 指挥、[协作事务](crates/workflow-host/src/bootstrap/team.rs)、[派发上限与只读摘要](crates/workflow-host/src/bootstrap/gateway.rs)、进程管理与[跨包验证](crates/workflow-host/tests/) |

**只复跑 S3 贯穿验证**　在临时副本执行 `cargo test --offline --locked -p workflow-host --test flow --test flow_properties`。进程中断测试只终止本次测试创建的子进程。合成材料、身份和时钟不授予真实权限。新增的 `proptest` 只用于测试。

### 离线验证

本轮使用 Rust 1.96、对应平台的链接器和 C 编译器。SQLite 随 rusqlite 编译。依赖版本见 [Cargo.lock](Cargo.lock)。初次构建如无缓存，先在获准联网时用 `cargo fetch --locked --target x86_64-pc-windows-msvc` 备齐本轮 Windows 目标的依赖。Rust 测试不需要 Python。

Windows 下优先使用 [checks/verify-local.ps1](checks/verify-local.ps1) 执行发行版检查。它会打印源码位置、Git 版本和新建的独立目标目录，运行格式检查、工作区测试及严格 Clippy。每个源码副本都要单独运行，避免同名同版本的正反例复用旧二进制。下面的手工命令还包括调试版检查。

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo fmt --all --check
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
cargo test --workspace --offline --locked
cargo test --workspace --release --offline --locked
~~~

[项目协调器离线复验](docs/design/project-coordinator.md#offline)使用独立宿主、协调器和合成执行器，覆盖跨 Sprint、局部等待和工作子进程退出后的重启。[桌面与会话复验](docs/design/agent-sessions.md#隔离验收)另需本机浏览器和 Playwright。集成与故障复验的分段范围见[路线图](docs/design/roadmap.md#s722)。

S4 隔离检查另见 [S4a 本机 HTTP](checks/s4_web.py)、[S4b 模拟通道](checks/s4b_web.py)和 [MCP 只读代理](checks/s4_mcp.py)。[真实 Codex 检查](checks/s4_codex.py)会使用账号额度，须单独获准并核对程序摘要，不在上述离线命令内。

若服务失联，请先看[失联处置与写入接管](docs/design/operator-note.md)。本机运行版一次只推进一个子项，以下为整体设计目标。

## 目标工作流

1. 总协调核对本次目标、授权范围和验收条件，确定唯一的任务来源。明确执行岗、可写范围与依赖。
2. 执行岗领取任务，将可独立验证的部分分配给干净子代理。同一范围只保留一个写入负责人。
3. 执行岗自测并固定候选版本。独立复核者先无材料自检，通过后再接收最小材料。需要操作证据时，在独立副本上另做操作复核。
4. 退回时保留原单和反例，修订后重新复核。双线队列在交付或阻塞后可连续领取下一项，里程碑本身不终止工作线。
5. 健康维护岗根据可核实的事件、在途状态和回执判断是否需要恢复。未决写入、已收未回和身份不明时先核对原件。健康维护不代领、代审或代签。
6. 可选维护线接收去重后的缺陷与检查请求，按模式限定自动化范围。修复只在隔离副本形成候选，独立复验和有权合入分开办理。

## Python 参考实现

以下入口保留作迁移对照，Rust 主线不加载这些模块。原实现与新的内存账本没有共享运行数据。

| 位置 | 能力与边界 |
| --- | --- |
| [三端适配器](ops/adapters/) · [协作核心](ops/kmhub/) | Codex、Claude Code、Antigravity 的本地接入代码。按连接区分运行身份，支持认领、交接、暂停、独立复核与退回。 |
| [持续队列](ops/progress.py) · [去重登记](ops/route.py) | 两条独立的本地队列，支持依赖、排他领取、检查点、成果校验和连续领取。工作线名称是可复用的分类，不含人员和任务。 |
| [健康策略](health/POLICIES.md) | 上下文检查、重复派发保护、断线判断、空转识别、容量和恢复建议。需要调用方提供可信状态，未接入定时器或消息发送。 |
| [迁移与交接策略](transfer/README.md) | 核对依赖、版本、有效凭据与签收。前置凭据失效时下游转为待核，保留原记录。没有配置任何实际工作树。 |
| [操作副本](health/op_copy.py) · [独立复核](health/clean_context.py) · [操作复核通道](health/op_wire.py) | 十阶段副本检查与两回合隔离机制。模型通道需要另行提供明确核定的客户端路径、摘要和授权。副本检查依赖可信的本地验证函数。 |
| [离线看板](ops/board.html) | 手动载入本项目生成的协作快照。没有在线管理服务、自动刷新或旧快照。 |

### 两种队列各自记账

跨 IDE 交接使用协作库。持续工作线使用双线队列。每项工作只选一个权威来源，窗口、模型或负责人变化时仍以原单追踪。工具名的 `km_` 前缀保留接口兼容性，服务名为 `workflow_hub`。项目身份在未来显式初始化时随机生成。读取队列会核验本地项目标记，不能把其他项目的库当成本项目使用。

## 七份角色提示词

- [总协调](prompts/coordinator.md) · [执行岗](prompts/worker.md) · [健康维护](prompts/health.md)
- [干净子代理](prompts/subagent.md) · [独立盲审](prompts/blind-review.md) · [操作复核](prompts/operation-review.md)
- [交接与断线恢复](prompts/handoff.md)

各模板的双花括号字段由新工程提供。空字段不代表授权。两回合模板只先发送第一段，自检有疑问时停止。开新进程不能证明上下文干净。模板没有注册为 IDE 自动加载的规则。

## Python 参考实现的离线验证

在 Python 3.12 下共通过 71 项测试。健康策略 49 项，迁移交接 12 项，离线集成 10 项。集成检查使用一次性目录、随机合成数据和进程内接口。覆盖三端配置渲染、新旧协议发现、非本项目库拒绝、复核退回、上下文污染拦截、双线交付后续领及副本回退。四处固化摘要均对应本仓源码。

以下命令仅复跑离线测试。测试不会安装 IDE 配置，不启动服务器、模型或调度器。

~~~powershell
python -I -B -X utf8 -m unittest discover -s health
python -I -B -X utf8 -m unittest discover -s transfer
python -I -B -X utf8 -m unittest discover -s checks
~~~

**仍未启用的部分**包括多端实接、独立账号、定时触发、跨 IDE 投递和热切换。Python 参考实现不与 Rust 本机工作台共同调度。勿在源码仓库或云同步目录初始化活动账本。Git 忽略规则不会阻止云端同步。
