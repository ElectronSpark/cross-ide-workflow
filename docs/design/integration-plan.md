# 三端接入与开源工具选型

[设计总览](README.md) · [插件与 Skill](plugins.md) · [自治边界](autonomy.md) · [Rust 分工](rust-modules.md) · [阶段与验收](roadmap.md)

**当前范围止于 S4b，不推进 S5。** [S4a](s4a-acceptance.md)规定本机岗位、可见范围和协作办理规则。[S4b](s4b-acceptance.md)仅涉及本机协议与已绑定的 Codex CLI，沿用[首次自托管](s35-acceptance.md)的单写宿主。新增 [Antigravity 本机专岗](antigravity.md)，由用户在当前工程主动接入。已在真实 Gemini 图形会话核验专岗无正文握手与工具发现，未向该岗自动派发。未验证 Claude Code，未启用 ACP、rmcp、Inspector、Conformance。

## 本轮接口与验证边界

| 入口 | 本机实现 | 可据此核对的范围 |
| --- | --- | --- |
| Antigravity 工程专岗 | [workflow-antigravity](../../crates/workflow-host/src/bin/workflow-antigravity.rs) 支持工程级 MCP 或本机命令，同一岗位、同一授权和原号回执 | [独立试验](../../checks/antigravity_web.py)验证收件、决定、知识、停令、撤销与换代。[本机接入检查](../../checks/antigravity_connect.py)只做无正文握手 |
| HTTP 岗位摘要 | 主控用 `/api/seat` 的 `observe` 发放临时只读凭据。岗位通过 `POST /api/team` 提交 `area: summary`，正文指定 `protocol: 1`、`surface` 和 `capability: observe` | [宿主](../../crates/workflow-host/src/bootstrap/team.rs)核对凭据后返回协议、岗位号、版本、暂停标志、本岗待收件数。只读凭据不能取业务视图或写入。入口名称不授予权限 |
| MCP stdio | [workflow-mcp](../../crates/workflow-host/src/bin/workflow-mcp.rs)只接受版本 `2025-06-18`。完成初始化后，唯一工具 `workflow_summary` 无业务参数，每次经回环 HTTP 读取摘要 | [协议检查](../../checks/s4_mcp.py)对照合成第四端、手工 Skill 对应的 HTTP 请求和 stdio 进程，检查失配、撤权、断线与冷启动。这里没有启动 IDE 插件或 Skill 执行器 |
| 试验通道 | [本地模拟](../../checks/s4b_web.py)仅在 `pilot` 使用合成样本。路径名 `native`、`acp` 用于区分模拟路径 | G5、G6、E4、I2 分别核对撤权、额度与故障处理、跨代回执、入口恢复。模拟通道不对外发送材料 |
| 绑定的 Codex CLI | [本机派发控制](../../crates/workflow-host/src/bootstrap/gateway.rs)按入口代次、次数上限、期限与在途操作放行。制作、自检、独验分别预占 | 真实调用须核对订阅和能力，主控设置上限。重启后先沿原单确认旧操作回件，重新核定当前代次的上限。外部结果不明时不换路径重发 |

MCP 代理从专用进程环境读取 `WORKFLOW_PORT` 与 `WORKFLOW_SEAT`。只给它当前本机端口和只读岗位凭据，不传主控凭据。不得将密钥写入仓库、命令行、日志或工单。重新发放、撤销或重启宿主后，旧凭据失效。代理离线时不能另开账本或接管宿主。

本机派发上限不代表供应商余额。[真实 Codex 演练](../../checks/s4_codex.py)须另获授权并核对程序摘要。其结果不能外推到 App Server、已有会话投递、图形可见性或其他桥接协议。

## 目标设计中的请求方向

| 方向 | 用途与首项验证 | 能力不足时 |
| --- | --- | --- |
| 人或代理读取 [Agent Skills](https://agentskills.io/specification) | 复用[接入向导](../extension-kit/workflow-ide-onboard/SKILL.md)，按端补充使用说明，输出清单与合成样例 | 无加载器可读 Markdown。Skill 不保存凭据、不代签、不自动运行安装脚本 |
| IDE 调框架，MCP | 每个客户端经独立 [stdio](https://modelcontextprotocol.io/specification/latest/basic/transports) 薄代理连接同一个本机宿主。先查裁剪摘要，再分开验证按号查回执、提交、取件与回件 | 只有查询就保持只读。只能拉取时显示待取件。工具列举成功不能证明有反向投递通道 |
| 框架调代理，ACP | 宿主作为 Agent Client Protocol 客户端，经适配器连接受控代理进程。先协商协议和能力，再依次试新会话、提示、取消、原号恢复 | 只具备启动能力时不能接管既有会话。没有获准执行路径时留在原岗收件箱 |
| 框架调本端原生接口 | 用原生状态、定向送达、界面和工具回执补足协议缺口。每项保留独立证据 | 同一动作只选一条路径。结果不明时沿原操作号核对，禁止换桥补发 |
| 本端 Hooks 报告事件 | 按 [Codex](https://developers.openai.com/codex/hooks/)、[Claude Code](https://code.claude.com/docs/en/hooks)、[Antigravity](https://antigravity.google/docs/hooks/) 各自契约提取最小事件。验证来源和绑定，去重后按原号查证 | 重复、迟到或来源不明的通知不得直接触发交付或派发。缺事件时靠已提交记录和原号查询恢复，不增设端侧计时器 |

**真实自治须同时满足相应的协作规则和该入口的实测条件。** 每个工程只有一个生效写入者。独立宿主持有私有账本，薄代理仅转发经身份验证的受限调用。断开某个 IDE 不应让其他端失去服务。宿主不可达时报告离线，代理不得另建账本、自行接管或缓存待重放的写入。

## 按入口验能力

`surface_id` 标识具体产品入口。下文的名称是框架示例。实测记录还要绑定工程、实例、账号、会话、适配器与协议版本、运行环境、时间、有效期及脱敏证据引用。端声明、实测结论、当前许可分别保存。握手成功、能看见某个 ID、同一厂商或同一模型都不能跨入口继承结果。

| 能力 | 最低正例 | 必须拦住的反例 |
| --- | --- | --- |
| `observe` | 读回绑定对象的原始状态、时间、来源和在途标志 | 缓存过期、权限被撤、找不到进程或未加载均不能算空闲 |
| `start` | 在许可副本新建一次，取得可核实的新会话号 | 响应丢失后重复启动，或将新会话冒充旧会话 |
| `resume_exact` | 用完整原号重接，回读工程、账号、原会话和上下文来源 | 按标题、最近一次、目录相同、分叉或隐式新建替代 |
| `send_existing` | 仅指定原会话收到合成请求，邻近会话零收件，可查接收结果 | 只见发送进程退出或代理在线就登记为已送达 |
| `gui_visible` | 在指定图形客户端核对同一会话号和本次标记 | 用 CLI 成功、窗口标题或后台存活代替实际可见性 |
| `fresh_context` | 宿主证明空载起点、可见材料和来源，另查主体全历史 | 复用旧消息、摘要、共享记忆或作者换端后进入盲审 |
| `cancel` | 指定会话、回合停止，有终局证据，逐项核对残留效果和占用 | 把取消请求提交当成停止、撤销已发生效果或释放资源 |
| `lookup_effect` | 断线后按原操作号区分已生效、确未执行、在途、未知 | 用工具返回成功、收件回执或查无记录推断业务结果 |

每项独立记为通过、失败、未测、受阻或不支持。只放行当前获准且有时效内证据的交集。比如已证 `observe` 和 `send_existing`，但未证 `resume_exact`，目标未加载时只能核对原绑定。要求在 GUI 交付的步骤另需 `gui_visible`，可见性本身不授予键鼠控制权。

### 三类产品的候选入口与取证方案

| 入口示例 | 取证方案与边界 |
| --- | --- |
| `codex.app-server` | [Codex App Server](https://developers.openai.com/codex/app-server/) 的 `thread/read` 读取状态，订阅后用 `thread/status/changed` 补充变化。区分 `idle`、`active` 及其标志、`systemError`、`notLoaded`。按原号验证 `thread/resume` 后重新取证。另验目标客户端可见性，不能假设不同 App Server 进程共享实时状态 |
| `codex.acp` | [codex-acp](https://github.com/agentclientprotocol/codex-acp) 按所用桥、App Server 和 ACP 协议版本重测。验证桥的会话号能否对应原线程、重接是否回放、取消后原回合是否终止 |
| `claude-code.cli` | 对 [Claude Code agent view](https://code.claude.com/docs/en/agent-view) 覆盖的会话，用 `claude agents --json --all` 读完整 `sessionId`、`state`、`status`、`waitingFor`。已结束记录仍可列出，`done` 不能证明进程存活，等待审批、输入或沙箱决定时交对应责任人。不得采信内部状态文件或仅据进程号接续 |
| `claude-code.acp` | [claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp) 连接 Claude Agent SDK。验证拒权、重连、断线对账和副本范围。CLI 可列出的会话须另外证明能否从此桥按原号接续 |
| `antigravity.app` | 单独评估经审查启用的[全局 Sidecar](https://antigravity.google/docs/sidecars/)。`agentapi new-conversation` 在其专用项目建会话，`send-message` 另验指定原号的送达范围。工作区插件内的 Sidecar 不运行。进程重启须先查原操作，不能另起调度或心跳 |
| `antigravity.ide`、`antigravity.cli` | IDE 扩展与命令行分别登记。[`agy acp`](https://antigravity.google/docs/ide/extensions/acp/) 是 CLI 的 ACP 服务。即使由编辑器启动，也不能据此推定可接管 App、确认 IDE 窗口展示或取得全局 Sidecar 权限 |

## 升级、历史与副本

1. **固定边界。** 按工具来源、版本、摘要、协议主次版本、契约、方向和效果核验。运行前复核停令、授权、允许的工作目录、工具、网络、预算和数据去向。依赖或账号变化即暂停相关能力并重验。失配时不发材料。旧版本只保留获准的原号对账路径。
2. **隔离历史。** 按 [ACP v1 会话协商](https://agentclientprotocol.com/protocol/v1/session-setup)区分 `loadSession` 对应的 `session/load` 与 `sessionCapabilities.resume` 对应的 `session/resume`。前者会回放历史，须先核读取权限，隔离回放期的更新。后者不回放消息，仍沿用原上下文。两者都不能作为全新盲审。未声明的能力禁用。版本或扩展不同须另测。
3. **切断重复效果。** 历史更新只供获准的投影和核对，不能当成新指令、进展、授权、工具调用或待发件。无法分辨新旧时暂停写入。实时请求也必须经应用层登记。文件、终端、MCP 服务和模型调用分别核权，拒绝自动同意权限请求。按[回合协议](https://agentclientprotocol.com/protocol/v1/prompt-turn)请求取消后仍须核实实际终局。
4. **只在副本试跑。** 原版、候选、盲审分开建最小副本和配置目录。只挂载合成材料及获准工具，隔离真实凭据、共享记忆、命令钩子和外部写入。工作树只隔离文件变化，另核进程、网络与密钥边界。结束时核对残留进程、未决操作和发布次数，再回收本次创建的副本。

## 开源工具的取舍与退出条件

表内阶段表示最早可评估的依赖位置。候选工具须另获授权，本轮没有引入 MCP 或 ACP 的外部 SDK。

| 最早阶段 | 采用范围 | 继续采用或放弃的依据 |
| --- | --- | --- |
| S3 | [proptest](https://github.com/proptest-rs/proptest) 仅作 Rust 开发测试依赖。生成乱序、重复和边界输入，保留最小反例 | 能用固定输入复现失败，并补成回归样例。真实冷恢复和并发竞争仍单独验证 |
| 出现并发原语时 | [Loom](https://github.com/tokio-rs/loom) 按需评估，仅对可用其同步原语建模的进程内小状态机枚举交错 | 若需依赖 SQLite、进程锁或操作系统故障才能复现，保留跨进程故障注入，不引入 Loom 代跑 |
| S4a | [Vibe Kanban](https://github.com/BloopAI/vibe-kanban) 仅参考看板、差异审阅和并行任务的交互 | 验证从投影能追到原单、持有人、等待条件和证据。保留已有账本、权限和调度，不引入其服务或数据库 |
| S4b 候选，未启用 | [MCP Rust SDK（rmcp）](https://github.com/modelcontextprotocol/rust-sdk) 用于协议转换。[Inspector](https://github.com/modelcontextprotocol/inspector) 用于检查工具输入输出，[Conformance](https://github.com/modelcontextprotocol/conformance) 用于匹配版本的协议测试 | 第四个合成客户端只读接入，跨端同号重放一致，拒绝越权，宿主失联零新增写者。协议通过不能替代这些业务验收 |
| S4b 候选，未启用 | [ACP Rust SDK](https://github.com/agentclientprotocol/rust-sdk) 客户端与 [codex-acp](https://github.com/agentclientprotocol/codex-acp)、[claude-agent-acp](https://github.com/agentclientprotocol/claude-agent-acp) 和 `agy acp` 逐桥互测 | 分开固定桥、底层代理和协议版本。验证会话错配、拒权、历史回放、取消及断线。无稳定取证手段则关该能力，保留已验的原生或取件通道 |
| S5b、S5c | [Worktrunk](https://github.com/max-sixty/worktrunk) 仅作 Git 工作树管理候选，与直接使用 Git 对照 | 先验证副本清单、未跟踪改动保全、钩子控制、失败回收和迁移前后对账。无可复验收益或不能限制副作用时继续用 Git。合入、回退与发布仍单独核权 |

依赖进入构建前记录维护来源、许可证、版本锁定、最小功能、升级回归和退出方式。外部适配器只按需独立部署。每次试点提交脱敏的分项证据、效果计数和降级原因，沿用[现有场景编号](acceptance.md)。未经实测的协议、账号和客户端组合继续标为未测。
