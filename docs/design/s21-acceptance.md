# S2.1 验收记录 · 历史缺陷、关联和原号重开

[开发路线](roadmap.md) · [设计与接口](defect-history.md) · [验收矩阵](acceptance.md) · [S2 原始记录](s2-acceptance.md) · [HTML 原型](index.html)

**结论**　M1–M8 在单机离线范围通过。没有启用 S3。历史动作由测试显式提交，维护关闭，未接入真实 IDE、模型、审批、派单、生产账本或迁移。

## 如何区分历史记录、当前实测和复发演练

本轮给 S2 独立复核时发现的五个问题分配展示编号。S2-04 和 S2-05 原来共用一个回归测试，本轮分别建档。历史输入来自 S2 复核记录，登记时间按本地日期记到天。未取得修复前的完整构建，未将模拟状态当作旧版本实跑。当前代码在隔离副本上重跑了下列四个保护测试。

| 历史发现 | 当前复验的实际约束 | 定位 |
| --- | --- | --- |
| S2-01　提交后到水位发布前，旧备份可能丢掉撤权 | 构造原事务已提交和已回滚两种待核现场。对账前均拒绝恢复。原库核验后，只有已提交分支保有撤权，仍拒绝旧备份 | [disk.rs](../../crates/workflow-store/src/disk.rs) 的 `interrupted_publication_requires_the_original_sqlite_outcome_before_restore` |
| S2-02　目录副本可另起写者 | 同一身份的副本打开和恢复都报错，原库水位不变 | [recovery.rs](../../crates/workflow-host/tests/recovery.rs) 的 `copied_directory_cannot_become_a_second_writer` |
| S2-03　缺原件或串号回执曾误清未决 | 缺件、串号和翻转结论都被拒绝。本轮补查对应两个操作仍为待核，正确回执只结清原操作 | 同文件的 `offline_comparison_has_no_side_effects_and_a_receipt_cannot_move_between_operations` |
| S2-04　全局停令期间仍受理未知工单 | 停令优先，水位不动。释放后原号才记录未知工单终局 | 同文件的 `wrong_context_and_global_stop_precede_version_and_unknown_task_rejections` 后半段 |
| S2-05　错误持票上下文可探测版本并占号 | 错误上下文在版本判断之前被拒，原号无记录，水位不动 | 上一测试的前半段 |

[历史集成测试](../../crates/workflow-host/tests/history.rs)在空账本中登记事实、根因、修复引用、保护用例和当时的独验摘要。测试把用例源码固定为档案材料的一部分，单独执行保护用例验证当前行为。测试角色和证据封装是本轮构造的输入，不是当时的签名。演练使用 `simulation/` 来源，在临时库复现独立确认、重开与竞争。原五项的历史关闭事实未被改写。

另有一项**本轮新发现的真实关联**。如果 A 归入 B，A 所在线暂停后，再把 B 归入 C，曾会间接改动 A 的主单。已修正为比较归并前后整条链并查停令。用 S2.1-01 登记这次发现，按“停令”回溯到 S2-04。两者共享风险主题，根因和断言不同。用 `RelatedTo` 关联，两案独立，S2-04 的历史及关闭状态完全不变。

## 主责场景

| 场景 | 实测结果 |
| --- | --- |
| M1　检索 | 五个案例均可按原号、断言、症状及结构定位。查 `disk.rs` 稳定返回两项，无关查询为空。来源精确匹配区分大小写，并回显实际命中的发生号 |
| M2　重报 | 换主体同源同证不加发生。异文、缺证、换号复用和错主体绑定均被拦截。同一已知原因的新发生追加，未知原因另留档案 |
| M3　关系 | 10 类关系按端点和方向校验。覆盖双向去重、主单链、反向冲突、纠错回滚、撤销与拆分。保留已知原因的主单索引 |
| M4　复发 | 旧版、覆盖不明、不同原因、根因未明、不同断言、未稳定复现均不重开。有效新证据仍需独立签收岗确认 |
| M5　周期 | 新失败使未签收提议失效。拒绝作者换岗自签、错保护用例和旧修复。两次关闭和两次重开后同号进入第 3 周期，历史前缀逐项不变 |
| M6　权限 | 工作岗与盲审岗不得读写完整档案。已撤权不能查，降权只可查旧结果。停令覆盖直接端点与间接改变归属的对象。未决槽不能改关系 |
| M7　并发与恢复 | 两个确认请求竞争同一版，只有一个新周期。另一请求保存过期结果。同号重放不增水位。SQLite 冷开及完整增量恢复后逐键相等，缺段拒绝 |
| M8　实际事项 | 新需求可回查风险、保护用例和已失败方案。显式关联与重开之后，已交付工单、工单回执与业务事件不变，未自动续领或发出通知 |

## 复现与结果

在 Windows 上使用 rustc 和 cargo 1.96.0。按 [S1 清单算法](s1-acceptance.md)计算 Cargo.toml、Cargo.lock 和 crates 下所有文件。S2 输入为 `cef3d8cbec5532268baadacf7cf43ad4ebd59b5a4b4eefa8fa7d3a84424e9fad`。本轮输入为 `7f319b2ded33fa188a640e08cd507485b35663457a701dcc6a2fcd72396dbbc5`。每次从项目复制这些输入到新的临时目录，构建输出定向到该目录内另一位置。测试完成后核对源码摘要与目录回收。

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo fmt --all --check
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
cargo test --workspace --offline --locked --no-fail-fast
cargo test --release --workspace --offline --locked --no-fail-fast
cargo test --release --offline --locked -p workflow-domain defect_links
cargo test --release --offline --locked -p workflow-host --test history
~~~

调试版和发布版各 102 项通过，无失败和忽略项。包括 S2 的 81 项、[8 项关系规则](../../crates/workflow-domain/src/defect_links.rs)、12 项历史集成和 1 项新增的[编译拒绝测试](../../crates/workflow-adapters/src/port.rs)。格式与严格 Clippy 均通过。发布版单独按精确名称复跑上表四个保护测试，另以 4 个测试线程运行历史集成程序 10 轮，共 120 次通过。重复运行不增加主责场景数。

独立复核另从全新副本复跑关系 8 项、历史集成 12 项。随后补充按组件单查、纠正前后端点查证、关联工单反查，以及插件与 Skill 摘要实读和编译边界。最终完整套件覆盖这些补充断言。首个较长临时路径发生链接器 LNK1104，改用短临时目录后成功。未修改系统路径设置。

本轮还纠正了两类检索和归并问题。来源号原先忽略大小写，追加发生命中时可能显示首次来源号，现优先匹配并显示精确来源。主单归并原先可能让未归因档案遮住确定的指纹索引，现拒绝该方向，反向归并仍允许。

**原型验证**　离线浏览器检查 6 个分区、78 个验收条目、30 个反馈主题、跨页反馈与 JSON 导出、五项检索、关联更正和撤销、旧版与新证据分流、反例重放、两轮重开和重置。覆盖桌面及窄屏。原型只保存本页演练，导出仅含评议，未与 Rust 账本连通。

**范围**　覆盖本地小型账本。构建是否确实包含某修复、原件来源和人员身份由可信宿主提供。未验证跨机器灾备、真实签名、全量项目导入、语义模型或大规模索引。S3 的自动触发与调度尚未开始。
