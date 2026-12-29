# DeepSeek Harness 插件与 API 接入

本轮按工单 #89 在 Windows 上接入 [DeepSeek Harness 0.4.0-rc.1](https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.4.0-rc.1)。官方发行包的许可证为 MIT。这个版本是候选版。[插件入口](../../ops/deepseek/index.mjs)使用原生 Cordis 工具服务，[专用启动器](../../ops/deepseek/api.ps1)直接调用本机宿主与 Harness API。无需打开网页或启动桌面窗口。

## 首版制作与缺回件核对

### 5.54.0 正式现场

记录版本 2415 的审计有 829 个操作事件。按预扣和包装进程启动配对，可追到 252 次启动，其中制作 86 次、自检和独验各 83 次。制作有 72 次首版、14 次后续尝试。首版中 56 次旧记录未注明执行端。另有 30 张旧单仅能看到末次操作，不据此补造启动历史。

**已知执行端的 16 次首版制作中，DeepSeek 启动 11 次，占 68.75%。** 其余 5 次为 Codex。分母只含有明确执行端且已启动的首次制作。历史记录不足以判定这些 Codex 原单是否都符合付费制作条件。用全部预扣、审核、修订或只看成功回件计算，都会改变这个比例的含义。

| DeepSeek 首版轨迹 | 次数 | 核对结果 |
| --- | ---: | --- |
| 收到回件，进入后续队列 | 8 | 含操作 718 的原号恢复。收到回件后仍需自检、独验和签收 |
| 收到回件，原单受阻 | 1 | 操作 850 有用量回执，业务状态为 `blocked` |
| 未收到回件，费用待核 | 2 | 操作 810、884 的本机执行席已释放，仍须查供应商逐笔依据 |

工单 #125 的操作 884 使用许可 102。事件 816 的输入摘要和 817 的启动标记摘要均与原文件一致。操作目录中有输入、启动标记和桥接脚本，未发现交接或结果文件。脚本与正常回件的操作 858 字节相同。启动后 250 秒记录未决事件 818，再过 122 秒记录费用待核事件 819，确认进程已退出。操作 810 从启动到未决为 251 秒。两次所测均为宿主记录的状态间隔，不能据此认定供应商超时、限流、额度耗尽或是否扣费。原单后续由 Sol 完成也不结清原费用。

### 5.55.0 诊断与复验

**换版前的可办范围。** 只读复核操作号 850–889，共 20 次预扣，其中 12 次自检或独验、4 次修订或接续、4 次首版制作。**4 次首版均选用 DeepSeek**，选模记录不证明收到回件或费用结清。换版前 126 张工单中，101 张已签收，22 张缺执行依据（含未分类、待补证），#60 和 #112 明确保留，#110 等待人工签收。

**新单如何续领。** 工作台默认“仅登记”。对已有项目日常授权的单一新目标，主控须按原复杂度[选择办理方式并确认](project-coordinator.md)。合格简单单首版优先本机 Harness 的 DeepSeek V4 Pro，每单至多一次付费制作。简单修订用标准 Sol，复杂制作与修订、自检和独验用标准 Astra。模型条件冲突时保留原单，独立合格单可按各自权限继续。确证耗尽即停止新增付费制作，未明确批准后备时沿原号等待。不得为消耗额度虚构任务、重复建单或补发未决操作。

桥接器在调用生成流前后分别记录故障阶段，宿主只接收约定的原因及绑定摘要。经核对的预检失败回件可标记 `generation=not_started`，表示未进入模型生成，包装进程可能已经启动。只留诊断、没有回件时保留 `unconfirmed`。诊断不替代回件，不解除预扣，不构成再次派发许可。旧操作 810、884 没有这类诊断，不回填成某种故障。

Windows 上只有与原操作绑定且可核验的诊断才允许提前进入未决观察。进入观察前，宿主探测一次包装进程及其直接子进程是否均已退出，并在探测前后各复核一次原操作证据。确认进程已退出且两次证据一致后，仍须观察满 120 秒。期满后，宿主按[费用待核规则](charge-retirement.md)在释放执行席前再次核实进程已退出，供应商费用仍须逐笔核对。

#### 两张正式工单的执行记录

正式宿主 5.55.0（`8915fb6ed485`）配合协调器 r14，换版前后原 126 张工单未变。主控通过 API 登记 #127、#128 后未手动派发。协调器为两单首版均选用本机 Harness 的 DeepSeek V4 Pro，修订交给标准 Codex Sol，所有自检与独验均由标准 Codex Astra 完成。下表各阶段列操作号。

| 工单 | 制作或修订 | 自检 | 独验 | 结论 |
| --- | --- | --- | --- | --- |
| #127 | 892 首版 | 894 | 896 | 退回，混淆首版与合法修订等情形 |
| #127 | 898 修订 | 900 | 902 | 通过，签收事件 848 |
| #128 | 905 首版 | 907 | 909 | 退回，未处理不可哈希的字符串子类 |
| #128 | 911 修订 | 913 | 915 | 退回，`Mock` 可伪装成 `int` |
| #128 | 917 修订 | 919 | 921 | 通过，签收事件 876 |

操作 892、905 各启动一次，从启动到回件分别为 8 秒和 10 秒。两份回执的用量分别为 1,456 和 1,460 token，共 2,916 token，账单金额仍须向供应商核对。签收后，独立交叉复测发现 #127 也需覆盖子类和 `Mock` 反例。原件留存，由本地 Sol 做最小修补，Astra 再审。

**记录版本 2506 的只读报告。** 共 267 次启动，含制作 91 次、自检 88 次、独验 88 次。74 次首版中，DeepSeek 13 次、Codex 5 次、执行端未知 56 次。**已知执行端的首版中，DeepSeek 占 13/18（72.22%）。** 其中 10 次正常回件，仍须逐单核对修订与签收，另有 1 次业务受阻、2 次费用待核。本次未见重复派发。两张实单验证了已授权简单任务的协作流程，不能据此推断后续始终有合格新单，也不能放宽复杂任务或复核的岗位限制。

#### 只读报告与隔离复验

[只读报告](../../checks/dsh_live_report.py)依赖两份经核对的工具 `checks/dsh_first_pass.py` 和 `checks/dsh_outcome.py`。在仓库根目录运行，`LIVE` 为本机正式运行目录。第一条命令只读取一次本机状态，凭据留在进程内。后两条使用隔离样本，无需正式实例。

~~~powershell
python -I -B -X utf8 checks/dsh_live_report.py --home LIVE
python -I -B -X utf8 checks/dsh_live_test.py
node --test checks/dsh_maker.test.mjs
~~~

也可用 `--snapshot` 代替 `--home`，读取私有目录下保留 `team.version` 和 `team.command_center.audit` 的离线投影。离线模式依赖输入的审计状态，不独立证明快照来源。不要保存或提交包含工单原文、会话或接入信息的完整状态。

- `first_work.known_started` 是分母，`deepseek_basis_points` 是向下取整的万分比，分母为零时留空。执行端未知单列。仅预扣的记录列入 `reserved_only`，不计启动。
- `deepseek_runs` 按操作号列终态与耗时。启动至首次回件或未决、未决至费用待核分开计秒。遇到未知或冲突的故障字段只报无效，旧单无诊断则留空。
- 同一事件号的相同副本只计一次。审计不通过、相同事件号内容冲突或工具缺失返回 2。无法还原的操作或同单多次首版启动列入 `excluded`，报告返回 3 并保留其他可核记录。返回 0 表示完成统计，仍应查看在途与待核项。

## 正式调度（5.41.0 起）

宿主提供第二个制作端，通过已安装的 Harness 调用登录账户的 DeepSeek V4 Pro。此处的 Codex 默认执行仅适用于未纳入项目日常授权策略、沿用单独授权流程的工单。5.55.0 工作台默认仅登记，明确纳入日常授权的合格简单新单首版优先使用 DeepSeek。混合任务通过本机 API 单独授权，原 #89 只读席和回显探测均不能发起任务。限定一张从未尝试、无拆分、无挂起的队首新单。制作端只能返回文本，不能执行工具、访问代码或签收。

1. 主控从 `GET /api/status` 核对当前工程、版本、队首、资源、Sprint、在途、余额和 `team.command_center.requests` 中唯一有效的派发申请。读取本机已安装版本的可执行文件与 `resources/app.asar`，分别计算 SHA-256，按此顺序拼接两个 **二进制** 摘要，再取 SHA-256 的小写十六进制字符串作为运行时指纹。
2. 向 `POST /api/team` 提交 `area=command_center`，带当前 `expected=team.version`、本次唯一 `request` 和下面的 `body`。对 `ballot`，在唯一的 `answers[]` 中填入申请 `key`、`choice=approve`、`reason`、`limit=3`、不超过一小时的 Unix 秒 `until` 和下列 `route`。示例编号与指纹仅为占位值。

~~~json
{
  "job": 1,
  "maker": "deepseek-harness",
  "review": "codex",
  "model": "deepseek-v4-pro",
  "max_tokens": 2048,
  "paid_calls": 1,
  "runtime_sha256": "<64 lowercase hex characters>",
  "disconnect_after_save": false
}
~~~

3. 回读申请及答复。第二条命令用新版本和新请求号提交 `op=activate`，带单元素 `keys`、`evidence`、同一 `route`、`limit=3` 和不晚于答复的 `until`。仅当账本已经证实原请求未提交时才考虑重新操作。收不到响应先按原号查询。旧通道的 `used` 累计预扣所有执行操作，`deepseek_used` 与 `codex_used` 各自计数，均无法替代供应商账单。
4. 一次制作预扣后由独立子进程写入排他启动标记，核对指纹，以空目录运行内嵌桥接器。SDK 禁用自动重试。结果和用量先持久化到原操作目录，随后才交件。设置 `disconnect_after_save=true` 可演练制作进程在这两步之间退出。宿主按原操作、席位、启动标记、输入和候选摘要恢复，核对不到回件时保留未决，禁止自动补发。只支持完整回件恢复，传输中丢失的供应商结果需要核账。
5. Codex 在新会话中先做无材料自检，通过后才用同一复核会话核验冻结候选。污染会终止余下授权。退回需另行处置，未授权再次付费制作。通过后仍需本地验证和显式签收。审计在 `team.command_center.audit.operations`，按制作操作的 `facts.provider.request_sha256` 对账。宿主生成的制作上下文编号仅用于本地隔离，供应商请求号只保存摘要。

升级前备份并校验。首次激活会将账本最低读取能力提升到 `dual-v1`。如需恢复，保留最新账本、原始操作目录与付费凭证，使用兼容版本核对在途。禁止用旧库覆盖后重放原付费单。

~~~powershell
node --test checks/dsh_maker.test.mjs
python -I -B -X utf8 checks/dsh_dual.py $pilotExe
~~~

### 5.41.0 正式 API 实测

独立工单 #107 交付了 [用量去重模块](../../ops/deepseek/usage.mjs) 和 [8 项黑盒测试](../../checks/dsh_usage.test.mjs)。只给本单安排了临时队首位置。原有 106 张工单的状态、内容、尝试号、操作号和候选不变，签收后回到原顺序。原 Sprint 没有扣减。独立验证没有使用图形界面。

| 阶段 | 真实执行结果 |
| --- | --- |
| 制作与断线 | DeepSeek Harness 调用一次 V4 Pro。制作进程在交接文件落盘后、正式回件前退出。宿主从操作 718 原件恢复并冻结候选，未再次请求模型。 |
| 第一轮独验 | Codex 先在 720 无材料自检，再由同一复核会话在 722 退回。首稿把摘要和计数组合为唯一键，同一摘要的冲突计数会被当成两次调用。独立测试通过 7/8，复现了该反例。 |
| 修订与签收 | 原单转交 Codex 修订 724。另一个全新会话通过自检 726、独验 728。修订版仅以请求摘要查找，同时核对两项计数。测试通过 8/8，随后签收关闭。 |
| 核账 | 两轮共六次宿主操作，核对了 18 个输入、启动和输出摘要。将制作交接文件与工作台审计中的同一回执同时交给模块，只计一次。改动一个计数后抛出 `TypeError`。 |

示例中输入与输出的统计只包含回执的 `input_tokens` 和 `output_tokens`。真实制作的两个数分别为 267 和 336，合计 603。Codex 的五次操作单独统计。未对供应商账单金额、接收完毕前的网络中断、跨机器故障或多机并行作出验证。

~~~js
import { summarizeUsage } from './ops/deepseek/usage.mjs'

// operations 来自已授权的 status.team.command_center.audit.operations
const rows = operations
  .filter(op => op.event === 'receipt' && op.facts.provider?.provider === 'deepseek-account')
  .map(op => op.facts.provider)
const usage = summarizeUsage(rows)
~~~

未决操作没有完整用量回执，须另查 `reserved` 和 `receipt`。不能将缺失记录计为免费调用。

使用 `reconcileUsage(operations, {calls, totalTokens})` 核对账户面板和本机审计时，先确认面板使用的日期、时区和模型。按预扣时间选择原操作，并纳入这些操作后续的启动和回件事件，避免截断跨日回件。先检查宿主审计通过。函数只做本地统计，核对原工单、尝试、启动、输入和回件绑定后按供应商请求摘要去重。

- `confirmed` 统计有可核用量的请求。用量不证明业务交付合格。
- `unresolved` 保留缺少用量的原操作。即使总数一致，也不能自动释放席位或重发。
- `difference` 为面板汇总减已核回件，可能为负。日期边界、共用账户、统计口径或迟到回件均可能影响这个差值。禁止把差额分摊到任一原单。

原操作进程退出后仍缺回件时，应保留原预扣、启动标记及操作目录，先查原交付与独立账务凭据。面板截图不能重建候选。只读检查可与其他隔离试验并行。

~~~powershell
node --test checks/dsh_api.test.mjs checks/dsh_delivery.test.mjs checks/dsh_maker.test.mjs checks/dsh_usage.test.mjs
~~~

## 只读插件日常操作

在已绑定的工程根目录用 PowerShell 7.3 或更新版本执行。Windows 需按用户安装对应版本的官方桌面客户端。首次接入本机实例才需要安装与连接。正常使用只查状态。

~~~powershell
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action install
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action connect
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action status
~~~

安装时只在当前用户的本机工作流目录下创建独立的 `deepseek89`，其中 `home/profiles/km89` 由官方 CLI 离线建立。安装前后不会改动原有 Desktop、Web 或其他工程的配置。启动器每次核对插件源文件与已安装文件。该配置按调用加载，进程结束时释放工具，无常驻轮询。

| 原生工具 | 可读取或执行的内容 |
| --- | --- |
| `km_capabilities` | 协议、岗位、可用工具和只读范围 |
| `km_status` | 协议 1、岗位 40089、记录版本、停令与本岗待收消息数 |
| `km_offline_check` | 纯内存合成派发、回执和独立复核流程 |

连接时本机操作端核对工程根目录、#89、主控状态和现有岗位。使用 `/api/seat` 的 `observe` 发放只读席。保存在仓库外的凭据由 Windows 当前用户加密保护。本机操作端通过标准输入向独立子进程交付只读席。插件只向固定回环地址的 `/api/team` 发送摘要请求，不接收主控令牌。待收数是岗位消息计数，不能据此推断待办数量或模型余额。

换代后确认服务状态再执行 `connect`。同代撤销后先执行 `disconnect` 清理旧绑定，核对原号后再接入。撤销或断线只影响本岗。以下操作不会清除回执。

~~~powershell
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action disconnect
~~~

## 付费边界和原号查询

付费连通性探测只供操作者明确批准。它通过原生 `ctx.llm.stream` 使用已登录的 `deepseek-account` 和 `deepseek-v4-pro`。单次随机回显，输出上限 48 token。没有模型工具、工程正文、会话历史、重试插件或备用供应商。使用 [Harness 的账号提供方](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.4.0-rc.1/packages/llm/llm-deepseek-account/README.zh.md)，不要求把 API Key 提交给插件。

首次探测需显式传入 `paid-probe`、`-ApprovePaidProbe` 和对应的 32 位小写十六进制 `-Operation`。发出请求前校验批准的模型、工单、岗位、记录版本及期限，并占用本次安装唯一的探测名额。已有回执或未决记录不得换号重发。保留原目录，核对原号。下列命令只读取本机回执，不发送模型请求。

~~~powershell
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action receipt -Operation $operation
~~~

本次接入未配置业务自动派单、模型写仓、签收或发布权限。现有 Codex 通道和 Sprint 不变。付费探测不计入 #89 或其他工单的验收。凭据与本机回执依赖当前用户目录的完整性，不防范同一用户主动改写或删除整套记录。

## 5.40.1 只读插件验收记录

1. 在两个独立配置中用官方 CLI 离线装入本地包。实际使用原生工具注册表枚举、调用、卸载，确认卸载后没有遗留工具。
2. 在 5.40.1 隔离实例中验证摘要、停令、越权拒绝、轮换旧票、撤销与断线。待批测试工单未执行。
3. 正式实例按原号建立只读席，停用后旧票返回 403，重连后状态一致。检查 PowerShell 环境变量恢复及同一操作号的本地回执读取。
4. 获准执行一次在线 Pro 回显，实际回复完全匹配。用量为输入 26、输出 10，共 36 token。未核定账单金额。随后加固跨号去重和断开检查，未再次调用在线模型。
5. 20 项 Node 测试覆盖回环请求、拒绝跳转、回执脱敏、同号与换号、额度错误、并发占位、取消、超时、断线回查和复核身份冲突。业务派单及独立复核为合成验证，未进行真实业务外发或多人验收。

离线复验使用 Node 20.17 或更新版本和项目已有的隔离试验宿主。Python 试验自行创建临时实例，参数只传程序路径。

~~~powershell
node --test checks/dsh_api.test.mjs checks/dsh_delivery.test.mjs
python -I -B -X utf8 checks/dsh_seat.py $pilotExe
pwsh -NoProfile -File ./ops/deepseek/api.ps1 -Action test
~~~
