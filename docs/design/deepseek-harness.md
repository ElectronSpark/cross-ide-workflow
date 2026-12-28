# DeepSeek Harness 插件与 API 接入

本轮按工单 #89 在 Windows 上接入 [DeepSeek Harness 0.4.0-rc.1](https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.4.0-rc.1)。官方发行包的许可证为 MIT。这个版本是候选版。[插件入口](../../ops/deepseek/index.mjs)使用原生 Cordis 工具服务，[专用启动器](../../ops/deepseek/api.ps1)直接调用本机宿主与 Harness API。无需打开网页或启动桌面窗口。

## 日常操作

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

## 验收记录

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
