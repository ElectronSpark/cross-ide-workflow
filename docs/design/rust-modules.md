# Rust 模块划分与接口约定 · 第四版

<a id="rolling-loop"></a>
## [持续交付闭环](rolling-loop.md)的 Rust 分工

下列为拟增量，路径相对 [workflow-host/src](../../crates/workflow-host/src)。复用既有边界，避免为闭环再建一个业务写者。每项按[场景](acceptance.md#rolling-loop)验收。

| 责任边界 | 拟处理的输入与输出 | 必守条件 |
| --- | --- | --- |
| RL01、RL05　`bootstrap/design`、`planning`、`workflow`、`portfolio` | 由需求版本、条款和流程绑定生成目标覆盖投影，列已验证、缺证、当前失效和组合报告 | 分母来自冻结条款，保留无单条款。旧操作的绑定不可原地替换 |
| RL02　`bootstrap/command_center`、`team`、`mod.rs` | 普通收件按项目、来源及来源号查重，比对内容摘要，持久回执带独立序号。正式移交带来源、目标、预期业务版本和请求号 | 普通收件只动收件序号。正式移交由宿主按业务版本校验并记录唯一来源映射。撤权、审批答复和停令不可走普通收件 |
| RL02　`bin/coord/client.rs`、`execution.rs` | 提交前留请求依据，提交后区分受理、明确拒绝和未知，按原号查询 | 只读回执须匹配原件和代次。沿用现有关期冲突特例，其他拒绝保留证据等待处置。超时不推断拒绝 |
| RL03　`bin/coord/routine.rs`、`plan.rs`、`coverage.rs`、`bootstrap/sprint` | 逐项投影资格、首个否决原因、等待边和重评事件，输出一个可执行决定或等待原因 | 重评不签发额外许可。宿主提交时重核真实约束，调度预览不能视为已领取 |
| RL03　`bin/coord/resident.rs`、`bootstrap/escalation` | 观察原号有效变化、同因累计、下一期限和监督进程状态。按根因归并一次告警 | 观察无业务写权。升级由有权方沿原单办理，保留原预算、停令及重启上限 |
| RL04　`bootstrap/batches`、`validation`、`defects`、`resource_center` | 按基线、候选集合和受测产物建验证记录，关联环境、用例、租约、阶段回执及原缺陷 | 先核整组资源。按来源事件号与摘要去重，迟到回件只归原版。外部执行器不能直接写库 |
| RL01–05　`bootstrap/agents`、`web`、`office.html` | 按目标、操作和受测批次提供可回查的只读摘要与原件入口 | 执行、原单处置、费用、部署和当前可用性分列。无数据保留未知，投影截断不能当作全量 |

<a id="s717"></a>
## S7.17 [工作树中断后的盘点](s717.md)

`workflow-host::integration::leases::inspection` 在首领时冻结原租约，组合停写凭据和新一代登记做只读核验。`integration/git.rs` 在私有 Git 夹具核对原始字节、索引和分离状态。进程中断辅助用例仅在测试构建启用。

<a id="s716"></a>
## S7.16 [集成事件持久接续](s716.md)

`batch/remote.rs` 统一校验基线、提交和有序父节点。`bootstrap/batches/pr_inbox.rs` 沿用原报告及读者版本保护，核对仓库、投递和绑定的一致性。`bootstrap/web.rs` 防止合成观察误唤醒调度。演练客户端 `checks/pr_receipt.py` 保存请求摘要，独占检查点并用原协作信封查询回执。

<a id="s715"></a>
## S7.15 [故障观察与处置交接](s715.md)

宿主的 `team/registry.rs` 绑定只读观察范围，`team.rs` 核对本进程身份与角色。资源侧 `resource_center/maintenance.rs` 从原故障计算可见字段。上述接口仅 Pilot 可用，不更改普通观察权限。

<a id="s714"></a>
## S7.14 [接续与回执核对](s714.md)

写入权沿用 `workflow-store::cutover::Gate`，`workflow-host/tests/cutover_ingress.rs` 验证接收和落账的次序。协作命令和回执仍属于 `bootstrap/team.rs`，进程令牌由 `bootstrap/web.rs` 持有。换代试验不增加生产写入口。
- `Gate::preview` 与 `commit` 在各自事务执行同一检查。主控的 `team/receipt_query.rs` 比对原协作信封，`engine::command_receipt` 比对原工单命令，`web.rs` 用只读路由分隔两类回执。

<a id="s713"></a>
## S7.13 复验与批次接续

- `bootstrap/escalation/parent.rs` 解析原案、登记外部复验并检查覆盖。与 `impact.rs` 共用在途和停令保护。主控在 `team.rs` 录入，`engine.rs` 在签收写入前重新查证。旧案原件和读版本处理见[协议说明](s713.md)。
- 集成检查器继续由本地适配器和 Rust 批次引擎分工。调度事务负责选模与预扣，提交及执行仍各自受原授权约束。

<a id="s712"></a>
## S7.12 分级上报与模型分工

[设计](s712.md) · [验收](acceptance.md#s712)。以下按职责规划，沿用现有单写宿主和本机 API。模块名标明接入位置，具体接口以实现版本为准。

| 边界 | 输入与职责 | 保持的约束 |
| --- | --- | --- |
| 应用层规则 | 校验上报、归一模块集合，推导建议优先级与承办层级，比较同因、版本及影响范围 | 纯计算，不读权限、不发起调用 |
| `engine` 与原号恢复 | 按阶段解析原回件，绑定已预扣操作、原件、检查点与终局 | 有效上报与候选互斥。结算、暂停和留证一致提交，未决保留原占用 |
| 协作与指挥审批 | 核对原申请、决定权限、期限和版本，记录转交、驳回或补证 | 同一决定重放只查原件，续办交回调度器 |
| 设计、工单与集成 | 关联原基线、变更提案、父子单、模块交付与集成结果 | 依赖无环，旧版留存，证据按受影响条款重核 |
| `model_policy`、资源中心与派发入口 | 按角色和配置选模，在预扣前核定当前目标、策略、额度、资源、优先级和 Sprint | 复核身份独立，付费次数按原许可累计。模型不持有调度权 |
| 工作流与查询 | 按冻结版本定位异常节点，汇总升级中心及原单反链 | 读操作无副作用，按原件权限过滤，展示层不维护第二套状态 |

先验兼容性，再写新记录。不能解释新状态的旧程序不得继续派发。实测按[计划](roadmap.md#s712)分段记录。

<a id="s711"></a>
## S7.11 模型资源

| 模块 | 输入与职责 | 输出与约束 |
| --- | --- | --- |
| `workflow_application::model_policy` | `catalog` 列出支持的组合，`resolve` 从全局到工单叠加上限，`select` 根据角色、复杂度和可用性选择 | 纯函数返回 `Effective`、`Pick` 或拒绝原因，无 I/O |
| `bootstrap::resource_center::models` | 维护带版本的模型设置，读取实际流程版本、Sprint 成员及工单绑定，解析本单许可 | 资源中心的目录、策略及选择依据。未决或可用额度存在时拒绝修改 |
| `command_center`、`gateway` | 答复和启用比对同一授权，核对单一新目标、模型版本、额度、付费及后备范围 | 使用原审批链、共享席位和原预算，禁止改批扩权 |
| `engine`、`engine::recovery` | 在派发事务核对当前能力，随原操作冻结选择，先记账再启动。退回时只允许预批范围内修订 | 原请求、选择、原件及摘要绑定，恢复不重选、不补发 |
| `codex`、`deepseek` | 绑定已核验的执行文件，应用模型参数和档位。DeepSeek 无工具与重试 | 请求值和供应商回执分列，不从执行端名称推断供应商实际版本 |

详见[策略与接口](s711.md)。

[架构总览](README.md) · [工作区清单](../../Cargo.toml) · [目标与代理](autonomy.md) · [接入与开源选型](integration-plan.md) · [运行与容灾](operations.md) · [并行实时维护](maintenance.md) · [验收场景](acceptance.md)

Rust 2024 工作区沿用五个包、二十项领域职责。[S4a 协作与看板](s4a-acceptance.md)和 [S4b 本机协议与通道](s4b-acceptance.md)复用[首次自托管](bootstrap.md)的本机宿主。[5.0 系列](selfhost-rollout.md)已接入单工程逻辑执行席，S5 其余能力与 S6 限[隔离演练](lab-checks.md)。[S7.5 需求池与设计中心](s75.md)承接 [S7a–c](s7-validation.md)，[S7.6 指挥与审批](s76.md)继续使用同一宿主。模型提供候选与意见，指挥者通过 Web 提交决定，Rust 核准有效状态变化。HTML、Markdown、模型与岗位提示词均不能直写账本。

## 五个包，一条依赖方向

按编译时依赖从上往下读。首版部署限同一台机器，包的边界与进程数量无关。

~~~text
                       workflow-host
                     /       |       \
        workflow-adapters    |    workflow-store
                     \       |       /
                    workflow-application
                             |
                      workflow-domain
~~~

| Cargo 包 | 拥有的职责 | 禁止跨越的边界 |
| --- | --- | --- |
| [workflow-domain](../../crates/workflow-domain/src/lib.rs) | 持有领域类型与纯规则，给定同版事实产生相同判定 | 只认显式输入，不读时钟、目录、数据库、网络、会话和模型 |
| [workflow-application](../../crates/workflow-application/src/lib.rs) | 接受已核验的调用上下文，处理一条命令的权限、冲突、状态、回执和事件，定义存储接口 | 不依赖具体 IDE、数据库驱动或进程管理器，不在事务内等待模型 |
| [workflow-store](../../crates/workflow-store/src/lib.rs) | 按键事务、单写者和证据索引。内存与单机 SQLite 共用提交契约，支持增量备份与冷恢复 | 无权决定业务优先级、成员资格或审核通过，不对外提供第二条派单通道 |
| [workflow-adapters](../../crates/workflow-adapters/src/lib.rs) | 接入端、能力差异与协议转换。未来包括本地通信、模型、Git、设备和文件操作 | 不直接依赖存储。IDE 名称、模型和请求正文均不能自授权限 |
| [workflow-host](../../crates/workflow-host/src/lib.rs) | 保留离线装配库。[workflow](../../crates/workflow-host/src/bin/workflow.rs)管理本机启动、单项目会话、顺序办理、受限子进程及 Web 操作。[workflow-mcp](../../crates/workflow-host/src/bin/workflow-mcp.rs)提供 stdio 只读代理 | 只有宿主可写私有库。代理不接管业务。无通用远程命令、自动源码更新、跨 IDE 会话路由或发布 |

存储与适配器互不依赖。应用层定义端口并重导出必要的领域类型。外围包通过应用层公开契约使用领域规则。各包共用根工作区与锁文件，基础设施依赖归具体实现包。

## S3.5　可执行宿主与本机管理台

~~~text
workflow start ── 启动并等待唯一服务进程 ──── 受控的本机 Web 入口
                       │                          │
                  Rust 办理与核对 ←──────── 指挥者的明确操作
                    │          │
              S2 私有账本      └── 事务外启动 Codex，只读、按角色隔离
                    ↑                         │
                    └──── 核对原单和本版后接收候选或意见
~~~

| 代码位置 | S3.5 的职责 | 边界与故障处理 |
| --- | --- | --- |
| [bin/workflow.rs](../../crates/workflow-host/src/bin/workflow.rs) 与 [bootstrap/mod.rs](../../crates/workflow-host/src/bootstrap/mod.rs) | 解析初始化、启动、状态、备份和恢复命令。将试验区 `pilot` 与自托管区 `selfhost` 分开，绑定工程目录、基线、版本、端口和程序路径 | 启动器等待当前服务进程退出，只有明确的重启请求才启动下一次。无依据的异常退出停写，不反复重拉。切换构建由人安排 |
| [bootstrap/web.rs](../../crates/workflow-host/src/bootstrap/web.rs) 与 [office.html](../../crates/workflow-host/src/office.html) | 限本机回环地址，核验请求和访问凭据。展示工单、只读项目清单、运行维护与反馈。通过受控操作提交建单及批准、处置和停启请求 | 刷新页面只读状态，不能借查询推进工单。拒绝越权、过时或冲突的变更。页面不得执行候选内容或直接查询 SQLite |
| [bootstrap/engine.rs](../../crates/workflow-host/src/bootstrap/engine.rs) | 协调一批明确列出的子项、当前尝试、候选、复核与指挥者处置。独验退回最多自动修订一次，签收后再推进后继 | 同一项不能双持票。暂停、结果未知或资格冲突时停止新增动作。该流程只处理本次批准的工作，不能根据导入清单派单 |
| [bootstrap/codex.rs](../../crates/workflow-host/src/bootstrap/codex.rs) | 调用指定 Codex CLI，分开执行与复核目录和上下文。复核先空载自检，合格后才交当前候选及必要条件 | 外部进程不持数据库锁，不写开发树或稳定程序，不能自行签收。不能用单个新进程证明完整隔离，更不能据此推断具备原号接续能力 |
| [事务端口](../../crates/workflow-application/src/ledger.rs) 与 [SQLite 单写者](../../crates/workflow-store/src/disk.rs) | `Office` 通过同一事务接口保存管理台状态、工单关联、暂停、清单与最近记录。配置绑定与提交水位随库核对，备份按水位回读 | 只有活动宿主可写。试验与正式实例不能共用库。原件未核、配置漂移、备份缺失或水位不符时不自动初始化或覆盖 |

## S4　协作事务与本机入口

[请求处理](../../crates/workflow-host/src/bootstrap/web.rs)验证来源及凭据，[协作命令](../../crates/workflow-host/src/bootstrap/team.rs)按主体分配查询和写入范围。业务写入按主体与请求号识别重放，核对快照版本后，在同一事务中登记变更和回执。按岗只读摘要不产生业务命令。

| 代码位置 | 接入点与职责 | 边界 |
| --- | --- | --- |
| [team.rs](../../crates/workflow-application/src/team.rs) 与宿主 `board` | 从原单构造看板，按条款检查覆盖，保留跨迭代缺口和关系更正 | 看板只可调整未领取卡片的计划。完成与签收由原工单流程决定 |
| [team/inbox.rs](../../crates/workflow-application/src/team/inbox.rs) | `inbox` 冻结岗位和组名单，核查收件、补位与预留轮次 | 竞争使用模拟资源和模拟单号，未释放前不能重开 |
| [team/decisions.rs](../../crates/workflow-application/src/team/decisions.rs) | `decisions` 管理委托树、上报、补证、修订和知识引用，复用领域层咨询及复核规则 | 以稳定主体和原件去重。咨询不能替代盲审、操作复核或主控签认 |
| [bootstrap/gateway.rs](../../crates/workflow-host/src/bootstrap/gateway.rs) 与 [engine.rs](../../crates/workflow-host/src/bootstrap/engine.rs) | 主控通过 `gateway` 为绑定的 Codex CLI 设置派发上限、期限及依据。派发事务按操作号预占，回件按原号结算 | 额度只约束本机派发。重启后旧回件隔离，`recover` 核对原单、尝试和操作号。当前代次须另核上限，恢复不补派 |
| [routes.rs](../../crates/workflow-application/src/routes.rs) | `pilot` 主控通过 `routes` 模拟单一账户池、授权变化、额度、冷却、探测及跨代回执 | 只接受合成样本，模拟路径不调用适配器。G5、G6、E4、I2 的结果限本地模拟 |
| [workflow-mcp.rs](../../crates/workflow-host/src/bin/workflow-mcp.rs) 与宿主 `summary` | stdio 的 `workflow_summary` 通过回环 HTTP 请求本岗摘要。每次核验凭据及协议，按白名单返回摘要 | 不打开工程库，不接受写操作，不读取工单正文。失联或撤权时不返回旧结果 |

本机摘要与真实 Codex 调用是独立路径。[Antigravity 本机桥](../../crates/workflow-host/src/bin/workflow-antigravity.rs)另经[工程绑定](../../crates/workflow-host/src/bootstrap/antigravity.rs)接入独立岗位，权限见[接入记录](antigravity.md)。工作台按岗投递后仍需图形端主动取件。下文的领域模块和端口表保留完整目标，含未接入正式宿主的能力。

**两种 HTML 的区别。** 宿主返回的管理台按本机凭据访问真实项目。[设计原型](index.html)只用本页样例，不能作为启动器、授权来源或运行证据。[项目清单](bootstrap.json)随构建提供只读资料。导入后仍需在 Web 单独建单并明确批准才可执行。

## 5.0 系列宿主与 S7 的职责划分

在 5.0 系列中，[执行席](../../crates/workflow-host/src/bootstrap/engine/seat.rs)通过[资源仲裁](../../crates/workflow-application/src/resources.rs)管理容量为一的逻辑池。派发记录、原生通道预扣、占席同事务提交，事务外才启动执行器。回件核对操作号后结算。升级前无票的在途须匹配原预扣，不能补造票。冲突时停派并保留原件。[隔离入口](../../crates/workflow-host/src/bin/workflow-lab.rs)的多工程、设备、Git、热切换和维护试验不改变正式宿主权限。

下表给出 S7a–c 的设计分工。运行版本和验证范围仍须按[升级记录](selfhost-rollout.md)及各次验收核对。

| 阶段 | 复用位置 | 边界 |
| --- | --- | --- |
| S7a | `Office`、`team`、`web` 生成当前主体可见的状态与关系，由 `office.html` 展示 | 以原号和对象类型区分端点。修改关联走命令与回执，保留更正依据。页面不能从标题猜关联或代签 |
| S7b | 宿主服务循环与 `engine` 检查前置、在途和下一可领项，沿用原派发事务 | 单个宿主协调。查询、浏览器刷新、历史回放和计时本身都不产生领取权。停滞诊断与实际派发复用同一组条件 |
| S7c | `engine` 核对原操作与回件，`codex` 提供启动与封存证据，`gateway` 和执行席核对范围、期限、预扣及持有者 | 自动恢复先证明旧操作不再生效且无既有效果。每次新启动都重新核权。无法确认时保留原号、占用与待核原因 |

## S7.5　设计中心的宿主分工

设计入口为 `crates/workflow-host/src/bootstrap/design.rs`，子模块位于同级 `design/` 目录。复用单写宿主的 SQLite `Tx`，在同一事务校验主体、快照和对象版本，写入设计变更与命令回执。旧库没有设计记录时按空集读取，不从历史工单推断签认。

| 位置 | 设计职责 | 边界 |
| --- | --- | --- |
| `bootstrap/team.rs`、`office.html` | 主控通过 `POST /api/team` 的 `area=design` 提交命令，沿用请求号、预期版本与重放规则。工作台显示需求、备选、原型、反馈和历史 | 页面只展示纯文本和提交操作。会话身份由宿主核验，不由正文指定。只读摘要不扩权 |
| `design.rs` 与 `design/options.rs`（S7.5a–b） | 校验条款编号与长度，管理需求查重、设计版本、多方案及其反馈 | 查阅不写库，修订不覆盖旧版，不把反馈当批准 |
| `design/baseline.rs`（S7.5c） | 从宿主原件核对已签收的独立 Web 工单摘要，把取舍、复核依据及主控签认绑定到本版 | 不信任页面自报通过，不替原工单签收，不跨版复用签认 |
| `design/plan.rs`（S7.5d） | `generate` 复算基线，按条款产生唯一草案与验收编号，重复生成核对已存原件 | 保存在设计记录中，不写执行队列，不调用 `engine` 派发、`gateway` 预扣或占用执行席 |
| `design/impact.rs`（S7.5e） | `impact` 记录预演，`revise` 另建版本并关联原计划。读取时按签认争议、推荐方案及步骤变化扩大复核范围 | 保留历史评估，不修改旧签认，不将任何草案或预演自动转为实施授权 |

S7d 在本段仅作设计案例。S7d–g 的三端动态岗位、自动集成发布与回退、主动维护与 GUI 巡检、长稳验收按[后续路线](roadmap.md)分别设计和授权。

<a id="s76-host"></a>
## S7.6　指挥与审批的宿主分工

[设计](s76.md)把入口放在 `crates/workflow-host/src/bootstrap/command_center.rs`，子模块位于同级 `command_center/` 目录。主控通过 `POST /api/team` 的 `area=command_center` 提交操作。沿用单写事务、请求号、预期版本和原回执。主控身份从当前认证取得，不能由请求正文、岗位密钥、只读 MCP 或模型答复指定。

| 位置与阶段 | 宿主负责 | 必须保留的边界 |
| --- | --- | --- |
| `office.html`、`bootstrap/team.rs` 与 `command_center.rs`（S7.6a） | 展示当前主体可见的原件和等待原因，依据所选原号解析本机问句与追问。明确转任务和深入分析复用工单流程 | 只读问答不派发。歧义先定位，输入文本不能直接变成执行命令 |
| `needs.rs`、`routing.rs` 与已有决定记录（S7.6b–c） | 从工单、在途、待核和通道状态识别缺口，按来源、动作、版本及范围去重，分级汇总并链接原决定与依据 | 不从缺失数据推断同意。平台强制权限转原入口，未决操作保留票据和原预扣 |
| `ballot.rs` 与 `team` 事务（S7.6d） | 核实批次内每题的原申请、版本、可选范围和当前效力，记录答复与依据。相同请求查回执，异义或并发旧版报冲突 | 拒绝、暂缓、说明和未答不产生批准，旧答复不得覆盖当前版本 |
| `permits.rs`、`gateway`、`engine`、`scheduler` 与执行席（S7.6e） | 仅由原通道核准目标、次数、期限和撤销。子范围不得增加父级余量。业务变化交原调度器复查，预扣、占席和登记在途同事务提交 | 不再建额度池或派发循环。换代、停令、冷却、在途和权限均按原规则核对，提交后才可启动绑定的 Codex |
| `notices.rs`、`audit.rs` 与主控视图（S7.6f–g） | 持久保留通知、确认与原事件的关系，重连按当前权限补读。由申请关联决定、通道回执、操作和终局 | 客户端刷新不消费业务事件。补读和审计不重放操作或外发材料，不含接入凭据 |

[验收](acceptance.md#s76-checks)应对照旧库冷开、不同主体、并发客户端、丢回执和重放前后的业务计数。缺少旧证据时标记待核，禁止从聊天记录或历史通知补造授权。G5、G6 仍限模拟，S7d 的岗位切换不在该入口开放。

<a id="s77-host"></a>
## S7.7　资源管理中心的宿主分工

[资源管理设计](s77.md)拟在 `crates/workflow-host/src/bootstrap/resource_center.rs` 和同级 `resource_center/` 目录接入现有宿主。复用 [workflow-application 的资源仲裁器](../../crates/workflow-application/src/resources.rs)、[排队与让出](../../crates/workflow-application/src/resources/queue.rs)和[预算](../../crates/workflow-application/src/resources/budget.rs)。仍由同一宿主持有工程账本，复用外层 `Tx`，不另开写事务、数据库、派发进程或通道余额。

| 阶段 | 位置与职责 | 关键约束 |
| --- | --- | --- |
| S7.7a–b | `resource_center` 管理目录、池、别名、主体绑定与委托，关联 `command_center` 的缺口、申请及逐题答复 | 目录和权限分开。可信时间、主体、证据与通道核准由宿主核对 |
| S7.7c | `resource_center` 关联 `Office` 原单与各阶段需求，维护等待、占用和反查关系 | 未解析的需求先持久等待，匹配后再进入 `Arbiter::submit`。保留仲裁器拒绝未知资源的校验 |
| S7.7d | `engine::dispatch_checked`、`engine/seat.rs` 与 `gateway` 在原事务内复查整组、核发租约、预扣及登记在途 | `office-codex` 仍为单席。资源目录不得重复发席或重复计费。失败回滚，提交成功才启动 |
| S7.7e | `resource_center` 持久记录事件和消费进度，`scheduler` 与 `engine::pump_epoch` 复用同一候选选择与在途定位逻辑 | 按独立目标核对前置、版本和原操作。状态查询、通知及空轮询不推进业务 |
| S7.7f | `engine`、`engine/recovery.rs`、`gateway` 及资源仲裁器对照原号、尝试、代次与栅栏结算 | 原回件至多生效一次，效果不明保留预扣和占用，禁止靠超时释放 |
| S7.7g–h | `resources` 计算优先级、等待关系与安全让出。`resource_center` 核对发现来源、创建许可和故障合并依据 | 老化、发现、维修建议均不授予额外权限。受控分配与跨工程争用限隔离模拟 |
| S7.7i | `bootstrap/team.rs` 和 `office.html` 提供主控视图及 `POST /api/team` 的 `area=resource_center` 写入 | 核对认证、请求号、预期版本和原回执。限制岗位与只读 MCP 访问，页面不直接调用仲裁器 |
| S7.7j | `Office`、`engine`、`scheduler`、`gateway` 与资源视图比对旧库及切换前后原件 | 无新字段时保留旧单席语义。无票在途只按原号核实，不能补票、补派或把无记录解释为许可 |

**迁入时核对**　原 [engine](../../crates/workflow-host/src/bootstrap/engine.rs) 按全队首推进，`lease` 以较小组号的数量推算目标版本。[调度器](../../crates/workflow-host/src/bootstrap/scheduler.rs)也以首张未完单展示等待、复查停滞。若乙因甲缺资源先领，须按实际已提交的目标版本与原组绑定派发，再按乙的在途操作收件。跨组时须保护已有计划与尝试，不能覆盖未完目标。新增池的记录也须与单席票据区分，避免把尚未授票的目录误读为损坏的执行席。用[甲乙场景](s77.md#walkthrough)和[十段判据](acceptance.md#s77-checks)核验两种领取顺序。

<a id="s78-host"></a>
## S7.8　工作台操作与安全恢复的宿主分工

[五段设计](s78.md)沿用单写宿主和现有工作台。分工与[验收记录](s78-validation.md)按[原号与效果计数](acceptance.md#s78-checks)核对。

| 阶段 | 模块与职责 | 边界 |
| --- | --- | --- |
| S7.8a | `office.html` 统一精确检索、选中对象和页面历史。`portfolio`、`design`、`team` 提供原件与显式关系 | 按当前可见范围双向查找，来源线索不产生新关联，导航不触发写操作 |
| S7.8b | `resource_center/needs` 与 `admission` 统一尝试判定，按原操作与租约展示在途。`grants` 与 `command_center` 分别提供资源许可和通道授权依据 | 试算不扣量。缺少旧证据标待核，不能按裸号串接或重建授权 |
| S7.8b | `graph` 检查等待环与前置，`wakeup`、`gateway` 和审批启用入口核对队首连续批准的范围。`engine` 在提交前复核原单和整组条件 | 未批准目标仍阻断后续选择。拒绝新增依赖冲突，保留停令和撤权。仅在[隔离仲裁器](../../crates/workflow-application/src/resources/restore.rs)扩展检查点与局部恢复，正式席不抢占 |
| S7.8c | `command_center/progress` 复用资源队列和原申请，提供同一阶段、阻因和下一条件。`office.html` 分列计数、问卷与通知 | 答复与启用分开，查看不写已读，本机问答不建执行单 |
| S7.8d | 页面预览与 `engine` 按同样的规则拆单去重。`command_center` 核对重复转单的原件。`portfolio` 区分内置快照与增量清单。`web` 与页面区分重启、失联及访问失效 | 宿主复核提交条件，预览不落单，重配不重交 |
| S7.8e | 页面复用导航主题和授权名册。`team`、`inbox` 与 `decisions` 复查名单、资格和独立性。`Office` 沿用原最低读取版本标记，首笔失权记录与 `1+roster` 同事务持久化，5.25 不能接管 | 本地反馈不上传，预览不发件。兼容旧单，缺省不启用新恢复方式 |

<a id="s79-host"></a>
## S7.9　从原件查询到计划执行的宿主分工

[S7.9 主设计](s79.md)按[路线图](roadmap.md)分段推进。沿用五包和二十项职责，新增接口均待实施与[验收](acceptance.md#s79-checks)。S79A–M 是清单标识，表中 # 号指 S7.9 事项。此处不启用 S7d。

**5.30.0 的起点**　[看板](../../crates/workflow-host/src/bootstrap/team.rs)的 `Plan.iteration` 只存数字。[设计草案](../../crates/workflow-host/src/bootstrap/design/plan.rs)按签认版派生待批卡。[清单](../../crates/workflow-host/src/bootstrap/portfolio.rs)把内置增量叠加到已导入的快照上。各页分别检索，[应用层游标](../../crates/workflow-application/src/query.rs)仅供进程内摘要查询。当前宿主没有通用 Filter、可发布的流程定义或 Sprint 账目。

### 复用位置与最小接口

| 位置 | 拟增加的类型或接口 | 约束 |
| --- | --- | --- |
| `workflow-domain` 的 `goals`、`scheduling` | `WorkflowVersion` 表达带类型的节点、边和转移条件，`SprintPolicy` 表达时间、目标、预算、混合四种边界。按显式事实校验流程、判定停止条件 | S79K–L（#71–73）。画布与表单生成同一份定义。拒绝悬空引用、无界循环和越权动作。混合模式先触及的停止条件生效，预算耗尽仍保留目标缺口。连续工作线可独立存在 |
| `workflow-application` 的 `query`、`flow` | `ObjectRef` 绑定工程、类型、原号和版本。`query(scope, filter, cursor)` 返回裁剪后的页与水位。`freeze(draft, facts)` 产生含有序节点、依赖、输入摘要、流程版本及权限边界的 `PlanRevision` | S79I、M（#67–68、#74–75）。共享视图保存经校验的 `Filter` 条件树和排序，字段与运算符按类型限定，接收人按自己的权限重查。冻结计划不随检索结果变化，动态建议只列差异，增删、改序和改版另行送核 |
| `workflow-adapters` 的 `port` | 适配三端的查询、提案与查回执能力。可选本地检索端口 `rank(allowed, query, limit)` 只接收已筛材料 | S79M（#74–75）。先按工程、主体、岗位及盲审隔离裁剪，再执行硬过滤，最后在获准集合内排序。RAG 只引用可回查的原件版本和片段，引用失效即撤下。索引滞后时退回结构化查询，不外发 |
| `workflow-store` 的 `disk`、`journal` | 按现有 `Tx` 键保存版本、关系和回执。为独立恢复工具提供只读的 `verify_chain(trusted_head, parts)` | S79H（#64–66）。核对独立保存的目标水位与逐段连续性。索引、树和画布布局可重建，不代替原件、票据或提交记录 |
| `workflow-host` 的 `bootstrap` | 拟增 `views` 汇合各页只读投影，`planning` 装配冻结、核准和选单。其余沿用下表各入口 | `Office`、`Job` 和进程代次留在宿主。应用层通过显式事实判定，不反向依赖宿主私有类型 |

**三端共用界面**　Codex、Claude Code、Antigravity 拟共用对象定位、筛选条件、页游标、差异预览、阻因与原回执格式。宿主从绑定取得主体和能力，端名不参与授权。分页、计数、图边、导出和引用均在返回前重核可见范围。游标绑定主体、上下文、查询摘要和水位，跨岗或过期重查。主控决定仍走 Web。只读 MCP 保持摘要权限，Antigravity 沿用独立协作岗，自动派发仅限原绑定 Codex CLI。

### 由原入口负责的变化

| 清单与事项 | 现有入口 | 设计落点 |
| --- | --- | --- |
| S79A（#47–48、#63） | `portfolio`、`design/plan`、`team` | 按显式关系双向定位清单、需求、基线、实施核准与执行单。分列未导入、增量、缺档和冲突。按基线摘要、卡号核对实施授权，再单独建单，重放查回原号 |
| S79B（#49–50） | `team::goal`、`portfolio` | 在原单签收之外逐条核对本版应交条款和有效实证，按条款去重，缺项阻止误关。历史 11 项缺口独列来源和核验结果 |
| S79C–D（#51–53） | `engine/recovery`、`codex`、`team` | 按原单、尝试、操作号、代次和持票者核输入与回件，留存处置者和依据。按规范身份持久记录污染、参与史和失权，取件、提交和签认前复查。重启或再启用不清污染、不复活旧票 |
| S79E（#54–57、#62、#76） | `command_center`、`gateway`、`resource_center`、`scheduler` | 分开保存答复、启用、授权成员、计划顺序、通知确认及操作审计。按原申请和操作反查。`Office.history` 只保留最近 150 条，不用它重建授权。标题中的优先级只是文本，实际排序读取 `fair` 的显式设置和等待记录 |
| S79F（#58–59） | 应用层 `maintenance`、`history` 与宿主隔离入口 | 仅在独立目录执行预定义验证步骤，核受测输入、构建摘要、差异及临时资产归属。按旧缺陷号查失败方案、修前复现、修后验证和相邻回归。检索命中不重开 |
| S79G（#60–61） | `engine`、`scheduler`、`command_center/audit` | 沿升级后首张自然获准且实际执行的原单，从逐次预扣、票与回件核到签收和后继。按阶段、触发原因统计人工动作次数和耗时，分列批准、签收、故障接管和人工传话 |
| S79J（#69–70） | `team`、`resource_center/graph`、`admission` | 从同一快照生成资源树、工单树及依赖图。区分包含、关联、前置、等待持有者和真实占用。多父节点按原号引用，遮蔽无权查看的端点。拖动布局不改依赖，改边另走防环与授权范围复核 |

**计划顺序与队首**　现有 [Budget.groups](../../crates/workflow-host/src/bootstrap/gateway.rs) 是集合，[choose](../../crates/workflow-host/src/bootstrap/resource_center/wakeup.rs) 按 `Office.items` 原序查找，[graph](../../crates/workflow-host/src/bootstrap/resource_center/graph.rs) 还用原号二分定位。保留物理顺序。拟由 `planning::order` 提供同一份目标序列和位置映射，供审批预览、前置冲突检查、调度说明与实领共用。旧单默认沿用原序和队首连续核准规则。显式顺序须另批并绑定版本，列全受影响的未完目标及未批、暂挂等阻断项，不能靠遗漏目标越过阻断。队首和前置按计划位置核对，组内仍按原单顺序。先核原在途，再在允许的范围内按计划和就绪条件选单。撤销、收窄、停令始终生效。

### 提交、冷开与灾备

1. **提交。** 查询和页面预览不写。新增协作命令复用 `POST /api/team`，按主体、请求号和请求摘要核对 `team_receipts`。在同一 [Tx](../../crates/workflow-application/src/ledger.rs) 内复查 `Office.revision`、对象版、权限、停令及原件，原子提交变化、审计与回执。同号异义拒绝，重放只确认原结果。既有 `/api/command` 仍查 `web_requests`。若两路均能从同一实施卡建单，须在事务内共查卡号与原单的唯一关联。
2. **执行。** 新流程发布后只绑定明确采用该版的实例。实领仍由 `engine::dispatch_checked` 复算资格，同时记整组租约、执行席、通道预扣、适用的 Sprint 消耗与在途。提交后才启动。重启先按原操作核效，未决保留预扣和占用，不凭计划或检查点补发。新代次另核额度。
3. **兼容。** 旧库无新增记录时保留原数字迭代、审批和原单语义，不推导历史 Sprint 或计划许可。首笔旧版无法安全理解的写入同事务提升 `office/resource_schema` 最低读取版本，保留 `serial_s77` 与既有失权约束。旧读者拒开，标记缺失但新事实已存在、版本未知或引用断裂时停写核对。
4. **独立恢复。** [现有恢复](../../crates/workflow-store/src/disk.rs)要求原根当前水位匹配且无待核提交。拟在宿主包另设[离线入口](s79-recovery.md)，独立保管受信构建与资产清单，逐项核对账本、配置绑定、程序摘要、回件和外部依赖，凭据单独受控。隔离演练只重建到新目录，核对停令、原号、未决、实占和恢复耗时。正式交权另验旧写者隔离、唯一锁和独立核准，入口无权启派、代签或解除停令。

## 源码现状与目标映射

| 范围 | 已实现和可验证 | 仍待实现 |
| --- | --- | --- |
| [goals.rs](../../crates/workflow-domain/src/goals.rs) 与 [flow.rs](../../crates/workflow-application/src/flow.rs) → `goals`、`planning` | 单个结构化目标、条款与范围、拓扑校验、基线冲突、当前覆盖、取消与补单授权、按范围查历史 | 自然语言提案、多目标组合、独立计划版本及真实审批来源 |
| [work.rs](../../crates/workflow-domain/src/work.rs) 与 [review.rs](../../crates/workflow-domain/src/review.rs) | 领取与交还、尝试和任期、冻结替换稿时升版、按分支双席独验、退回重修、失效补验与签收。按主体和已知上下文查历版参与 | 完整工单阶段、工作树文件接入、真实上下文来源及资格证明 |
| [scheduling.rs](../../crates/workflow-domain/src/scheduling.rs) 与 [dispatch.rs](../../crates/workflow-application/src/flow/dispatch.rs) → `scheduling`、`resources` | 模拟时钟下按老化后的级别、就绪序号和工单号排序，核对逻辑槽与岗位容量，拒绝无特别审批通道的 P0 | 真实时间源、优先级继承、跨工程仲裁、真实观测与让出恢复 |
| [collaboration.rs](../../crates/workflow-domain/src/collaboration.rs) 与 [team](../../crates/workflow-application/src/team/) → `collaboration`、`decisions` | 本机目录与名单冻结、按岗收件、逐级委托、重复上报归并、双席复核、五层知识引用失效 | 外部目录可信绑定、跨 IDE 多方收发及真实执行效果核验 |
| [health.rs](../../crates/workflow-domain/src/health.rs) 与 [supervision.rs](../../crates/workflow-domain/src/supervision.rs) → `health`、`agents` | 模拟两轮观测、实质进展、连续停滞、共因归并和有限提醒。核对检查点、受限子代理与交回 | 真实宿主观测与绑定、实际提醒送达和外部恢复证明 |
| [continuity.rs](../../crates/workflow-domain/src/continuity.rs) → `migration`、`recovery` | 清单逐项对账、拟议换代、确认丢失后的只读绑定选择 | 迁移执行、独立签收、在线换代、跨目录交权与异机灾备 |
| [跨包基础流程](../../crates/workflow-host/tests/offline.rs)及 [S3 验收](s3-acceptance.md) | 三端模拟、两线程竞争、同源登记、回执重放。基础工单显式领取，目标流程在应用层自动续领 | 跨厂商身份与完整授权、工作树合入及通用知识服务 |
| [并行实时维护](maintenance.md) → `maintenance`、`testing`、`defects`、`remediation` | [维护控制](../../crates/workflow-application/src/maintenance.rs)、[修复演练](../../crates/workflow-host/src/remediation.rs)覆盖隔离策略、浏览器诊断和临时 Git 回退，详见 [S6 实测范围](lab-checks.md) | 正式维护预算、真实桌面独占、生产巡检与修复授权、宿主外独立恢复 |

**S3 调用链。** [受信离线驱动器](../../crates/workflow-host/src/driver.rs)通过 `start_goal` 登记一次目标，后续编辑用 `set_goal`。业务回复经过 `reply_at` 原子检查时钟、身份与命令。首次成功后、冷启动或可执行条件改变时，`advance` 在独立事务中消费已提交事件、派生可执行范围并沿原命令规则实领。历史重放只读。[监督入口](../../crates/workflow-application/src/flow/supervision.rs)复核检查点、参与史和原件。`progress` 返回当前覆盖、持有人、等待原因、责任岗、下一条件和最近的异常建议。`integrate` 只登记与签收版本绑定的合成验证结果。逻辑职责可以分布在多个文件中，监督记录和事件处理不增加领域模块。[`proptest`](../../crates/workflow-host/Cargo.toml) 限测试依赖。

**办理与回退。** `cancel_assignment` 在同一事务复查目标版、承办单、依赖后代和停令。S3 对在办后代采取保守策略，需先收束再替换上游。有历史签收的后代保留原结果，前置单或版本变动后等待 `revalidate_inputs` 的独立新证据。原始发件投影只描述最后一个已消费工单事件，取消、基线和审批的现状由 `progress` 读取。切勿用投影决定是否领取。每次升级的反例纠偏需要 `correction` 交回对应依据，触及最终阈值时暂停该项。

**S2.1 核心增补。** [历史契约](defect-history.md)把 `defects` 从维护专属前置到工单核心，仍为五包二十个逻辑模块。[档案](../../crates/workflow-domain/src/defects.rs)与[关系](../../crates/workflow-domain/src/defect_links.rs)为同一个领域模块内的纯规则。应用层 [history](../../crates/workflow-application/src/history.rs)校验身份、原件、命令、槽位与版本并提供只读检索。存储复用 S2 事务及备份。适配器不新增写入口，宿主只在离线测试注入历史材料。

**S2 已实现。** [事务视图](../../crates/workflow-application/src/ledger.rs)按键取值、条件变更、分段扫描。[存储](../../crates/workflow-store/src/disk.rs)负责目录身份、唯一锁、全提交水位、增量导出、校验与隔离副本激活。[证据](../../crates/workflow-application/src/evidence.rs)按内容封存。[控制](../../crates/workflow-application/src/control.rs)核对局部停令和接管。[收发与效果](../../crates/workflow-application/src/operations.rs)手动消费、原号对账和规则预演。[只读端口](../../crates/workflow-adapters/src/port.rs)只给宿主绑定的静态调用方提供裁剪摘要。见 [S2 实测及边界](s2-acceptance.md)。

每次新建 `OfflineHost` 都从空账本开始。`Service::inspect` 返回整份快照，仅供离线核验。S1 适配器的 `issue` 返回包含原始依据的 `Outcome`，`lookup` 只查原号。`send` 为精简调用保留 `Err(Error::NoReadyItem)` 表达，内层空结果已随事务提交。复核改为 `TakeReview → packet → Respond`。详见 [S1 验收与接口差异](s1-acceptance.md)。下文是目标契约。

## 共享类型与版本

各编号使用独立 Rust 类型，禁止用裸整数互换。持久记录由归属模块定义合法变化，应用组合判定，存储负责原子提交。时间、能力、授权与原件证明均显式传入。

| 标识 | 使用规则 |
| --- | --- |
| `project_id / goal_id / goal_version / clause_id` | 目标基线逐版冻结，条款保留稳定编号。变更先计算影响范围，未受影响的工单保留原版关联与复用依据 |
| `plan_version / origin_task_id` | 拆分、依赖或分工调整推进计划版本。别名和替代单保留原单引用，不重置参与史及反例计数 |
| `task_id / revision / candidate_digest / row_version` | 工单引用适用目标版。仅本单目标、验收条件或已提交候选实质改变才开新修订。退回、同版补证、重连均不换版。每次写比较并提高行版本 |
| `actor_id / role_id / agent_id / session_id / context_id` | 分别指经核验的稳定主体、岗位、代理、会话和上下文。IDE 是入口，供应商与模型是执行选项。换端、换模型、重建代理或换上下文均保留主体参与史 |
| `surface_id / adapter_id` | S4b 按具体产品入口和适配实现分别编号。实测结论只对原实例、版本、方向和有效期内的绑定适用。入口不能替代主体或会话 |
| `attempt_id / owner_epoch` | 新尝试另编号，重授办理权提高任期。原岗重连先核原尝试与在途记录 |
| `resource_id / lease_id / fence` | 每次分配新租约，重授同一资源槽提高栅栏。不同共享槽独立校验 |
| `active_instance / generation / schema_version` | 热重启更换协调实例并提高框架代次。库格式独立演进。换代不改尝试、任期或栅栏，不续批授权 |
| `maintenance_run_id / test_plan_digest` | 一轮维护运行引用触发来源和冻结检查方案。方案绑定步骤、预期、容差、验收基线、相邻回归范围与停止条件。重放沿用原号，变更方案须重新审定并另开运行 |
| `baseline_digest / environment_digest` | 受检基线含源码、构建产物和依赖。环境覆盖测试数据、显示参数、运行程序和适配器版本。每份结果另记实际受检构建摘要，区分原版、修复候选与合入结果 |
| `defect_id / defect_fingerprint` | 缺陷号关联原单和历次复现。指纹由版本化规则归纳工程、对象、组件或路由、动作、条款与异常特征。逐次保存实际版本、证据和影响范围，修复候选复用原单的 `candidate_digest` |

## 二十个领域模块

表中调用方均为应用层用例。接口简写列出输入类型与成功值，统一用 `Result<T, RuleError>` 表达规则拒绝。成功值可以是等待、建议或拟提交的变化。输出不得自行改库、发件或执行外部操作。

### 目标、计划、工单历史与调度

| 模块 | 唯一职责与所管状态 | 调用方及接口 | 拒绝或暂停条件 |
| --- | --- | --- | --- |
| `goals` | 裁定目标基线和条款覆盖。保存逐版范围、排除项、指标、变更依据 | 目标变更处理器调用 `revise(&Goal, GoalChange, &Coverage) -> GoalDelta` | 旧基线或无权改范围时拒绝。条款未覆盖、证据失效时不得结项 |
| `planning` | 校验分解与依赖。管理条款到工单的映射、父子图、强依赖、里程碑及迭代基线 | 拆单与重排处理器调用 `validate(&Plan, &Goal, PlanPatch) -> PlanDelta` | 条款版本失配、分解或合并等待图成环、并行写集交叠时拒绝 |
| `work` | 裁定原单状态与办理权。管理来源映射、行版本、修订、候选、尝试、任期、阻塞与交付记录 | 工单处理器调用 `apply(&WorkState, WorkCommand, &Proofs) -> WorkDelta` | 同源异义、旧版、旧任期、非法跳转、缺本版必需判定时拒绝 |
| `defects` | 常规工单与可选维护共用历史。管理缺陷号、发生、历轮修复、失败经验和可撤回关系 | 应用调用 `Dossier::apply`、`defect_links::apply` 和 `search_history`，并发时比较原单或关系版本 | 同源异义、关系环、旧反例和自验拒绝。相似只供检索，无法证明当前构建包含最新修复时不重开 |
| `scheduling` | 排序并判断协作式让出。管理就绪顺序、等待图、老化、继承、越过次数与让出请求 | 领取与续领处理器调用 `select(&Queue, &Eligibility, &CapacityView, InstantUtc) -> Selection` | 拒绝无特批 P0 与不安全让出。无合格项返回等待依据。排序不产生持票人 |

依赖满足、交付、退回和释放等事件触发一次重评。空等记录责任岗、解锁条件和最早复查时间。正常接续不依赖健康心跳。详见[工单状态](work-items.md)与[调度规则](scheduling.md)。

### 资源、代理与通信

| 模块 | 唯一职责与所管状态 | 调用方及接口 | 拒绝或暂停条件 |
| --- | --- | --- | --- |
| `resources` | 裁定整组准入、结算与释放。管理规范池、容量、预算窗口、预留、租约、栅栏与实占凭据 | 资源仲裁处理器调用 `assess(&Pools, ResourceCommand, &UsageProofs) -> AllocationDelta` | 容量不足、观测过期、受控能力缺失或旧栅栏时禁用相关分配。释放未知保留占用 |
| `agents` | 裁定代理绑定、派生与交接。管理代理谱系、岗位会话、上下文来源与暴露史、在途子项 | 绑定与交接处理器调用 `bind(&Registry, BindingRequest, &HostProof) -> BindingDelta` | 身份或来源不明、旧写者未隔离、子代理索取主票或越权再派时拒绝 |
| `providers` | 裁定调用路由与替换资格。管理供应商能力、模型版本、可用性、调用号与结果状态 | 模型调用处理器调用 `route(&Catalog, CallSpec, &CallHistory) -> RoutePlan` | 数据边界、工具能力或成本上限不符时拒绝。前次效果未知时禁重发及切换补发 |
| `collaboration` | 裁定收件与分支归属。管理名单版本、岗位收件、竞争胜出者、回件及替代关系 | 消息处理器调用 `advance(&Exchange, MessageAction, &Directory) -> ExchangeDelta` | 空名单、越权、同号异文、失权取件或已被替代的分支不得生效 |

**跨工程的同一设备或预算池只认一个仲裁者 `arbiter`。** 各工程保存原申请与仲裁凭证。不得从各自缓存余额独立授予。仲裁者按规范资源号串行核整组预留，同一调用只结算一次。工程账本与仲裁记录分开提交，结果不明时按原操作号对账。部分成功先补偿，核实全部释放前保留占用。详见[运行与容灾](operations.md)。

### 决定、知识与交付

| 模块 | 唯一职责与所管状态 | 调用方及接口 | 拒绝或暂停条件 |
| --- | --- | --- | --- |
| `decisions` | 裁定委托、汇总与决定效力。管理请求树、授权上限、汇总规则、分歧、决定及落实回件 | 请求处理器调用 `resolve(&RequestTree, &Replies, &Mandate) -> Resolution` | 循环委托、超预算或越权定案时拒绝。必需意见缺失待核，保留审批交原有权人 |
| `knowledge` | 选择可见且可追溯的上下文材料。管理工程知识、决策引用、工作线知识、任务及临时上下文的版本、来源、失效与访问范围 | 上下文装配器调用 `assemble(&Index, ContextSpec, &ReadGrant) -> ContextPack` | 越域、过期、来源断裂或盲包泄露时排除材料。必需原件缺失时暂停 |
| `review` | 裁定独立资格与本版验收依据。管理全历史参与索引、必需席、自检、结论、反例与补证 | 复核和签收处理器调用 `evaluate(&ReviewState, ReviewAction, &Participation) -> ReviewGate` | 主体冲突、上下文污染、候选漂移或证据类型不符时拒绝。缺席不算通过 |
| `integration` | 裁定合入资格与合入结果。管理目标引用、预期基线、候选摘要、联测证据、合入操作及回读 | 合入处理器调用 `prepare(&Target, &Candidate, &Checks) -> MergeIntent` | 目标提交漂移、冲突、联测失效或审批不符时暂停合入。交付不授予发布权 |

**独立性按原单全历史校验。** 参与索引含别名、替代单、实际贡献子代理与整合者。历版作者不得复核或签收该单，历版复核主体不得转任作者或再占复核席。盲审与操作复核分席。修订可由原作者继续制作。补位前核实旧分支终止，保留必需席和原记录。新候选另核授权、主体历史与上下文，先无材料自检，再向同一已核实例交最小只读材料。新上下文不能消除主体冲突。详见[代理与上下文](autonomy.md)和[分支与汇总](communications.md)。

**合入按目标基线比较并交换（CAS）。** 适配器只可在目标引用仍等于预期基线时原子更新。比较失败保留双方并重新验证，禁止覆盖目标。确认丢失先查原操作及实际目标，未核清前不再合入。

### 授权、健康与连续性

| 模块 | 唯一职责与所管状态 | 调用方及接口 | 拒绝或暂停条件 |
| --- | --- | --- | --- |
| `permissions` | 裁定动作与读取范围。管理主体授权链、策略版本、审批、撤销和各级停令 | 命令、查询与执行前检查调用 `authorize(&Policy, &Principal, &ActionScope, InstantUtc) -> Grant` | 来源不可信、超范围、过期、已撤销或命中停令时拒绝相应动作。解停须逐项核原令 |
| `health` | 判定停滞与恢复建议。管理最近活动和实质进展、失败轮次、共因故障、检查点与提示去重 | 异常检查处理器调用 `assess(&Progress, &Observations, &InFlight) -> Advice` | 未加载只查原绑定。缺两次有效空闲、存在停令、在途、未决或已提示时禁止再次提示 |
| `migration` | 裁定迁移覆盖与批次交接。管理源清单、对象映射、落地版本、签收、差异与回退点 | 迁移处理器调用 `check(&Inventory, &Batch, &Handoffs) -> MigrationGate` | 漏项、路径冲突、必需项排除、前置失效或签收冲突时阻断相关批次 |
| `recovery` | 裁定唯一写入者及恢复步骤。管理生效实例、代次、最终水位、备份恢复点、停写与交权回执 | 切换和灾备处理器调用 `reconcile(&Head, &RecoveryProofs, &Lookup) -> RecoveryPlan` | 旧写者未隔离、快照有缺口、停令不明、外部效果未结或原号证据矛盾时保持停写 |

迁移和热重启共用交权互斥，提交前重新比较旧映射、实例、代次与范围水位。恢复默认只读，重新核对身份、停令、在途、实际占用和旧凭据失效后才可申请开放写入。健康建议不能代为交权。详见[迁移与重启](continuity.md)。

### 并行实时维护

维护线调用核心的 `defects`，既不另建缺陷库，也不拥有重开权限。

| 模块 | 唯一职责与所管状态 | 调用方及接口 | 拒绝或暂停条件 |
| --- | --- | --- | --- |
| `maintenance` | 裁定本轮可申请的检查范围。管理模式、触发来源、运行进度、冷却和预算上限 | 维护用例调用 `decide(&Mode, &Trigger) -> Plan` | 关闭、命中停令、触发重复、自身事件递归或预算耗尽时不派新检查 |
| `testing` | 核对冻结方案、受检版本、环境与逐步证据，区分通过、失败、受阻和无法判定 | 测试用例调用 `assess(&TestPlan, &Build, &Observations) -> TestResult` | 方案或构建漂移、必需步骤缺证、目标失焦或环境不可比时不得判通过 |
| `remediation` | 依据风险、修复范围与验证结果提出下一步。管理关联原单、候选、尝试上限和回退点 | 修复用例调用 `advance(&Repair, &Checks, &Mandate) -> RepairPlan` | 越权改基线、自验自签、缺独验、同因反复失败或无可行回退时阻断自动合入 |

维护是可选的平行工作线，与业务线共用工程账本、命令入口、资源仲裁和各级停令。`health` 只识别进展异常并提供建议。`maintenance` 接收获准的事件、检查请求或到期条件。`Trigger` 携带来源、受检版本、现有运行、停令、预算和时间快照。`maintenance::Plan` 仅建议本轮检查，不改变业务计划。应用层再向 `permissions` 核权，由 `work`、`scheduling`、`resources` 按普通工单规则处理。不得另设派单器或重复健康心跳。详见[并行实时维护](maintenance.md)。

| 模式 | 本轮动作上限 |
| --- | --- |
| 关闭（默认） | 不主动采集、不派新检查。降至关闭后仍核对在途效果和资源释放 |
| 观察 | 只读获准的既有信号，登记异常与证据引用，不主动操作界面 |
| 诊断 | 可申请在隔离环境主动复现、执行测试和取证，不修改受检工程 |
| 自动修复 | 可在独立工作树制作修复候选。独验和签收通过后等待有权人批准本次合入 |
| 自主管理 | 仅在有效预授权内，由 `integration` 对已独验并签收、可逆且低风险的候选执行自动合入。其余转审批或待核 |

模式只限定动作上限。执行每个外部步骤前重核模式、策略版本、授权、停令和栅栏。降级或撤权立即阻断超范围新动作。维护岗不能改写验收条款、参考图、容差或必测清单，不能给自己的修复签收、批准合入或授予发布权。验收基线调整须经独立的目标变更流程，并重验受影响的候选。

**防循环。** 同一来源事件重放只查原运行。对同一对象、受检基线、环境和方案的同因并发请求合并，保留各来源。维护产生的日志、取证和状态更新不得再次触发自身。修复后复测显式关联原缺陷和新候选。重复失败沿原单累计，不因换版、换会话或重启清零。达到次数、时限或费用上限时停止自动尝试，合并升级一次，无关工作线继续。

## 应用层接口

### 写入事务

1. 宿主核实来源、工程和绑定。应用先核查阅权，再按 `(project_id, command_id)` 查原主体、规范语义摘要与结果。摘要覆盖动作、对象、适用版本、分支和参数，排除连接、传输时间和重连代次。同号异义或主体冒用拒绝，不泄露原件，不占用或覆盖合法编号。
2. 新动作在同一短事务重查去重键、停令、策略、授权、绑定、实例与代次、行版本、任期及适用栅栏。按需读取同一水位的领域状态。新登记与新领取各用独立命令，工作线繁忙仍能收件。
3. 一起提交合法变化、命令结果、事件和必要的发件记录。竞争领取同时记录胜出分支、工单预留和本地占用。需要外部分配时先存意图，提交后按 `operation_id` 请求仲裁，全组确认且复查通过才激活办理权。事务内不等待模型、设备、Git 或消息。
4. 回件按来源和事件号去重，逐岗收件另以 `(project_id, message_id, branch_id, role_id)` 唯一登记。验证原操作和当前资格后归并结果、结算和后续事件。迟到或冲突件留作待核证据。已收件、已执行和已签收分别记账。

### 命令终局、临时拒绝与待核回执

以下类型仅示意领取命令如何区分结果。事务闭包以成功值携带可提交的业务终局，存储失败另行报告。

~~~rust
enum ClaimOutcome {
    Claimed(Ticket),
    Reserved(OperationId),
    NoReadyItem(WaitReason),
    Rejected(RuleError),
}

enum CommandStatus<T> {
    Committed(Receipt<T>),
    Retryable(RetryAdvice),
    Pending(ReconciliationKey),
}
~~~

| 结果 | 提交边界与重放 |
| --- | --- |
| `Committed` 已提交 | 保存原主体、摘要、终局、依据版本与回执。含成功、确定性业务拒绝和可信快照证实的 `NoReadyItem`。后两者无工单变更，仍提交结果。重放按当前查阅权只读返回，历史票据不能恢复写权 |
| `Retryable` 临时拒绝 | 仅限确证未受理或整笔已回滚，且无在途或外部效果。无业务终局，原号原义按退避上限重试并重新核权 |
| `Pending` 待核 | 提交结果或外部效果不明，按原命令号和操作号核对。禁止重发、换号补做或释放未明占用。账本不可读先停写。核实后补记尚缺结果，已提交的意图回执保持原样 |

`Reserved` 仅证明预留意图已提交。外部分配另查操作号，确认命令提交 `Claimed` 后才有票。意图已提交与外部效果待核可同时存在。

例如命令 `C1` 在队列为空时提交 `NoReadyItem` 和当时的等待依据。随后新单入队，另一端重放 `C1` 仍只看到原结果。**新领取必须用新命令号 `C2`**。存储无法读取时不能推断队列为空。归档后保留拒绝旧号复用的索引。对应[验收 F1、F2](acceptance.md)。

### 领域事件与只读投影

事件信封包含 `project_id, event_id, seq, kind, schema_version, command_id, causation_id, correlation_id` 及主体、适用对象版本、时间和证据引用。工程内按提交序号追加，投影按事件号去重。命令终局可单独留存，空结果不制造领取事件。

| 已提交事件示例 | 消费方和允许的下一步 |
| --- | --- |
| `GoalRevised`、`WorkCancelled`、`EvidenceInvalidated` | 目标处理器重算受影响条款，复查原单和未决后才可提交补单请求 |
| `CandidateFrozen`、`ReviewReturned` | 复核处理器核资格或保留反例，旧版回件不能推进新版 |
| `WorkDelivered`、`LeaseReleased` | 调度处理器重新选择可领项。交付后集成处理器按目标要求另验合入条件 |
| `GenerationChanged`、`OperationReconciled` | 恢复处理器重核绑定与未决，不能直接放行旧凭据 |
| `MaintenanceRequested`、`TestPlanFrozen` | 维护处理器按模式和来源去重。只有获准的冻结方案才能申请隔离环境、执行席位和所需设备 |
| `TestRunRecorded`、`DefectReproduced` | 缺陷处理器核对原件、归并指纹并登记复现。修复处理器按模式和预算申请关联工单，缺证时只请求补证 |
| `RepairVerified` | 修复候选沿用 `CandidateFrozen` 进入独验。独验通过后，合入处理器另核本版候选、批准或预授权与目标基线 |
| `MergeConfirmed`、`RegressionDetected` | 对实际合入版本执行获准的观察。按 M4 有证据地确认复发后重开原缺陷，暂停受影响的后续合入，另核回退或向前修复 |

自动推进按 `(project_id, consumer_id, event_id, rule_version)` 去重，后续命令与消费记录一并登记。S3 在单工程固定规则下使用独立的 `flow/coverage`、`flow/integration`、`flow/schedule` 消费位置。一个消费方处理过的签收仍须由其他消费方分别核对。重放重建投影时禁发外部动作。`query(&Principal, Query, Cursor) -> Page<View>` 只返回当前可见字段、快照水位、下一游标和滞后量。缺号则停读并从已验快照重建。看板、搜索、导出和盲审视图共用访问规则。任何写入均回到命令入口。

### 端口与实现方

S4b 的本机摘要接受开放的 `surface` 标识，只协商协议 1 的 `observe`。身份来自宿主验证的岗位凭据。S1 的三端枚举仅用于离线模拟。[插件与 Skill 契约](plugins.md)中的其他能力仍属设计。Skill 不能生成已核验主体、独验预检证明、原生执行回执或审批。

**依赖落点。** 当前 MCP stdio 子集由 `workflow-host` 的独立程序处理。领域层不引用协议 SDK。后续若另获授权接入更多协议，拟由 `workflow-adapters` 转换为应用层请求、观测、权限与效果回执。工具取舍、分版本试验和失败降级见[接入与开源计划](integration-plan.md)。

| 应用层契约示意 | 实现与边界 |
| --- | --- |
| `execute(&VerifiedCaller, Command) -> CommandStatus<Outcome>`、`lookup(&Principal, CommandId) -> ReceiptView` | 应用实现，端适配器调用。查旧结果与提出新动作分开，接入层错误在核权前不产生业务回执 |
| `Ledger::transact(impl FnOnce(&mut Tx) -> Result<T, TxError>) -> CommitResult<T>`、`ReadStore::page(Cursor) -> EventPage` | 存储实现。事务内读取、比较条件和提交一体完成，确定回滚与提交未知分别返回。每工程一份私有业务账本 |
| `EvidenceStore::seal(StagedObject) -> VerifiedRef` | 存储实现。事务外封存回读，事务内只关联核验后的引用。无引用临时件隔离对账 |
| `Arbiter::reserve(Bundle) -> AllocationReply`、`EffectPort::execute(Intent) -> EffectStatus`、`EffectPort::lookup(OperationId) -> EffectStatus` | 适配器接唯一分配方及外部执行端。模型、消息、设备、文件与 Git 按原号执行、查询或补偿。能力不足时限制为预演或待核 |
| `IdentityPort::verify(Connection) -> VerifiedCaller`、`Clock::sample() -> TimeProof` | 宿主装配可信身份、能力与时间来源，接通固定入口。时钟不可信时暂停依赖期限的动作 |

端口表省略外围错误类型。S2 已接入 SQLite，写入前在同一事务内核对版本、岗位、上下文、停令和未决。内存和持久实现共用同一套契约测试，覆盖空队列重放、并发、回滚、确认丢失和重复回件。S3 的离线依赖调度与 S3.5 的本机顺序接续分别验证。[S5d 热重启](s5d-acceptance.md)限隔离演练，正式升级仍按原库冷切换核验。

### 维护适配器与操作边界

以下六个适配器拟放在 `workflow-adapters`，由 `workflow-application` 定义端口，`workflow-host` 按实测能力装配。调用沿用 `EffectPort` 的操作号、意图和查询契约。表中只列各自的专用输入与成功结果。适配器交回观测或执行回执，不写业务状态，不裁定缺陷、验收或合入。

| 适配器与建议接口 | 调用范围和证据 |
| --- | --- |
| `browser` · `step(&BrowserStep) -> BrowserTrace` | 在隔离浏览器上下文核对目标来源、页面和元素，记录动作前后的 DOM、可访问性树和断言结果。跳出许可范围即停 |
| `desktop` · `interact(&DesktopStep) -> DesktopTrace` | 核对桌面会话、进程、窗口、控件与焦点后执行单步输入。记录前后状态和实际响应。失焦、用户接管或租约失效即停 |
| `visual` · `compare(&Reference, &Frame) -> VisualDiff` | 按冻结的裁剪区域、显示参数、遮罩和容差生成差异。只保存获准区域的脱敏证据，不更新参考图 |
| `diagnostics` · `collect(&ProbeScope) -> DiagnosticTrace` | 限定进程和时间窗，按步骤关联异常、日志与性能样本。先过滤凭据和无关窗口内容，标记缺失信号 |
| `test_runner` · `run(&TestPlan, &Sandbox) -> RunTrace` | 按冻结方案执行用例，逐步记录预期、实际、退出状态、超时与跳过项。启动成功不代表通过 |
| `sandbox` · `prepare(&Snapshot) -> Sandbox`、`release(&Sandbox) -> ReleaseProof` | 分别准备原版与候选的隔离副本，固定构建、依赖、配置和合成数据。隔离真实账号与外部写入，核清残留后才确认释放 |

**桌面独占与抢占。** 共用前台焦点、键鼠或剪贴板的浏览器和桌面操作按实际交互会话归入同一独占池，跨工程、跨 IDE 也只能有一个持有者。无法证明独占时禁止注入输入。用户介入、锁屏或状态不可见时立即停止自动输入，不解锁、不抢回焦点。基准 P0、P1 只能按[协作式抢占规则](scheduling.md)请求安全让出。持有者在步骤边界核清效果、保存检查点、确认释放后才能重授。未决点击不能重放，未证释放保留占用。恢复须重领租约、核对新栅栏和界面状态。

**版本隔离与独验。** `testing` 按同一冻结方案和可比环境分别核对原版稳定失败、候选通过、相邻回归通过。原版与候选各用独立数据副本，证据绑定运行、步骤、实际构建和环境摘要。原版重置前后同一断言连续两次以同一方式失败才确认稳定复现。无法复现、结果波动或仅有截图线索时保留待核。`review` 按原单全历史核验独立主体与必需席位，作者自测不能抵独验。`integration` 基于实际目标在隔离副本重建组合候选、重验并条件合入。目标漂移使原合入资格失效。合入后复查实际版本与原故障路径，恢复有证才关闭。回退须单独核权并保留后续提交。

**宿主外独立恢复入口。** 仅维护线失联时，隔离其未决动作，由独立岗位核查业务进展。若固定入口和协调进程一并失联，拟由与受检构建和故障宿主进程隔离的可信运维程序取得工程唯一锁，只读核对现场，无需原进程响应。由 `recovery` 校验旧写者隔离、代次、账本水位、停令、在途回执与实占。证据不足保持停写，经故障范围外的有权人独立核准后只向一个有效实例交权。入口本身没有派单、代签或解除停令的权限。

## 旧实现如何退出

| 现有 Python 范围 | Rust 目标 | 切换依据 |
| --- | --- | --- |
| `ops/kmhub/engine.py`、`dispatch.py`、`progress.py`、`route.py` | 领域工单、调度和应用命令 | 同源跨端去重、版本冲突、独立退回、签收和续领通过 A、B 组验收 |
| `ops/kmhub/storage.py`、`schema.py`、`lane_view.py` | 账本、版本转换与只读投影 | 模拟崩溃可恢复，旧库只读核对，未解释差异为零 |
| `health/`、`transfer/` | 领域健康与切换策略、应用层检查点、外部适配器 | 现有合成向量逐项移植，新增停写和回退演练 |
| `ops/adapters/`、`ops/kmhub/entry.py`、配置与工具脚本 | Rust 端适配器、命令行与宿主 | 三端分别核实能力，兼容工具名和协议行为，丢失确认也不重复办理 |
| `ops/board.html`、指标与等待工具 | Rust 查询、导出与事件订阅，展示端只渲染 | 状态、计数、权限和证据与账本一致，客户端没有独立的业务裁决 |

现有 Python 树暂留作行为对照。Rust 测试不加载 Python，不使用跨语言桥接，也不调用旧命令。按能力逐项替换，旧行为与第四版设计冲突时先补反例再迁入。切换前只读比对，冻结旧入口并核对最终水位后一次交权，禁止双写。源工程未初始化时无需迁移数据。

## 验收对应

[78 项验收](acceptance.md)保留 A–I 原 52 项和 J–L 18 项，另增 M 组 8 项。源码测试数量不能代替场景验收。未实现或未测的能力不得计为通过。

[S3.5 的 BO-01 至 BO-10](acceptance.md#self-host-checks)另验本地 Web → Rust 单写宿主 → 受限执行及复核 → 指挥者处置的完整路径。三种退出、重复输入及空等恢复分别留证，不改变原场景的归属或通过数。

| 场景 | 重点核对的调用关系 |
| --- | --- |
| M1–M8　缺陷历史 | `defects` 与应用历史命令共用 S2 账本，按原号确认新证据、按版本纠正关系。维护线关闭时仍可用 |
| J1–J6　维护与资源 | `maintenance` 经 `permissions`、`scheduling`、`resources` 约束模式、触发、独占与让出。宿主失联另验 `recovery` 的独立入口 |
| K1–K6　图形界面发现与证据 | 六个适配器交回逐步证据，`testing` 核版本与可判定性，`defects` 归并并保留复现条件 |
| L1–L6　修复、独验、合入与恢复 | `remediation` 关联修复和反例，`review` 独验，`integration` 条件合入。回归时核对原缺陷重开、回退和恢复证明 |
