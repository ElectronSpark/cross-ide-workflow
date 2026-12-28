# Agent 会话中心

从工作台进入 **Agent 会话中心**。首次访问仍打开总览。按编号、岗位、模型或工单号筛选，展开父会话查看子会话。“仅异常”保留上级路径，详情定位到匹配项。点击原工单、阶段需求、操作审计、审批或升级上报进入现有办理页。项目派发控制影响整个项目。会话页不直接结束进程、重派、付费或签收。

## 读数与证据

- `R` 为本项目宿主发起的执行操作，每个操作一行。基于原审计和当前包装进程，展示最近 128 个操作及更早的在席操作。同一模型会话可能跨多次操作。包装进程存活仅说明本机仍在等待其结束，不能证明远端模型正在生成。有效回件才记进展，后续工单签收不覆盖回件。终结操作的用量取回件的输入加输出，不重复加缓存；缺计量留空。
- `A` 为本机控制器代为登记的会话和子会话。宿主接收时间作为心跳时间。超过 90 秒、宿主换代或时间倒退，未结束记录记为过期。新心跳可以恢复连接，不改写进展。宿主操作显示派发时 Sprint，登记会话按工单当前映射展示。登记的分支、工作树与资源仅为别名，不创建租约。
- 在线且执行中的记录，从启动或最近进展起满 600 秒无进展提示停滞。同一工单、相同岗位同时有多条在线执行记录时提示疑似重复。允许合法并行，告警只供核查。无可确认来源时显示核查异常，不将未知数据当成零用量或正常空闲。
- 不枚举 IDE 私有会话，不采集聊天内容、原生线程号、候选正文、凭据和文件路径。外部会话需本机控制器主动对接。每库最多登记 256 条，含终态；满额拒绝新登记，原记录仍可更新。回执索引随成功写入增长，不执行自动删档。

## 本机控制器协议

`GET /api/agents` 返回 `{at,ok,total_host,rows}`，时间为宿主 Unix 秒。`GET /api/status` 的 `agents` 使用同一投影，界面沿用既有刷新节奏。读取沿用已配对浏览器或本机控制器的访问要求。投影中的 `liveness`、`activity`、`progress` 分别表达存活证据、执行状态和最近进展时间。

`POST /api/agents` 仅接受本机控制器现有的 `Origin`、`X-Workflow-Access`、`X-Workflow-Token` 与 JSON 请求，正文上限 1024 字节。浏览器配对和执行席均无代报权。不要向外部代理提供控制器凭据。控制器只转交已经筛选的状态。拒绝未知字段。提交会写入宿主账本的独立记录和幂等索引，推进存储水位，不改工单版本、审批、额度或执行席，不触发派发。

示例按行分别提交。第二条起使用实际返回的编号和版本。每次新操作生成唯一的 32 位小写十六进制请求号。

```jsonl
{"op":"register","request":"10000000000000000000000000000001","role":"worker","provider":"codex","model":"demo-model","tier":"standard","activity":"idle","job":1}
{"op":"heartbeat","request":"10000000000000000000000000000002","id":"A1","version":1,"activity":"running"}
{"op":"progress","request":"10000000000000000000000000000003","id":"A1","version":2,"activity":"waiting","usage":240}
{"op":"finish","request":"10000000000000000000000000000004","id":"A1","version":3,"activity":"ended"}
```

- 登记必需 `role`（coordinator、worker、check、reviewer、tester、maintenance）、`provider`（codex、deepseek-harness、antigravity、claude-code、other）和 `activity`（idle、running、waiting、blocked）。可指定已有工单 `job`、未结束的已登记上级 `parent`、模型 `model`、推理档 `effort`、速度 `tier`、分支 `branch`、工作树 `worktree`、资源 `resource`。层级最多八级。别名以 ASCII 字母开头，其余只用字母数字、连字符或下划线，最多 24 字符。模型名上限 40，还可含单个分隔点。只填非敏感的公开代号。
- `heartbeat` 与 `progress` 使用上述活动状态。只有后者更新进展时间。`finish` 只接受 ended 或 failed，按子级到父级的顺序结束。终态不可继续更新。更新可带非递减的累计 token 数 `usage`，上限为 JavaScript 安全整数。
- 成功返回 `{"id":"A1","version":1}` 形式的回执。超时请原样重试，历史同号同内容返回原回执，不刷新心跳。同号异体、旧版本和状态冲突返回 409，先重读当前记录再决定。请求号以摘要建立索引。

## 隔离验收

使用本次源码的专用构建目录。在空白 Pilot 和合成工单上运行以下脚本，`$exe` 是宿主绝对路径，`$fixture` 仅限用 `checks/s7_fixture.rs` 单独编译的合成程序。浏览器检查使用本机 Chrome 与 Playwright。可设置 `WORKFLOW_UI_SHOTS` 指向独立的仓外截图目录。

```powershell
python -I -B -X utf8 checks/agent_sessions.py $exe
python -I -B -X utf8 checks/agent_host_sessions.py $exe $fixture --browser
python -I -B -X utf8 checks/overview_pilot.py $exe
node checks/desktop_nav_ui.cjs $exe
```

验收包含原生执行进程观测、制作至独验、封存恢复、签收、冷开、登记重放、授权拒绝、心跳与进展分离、浏览器轮询和导航回归。合成执行器没有提供非空用量，该项另用单元测试核对。测试不产生真实供应商请求。
