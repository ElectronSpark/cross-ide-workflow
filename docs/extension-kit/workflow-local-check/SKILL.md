---
name: workflow-local-check
description: 用户要求在隔离 Pilot 上手工核对工作流摘要时，通过已绑定只读席位的本机 HTTP 工具读取待取件数、停令和版本。可与同席位 MCP 摘要比对，不用于领票或正式派发。
---

1. 确认本次获准的试验实例、席位和回环端口。只使用已绑定该席位的只读工具。若缺少绑定或工具，只报告缺少的条件。此说明不授予权限，不签发席位，不安装扩展。
2. 向该实例的 `http://127.0.0.1:PORT/api/team` 发一次 POST。由工具填写同源 `Origin`、`Content-Type: application/json` 和受保护的 `X-Workflow-Seat`。禁止重定向、外送、读取或展示凭据。请求体固定如下。

   ```json
   {"area":"summary","body":{"protocol":1,"surface":"skill.local","capability":"observe"}}
   ```

3. 仅接收 HTTP 200 且 `ok` 为真的响应。`result` 只含五个字段。`protocol` 必须为整数 1，`actor` 必须等于获准的席位号，`version` 和 `pending` 是非负整数，`paused` 是布尔值。报告本次版本、是否暂停和当前席位待取件数。计数为零只表示本次查询没有可见待取件，不能据此判定执行方空闲。
4. 若有同一试验实例和席位的 `workflow_summary` 回执，对照其 `structuredContent`。版本不同则注明观测时点不一致，五项完全相同方可报告本次摘要一致。不能据此确认反向投递或业务执行。
5. 断线、撤权、协议不符或字段异常时停止核对，仅报告失败类型。禁止回退管理员身份、改查完整视图、使用旧结果补缺或尝试接管宿主。
