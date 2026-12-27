---
name: workflow-connect
description: Connect this project's Antigravity seat to the local collaboration workbench, verify its tools, or recover the same seat after restart. Use for 接入协作工作台、核验接口、重连岗位. Does not claim work.
---

Read GEMINI.md in the trusted project root. For a connection check, call `mcp_workflow_ag_workflow_connect` with `{}`. If not declared directly, use Antigravity's built-in `call_mcp_tool` with `{"ServerName":"workflow_ag","ToolName":"workflow_connect","Arguments":{}}`. Lazy tools can still be available. Never infer server failure from the absence of direct declarations. Do not use the shell to emulate either tool.

Only if the project MCP entry is unavailable, follow GEMINI.md for the same-seat local fallback. Stop on an explicit denial, revocation, restriction or wrong project. Check the actual reply and report transport, actor, version, pause state, pending count and the five interfaces and seven tools. Never open private runtime files, change trust, configure global servers, fetch materials or claim work as part of connecting. For later authorized work follow docs/design/antigravity.md.
