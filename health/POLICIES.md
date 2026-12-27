# 离线健康策略

以下六个模块只处理传入的内存快照，仅依赖 Python 3.10 及以上版本的标准库。它们没有内置任务、身份表、运行目录或定时器。所有决策都是建议，返回 `spawn`、`resume` 或 `release` 也不会执行相关操作。

## 合成测试

从工程根目录运行以下命令。各模块对应的 `test_*.py` 提供完整的合成输入示例。

```sh
python -I -B -X utf8 -m unittest discover -s health -v
```

下面的例子只检查手动触发是否保持只读。它不会占用心跳，也不会创建文件。

```python
from health import health_decision as policy

before = policy.initial()
after, decisions = policy.decide(before, {"kind": "manual"}, [])
assert before == after and decisions == [{"action": "manual_read_only"}]
```

## 接口

| 模块 | 调用和返回值 | 主要约束 |
| --- | --- | --- |
| `health_decision` | `decide(state, wake, items, monitor_id=...)` 返回新状态和按输入顺序排列的判断，首项描述本次触发。`acknowledge(state, key, receipt, at=..., result=...)` 返回收件后的新状态。 | 身份须来自独立配置。支持 15 或 30 分钟心跳，错过后只核对现况。双线同因故障首次等待 15 分钟，首次失败后再等 30 分钟，同因最多两次技术检查。 |
| `agent_guard` | `decide(role, target, basis, native=..., receipts=..., reconciled=..., changed_from=...)` 返回动作、原执行者标识和理由。 | 先核齐执行者与收件清单。完成未收件时先收件，材料无变化时复用。仅在已核实变化且能对应上一个检查点时建议原人继续。 |
| `disconnected_gate` | `evaluate(native, owner=..., turn=..., now=..., not_before=..., roots=...)` 返回 `idle`、`notLoaded` 或 `hold`。 | `roots` 是独立配置的执行者 UUID 到绝对目录的映射。60 秒内先核对防重条件，再核对两轮列表与等待回执。状态必须一致，`notLoaded` 保持原义。 |
| `supervision_gate` | `observe(snapshot, owner=..., now_ms=..., config_sha256=..., acknowledged=..., pending=..., stopped=..., verified=..., stamp=...)` 返回检查建议。 | 输入使用 `supervision-v1`，检查时间带时区。按执行者与检查点去重，有未收件项时先核对。到期只返回 `verify_native_idle`。复核时传入原毫秒时间戳并比对完整结果，限时 60 秒。 |
| `flow_capacity` | `plan(scope, inventory, requests, owner=..., turn=..., blocked_ids=..., now=..., events=..., head=..., verified=...)` 返回容量、建议分配、暂缓项及方案摘要，或要求核对。 | 提供已核验的范围、完整清单、排除身份和顺序事件。独立保管的 `head` 校验完整历史。未匹配预约和未登记收件仍占位。副项仅允许在内存中准备，独立终审要求候选已冻结。 |
| `flow_recovery` | `advance(previous, observations, now)` 返回带校验和的新状态，含事件、原因、建议动作与告警。 | `program` 和 `content` 各传一份普通事项快照，键按对应首字母大写、连字符及 3 至 6 位正整数编码。出现证据冲突、观察丢失或上次建议结果不明时暂停核对，禁止自动重试。 |

## 接入边界

- 除监督接口标明的毫秒和带时区日期外，时间使用 UTC 整数秒。摘要为 64 位小写十六进制 SHA-256。摘要只能校验内容，证据来源需单独核实。
- 调用方负责身份认证、停令、权限、受保护事项过滤、现场采集及收件核验。只有独立完成相应核验后才能传入 `verified=True`、`reconciled=True` 或 `gate="validated"`。合成数据仅供测试。
- 只有确认首次建账时才使用 `initial()`、恢复入口的 `previous=None` 或容量入口的空历史。既有状态丢失、校验失败、输入异常或收件不明时保留现场并暂停核对。
- 这里未接入调度器、数据库、持久化预约、双查采集、消息发送、审批、释放或交付。将来若接入执行器，需先按上一版状态做原子条件写入，失败时丢弃建议，再次检查权限、停令和现场证据后方可执行。
