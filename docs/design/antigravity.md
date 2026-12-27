# Antigravity 工程接入

[返回主页](../../README.md) · [接入规则](../../GEMINI.md) · [工作台](bootstrap.md) · [S4b 验收范围](s4b-acceptance.md)

## 创建工程后输入一句话

在 Antigravity 中把工作台“运行维护”列出的原工程根目录作为单一工程打开。确认目录可信后，输入这一句。

> 请按根目录 GEMINI.md 接入协作工作台，核验本岗全部接口并报告状态，暂不领取任务。

工程文件包括 [GEMINI.md](../../GEMINI.md)、[项目 Skill](../../ops/antigravity/skills/workflow-connect/SKILL.md) 和 [Windows 本机命令](../../workflow-ag.cmd)。[安装器](../../ops/antigravity/install.ps1)为本机生成忽略目录下的 `.agents/mcp_config.json` 与 `.agents/skills/workflow-connect/SKILL.md`，不改用户全局配置。工程级 MCP 的发现和受限模式受版本、信任设置影响。参见 [Google MCP 文档](https://antigravity.google/docs/mcp/) 和 [自定义项发现](https://antigravity.google/docs/customization-discovery/)。

[目录信任](https://antigravity.google/docs/workspace-trust/)由用户在界面确认。受限模式允许文本规则和 Skill，但会阻止仓库级 MCP。工作台不会替用户确认信任。只在原工程使用本机配置，不要把生成的 .agents 复制到其他目录。

[默认按需加载](https://antigravity.google/docs/mcp/)时，首屏未声明完整工具参数并不表示服务缺失。本项目只为 workflow_connect 设置 eager。先调用 `mcp_workflow_ag_workflow_connect({})`，没有直调声明时通过内建 `call_mcp_tool` 指定 workflow_ag、workflow_connect 和空参数。其余六项仍按需加载。仅在 MCP 工具确不可用时才使用 `.\workflow-ag.cmd connect`，通过同一 [Rust 桥](../../crates/workflow-host/src/bin/workflow-antigravity.rs) 直连回环 Web 端口。不得绕过明确拒绝、受限模式、停岗或撤销。安装器仅升级与旧版一致的入口和 Skill，遇到同名自定义内容会停止。

## S4b 工单 #11 真实图形会话复验

用户亲自确认单一根目录的信任。两次都在 Antigravity 的同一工程开启新会话，使用 Gemini Neon Medium 和上方原句。取证期间没有运行会刷新最近核验时间的本机自检。

| 轮次 | 图形会话 | 工具活动和工作台旁证 |
| --- | --- | --- |
| 首轮 | 自动回退 | 自动调用备用命令，工作台记录 local，协作版本 174。模型称 MCP 未加载，然而项目设置已列出 workflow_ag 下的七个工具及 workflow-connect Skill。不能据此断定首轮具体加载时点 |
| 复验 | 新会话 | 读取 Skill 后执行连接工具，参数为空对象，回包 transport 为 stdio。工作台同一岗位的最近核验从 local 更新为 stdio，核验前后协作版本均为 190 |

复验回包为协议 1、岗位 40004、代次格式有效、未暂停、待收 0。下表七个工具与 IDE 的项目工具清单一致，五项接口为 inbox、decisions、knowledge、receipt、action。实际只执行握手，未调用正文或业务写入，未领件。两次之间的版本变化来自工作台维护工单。修订规则经第 154 次运行独验，接入改动未切换宿主。第 11 组已关闭，备份 snapshot-192。

安装器回归见 [antigravity_install.ps1](../../checks/antigravity_install.ps1)，覆盖中文与空格路径、重复安装、只升级已知入口、保留其他服务以及冲突拒写。核对真实图形接入时先记录工作台时间和协作版本，再查看本轮工具回包及宿主新记录，最后才可另做本机自检。

## 工具与岗位权限

只使用工程 MCP 服务 `workflow_ag` 中的工具。MCP 连接初始化和工具发现完成后先调 `workflow_connect`。成功时 `transport` 为 stdio 或 local，`actor` 为 40004。岗位私钥在仓外，仅供本机桥和宿主使用。信任边界是本机同一 Windows 用户，工作台与桥不提供操作系统沙箱。只在已确认的工作区使用。

| 工具 | 参数与结果 |
| --- | --- |
| workflow_connect | 空对象。核对目录、凭据、角色和本岗视图，返回代次、版本、暂停、待收数、接口和工具清单 |
| workflow_summary | 空对象。刷新同一摘要。两种握手都不会取回正文、预留、领取、投票或签收 |
| workflow_inbox | 空对象。本岗可见的收件与竞争轮次。未领取时隐藏材料 |
| workflow_decisions | 空对象。本岗决定、委托和复核状态。独验者先按事实进行无材料自检 |
| workflow_knowledge | 空对象。本岗可见且有效的知识 |
| workflow_action | 仅供后续明确授权的操作。传 request、expected、epoch、body |
| workflow_receipt | 传原 request。found 表示本岗是否有记录，accepted 仅说明原文获准登记。是否生效另查本岗状态 |

命令模式在工程根目录用 `.\workflow-ag.cmd call`，从标准输入传一个 UTF-8 无 BOM 的 JSON 对象。以下是只读摘要示例。

```powershell
$OutputEncoding = [Text.UTF8Encoding]::new($false)
'{"name":"workflow_summary","arguments":{}}' | .\workflow-ag.cmd call
```

写请求使用新生成的小写标准 UUID 作 request，使用刚读取的 version 作 expected，并带上当前 epoch。body 均含 op 与 id。字段名与命令模式完全一致。

| op | 其他字段 |
| --- | --- |
| inbox_take | 无 |
| inbox_claim、inbox_start | round |
| decision_vote | revision、choice、evidence |
| decision_check | revision、clean |
| decision_review | revision、result（pass、missing 或 return）、evidence |
| decision_delegate | revision、parent、to、deadline（Unix 秒）、budget、options |
| decision_reply | revision、branch、choice、evidence |
| decision_escalate | revision、branch、evidence，可选 issue |
| decision_revoke | revision、branch |

版本冲突先查状态。未收到回包时查原号，不补发。换代或重新授权后先重新连接，旧代写入被拒。原号不可换文复用。暂停期间遵守停令。本岗无主控管理、供应商派发、签收工单和发布权。不要把绑定一个岗位理解为授权所有会话充当相互独立的复核者。

## 管理与验收

- 已安装的工程无需用户手动配置。全新部署由维护岗将同版本的宿主、通用 MCP 和专岗桥放到本机 Workflow35 的 releases/4.0.1-ag，运行 `ops/antigravity/install.ps1`。从正式 Web 核对 40004 未被他人占用，先在“协作收件”登记启用且无组，再在“入口与通道”启用接入。启用和撤销均校验当前宿主与配置版本。停用收件岗位会拒绝查询及办理，撤销接入会清除本机岗位凭据。重新启用和宿主重启都会换代，撤销在重启后仍然有效。
- 卡片显示最近一次成功核验的时间和路径，五分钟内标为近期通过。手动自检也会更新时间。它不表示 Gemini 正在运行或持续驻留。宿主不主动向 Google 发送任务，也不添加定时器。
- [本机试验](../../checks/antigravity_web.py)在隔离的临时宿主使用合成工单，检查权限、实际收件、决定投票、原号重放、撤销、停岗和换代。[安装后检查](../../checks/antigravity_connect.py)从实际项目配置启动桥，核对工具发现和命令两条只读路径，不派发模型。两者都不能代替真实 IDE 选择并执行工具的证据。

## S4b 工单 #10 初版本机验收记录

正式维护工单 #10 的第一份方案漏掉重新授权时不得自动取件的条件，退回修订后第 141 次运行通过独验。六项验收覆盖目录不符、旧凭据、工具缺失、重复握手、撤销后重新授权、跨岗读取。签收的对象为验收方案，另用以下实测确认实现。

- Rust 工作区 release 测试共 181 项通过，宿主三入口的 30 项重跑通过。全目标 Clippy 拒绝警告，格式检查和 Skill 校验通过。
- 在独立临时运行区用真实 HTTP 和子进程复验原 S4a、S4b，以及专岗收件、决定、知识、原号重放、跨岗隔离、一次投票、旧连接失效、重新授权后仍未取件、停岗拒绝读取。试验未启动供应商执行器。
- 试装覆盖中文与空格目录、保留其他服务、重复安装和同名冲突拒绝。当前机器的 agy mcp list 在隔离配置试验中只列出用户级标记。保留项目命令路径，工具列表不能单独证明是否可接入。
- 正式工作台切换前备份 snapshot-170，切换后原 10 张工单编号、运行及完成状态一致。本机命令与工程配置启动的 stdio 入口均实读岗位 40004，协作版本 172、未暂停、待收 0，七工具与五项接口相符。浏览器核对入口卡、提示词与核验记录。目标已关闭，备份 snapshot-174。全程未将任务交给其他厂商。之后的首次真实图形接入结果见上方工单 #11。

| 4.0.1-ag 实测并部署的程序 | SHA-256 |
| --- | --- |
| workflow.exe | b7e0f662bbff0c465773efe981efe09ace7a65d6ddf09dbfa433db9bacbc35df |
| workflow-antigravity.exe | d3567bf3944e5fed3af1a4762cbcf7b7a5017dd01eca7fd26123fc25228ab97d |
| workflow-mcp.exe | a992675437ffac19a0773a25a70dcd5c75643a8e9ef8a037b531342bade8afb7 |
