# 并行分支、批量集成与冒烟验证

## 开始

在仓库根目录执行。需要本机 Git（支持 `merge-tree --write-tree`）、Rust 2024 工具链及已缓存依赖、Python 3.12。界面测试还需 Node、Playwright 与 Chrome。在 Windows PowerShell 中可用以下命令。使用新的仓外构建目录。

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
cargo build --offline --locked -p workflow-host --bin workflow --bin workflow-batch
$bin = Join-Path $env:CARGO_TARGET_DIR debug
rustc --edition 2024 checks/s7_fixture.rs -o "$bin/s7_fixture.exe"
python -I -B -X utf8 checks/smoke.py "$bin/workflow.exe" "$bin/s7_fixture.exe" --gui
~~~

快速冒烟使用独立临时库和合成执行器。覆盖并行工作树、固定测试与开发同时进行、组合回归、合并冲突、故障定位、依赖等待、候选重测、在新基线上修订、同批去重、重启后关联、获准后派发及独验。去掉 `--gui` 可省略浏览器。

## 固定回归

从仓库根目录选择以下一条命令。批量集成的固定检查器使用默认入口。完整桌面检查使用同一套离线构建并追加浏览器步骤。

~~~powershell
python -I -B -X utf8 checks/fixed_suite.py
python -I -B -X utf8 checks/fixed_suite.py --gui
~~~

批量集成会用同一固定检查器先测基线，再测候选。脚本从各自的被测工作树读取，因此基线也必须已包含 `checks/coord_close_race.py` 以及 `checks/agent_host_sessions.py` 的 `pending_charge` 和 `same_case` 两个场景。任一缺失时返回 2，停止归责。

每次使用新的仓外临时目录。构建前检查 rustfmt 和 Clippy 组件，并用 `rustc -vV` 的本机目标过滤 `cargo metadata --locked --offline`，核对锁文件与离线依赖。预检失败返回 2，保留诊断，不输出依赖清单。

预检通过后运行格式检查、Clippy、工作区测试，构建一次 `workflow`、`workflow-batch`、`workflow-coordinate`，并单独编译一次 `checks/s7_fixture.rs`。脚本记录这四个程序的 SHA-256，全部通过前重新比对。Pilot 只用独立临时库、回环端口和合成回件。默认入口包含以下检查。

- 本机 Web 基础检查与上文的批量集成冒烟。
- [协调器](project-coordinator.md)的清单核对、故障续办、常驻等待、跨 Sprint、新单、局部阻塞、费用待核与耗尽、人工暂停和 STOP。重启场景会终止该 Pilot 自己的空闲测试工作进程。
- 在 Sprint 关闭预检后插入合成新单，验证版本冲突与拒绝回执均已核实时可以重新关闭，请求未送达、409 响应丢失或回执查询响应丢失时保留原件等待，不重发。
- [会话中心](agent-sessions.md)的登记 API、重放与冷开、执行三阶段、封存恢复、重复升级和补证续办。宿主会话检查复用完整的 [费用待核](charge-retirement.md) 场景，核对迟到回件、原单接续和后续领取。无需重复编译夹具或再跑独立费用入口。

`--gui` 还会运行批量集成的宽窄屏检查、会话中心轮询和原件回链、[桌面总览、导航和五项并行场景](desktop-parallel.md)。预检要求 Node 能从 `checks/` 解析 Playwright，并成功启动本机无头 Chrome。外置模块可在当前进程设置 `NODE_PATH`。缺依赖时返回环境阻塞，不下载工具或跳过检查。固定入口不保留截图。

Python Pilot 的独立业务断言失败返回 10，包括浏览器成功后回读发现业务状态被改写。未能启动、超时、缺失夹具、浏览器握手失败或工具进程没有确认成功时返回 2，需查原始输出。两种失败都不能记作通过。

可用 `python -I -B -X utf8 checks/test_fixed_suite.py` 单独检查入口选择和失败分类。这组单测不启动编译器、宿主或浏览器。原有单工单九步验证独立运行。上述入口都不申请真实模型权限。

## 接入工程

1. 在工作台确认已有工单及范围。只使用已审阅、允许运行的本地提交。**临时工作树不提供执行安全隔离**。对不可信 PR 需外部沙箱，不在含凭据的账户运行。保持主工作树和每个代理的目录分开；同一分支同一时刻一个写者。
2. 以已确认的提交作为基线。下例使用变量 `$lab` 指向不存在的仓外目录。完成后两个代理分别在 `$lab/11`、`$lab/12` 下工作。代理无写权限时由持有写权的集成者落库。分支位于无远端的临时克隆，不会改变源工程。
3. 创建只允许可信协调者写入的批次收件与报告目录，固定测试程序放在该克隆和代理目录之外。每份清单冻结基线、PR 编号、提交、工单和直接前置。前置必须排在前面，至多 16 条关联。用完整对象号，禁止引用可变分支名。PR 编号由提交者对照来源填写，内部试验使用本地编号，不能据此断言 GitHub 合并。
4. 在独立终端运行一次 `run` 或限时 `watch`。确认测试摘要后才能运行。多个代理可继续在各自分支提交。监听窗口内按文件名顺序串行验证不同批次，清单写完再以新文件名原子放入，避免重投。每个窗口一个监听进程，到期停止接收；已开始的验证按自身超时结束。保留生成的报告，进程重启前移走已处理的清单。

~~~powershell
$base = git rev-parse HEAD
python -I -B checks/batch_git.py branches . $lab $base 11 12
# 各代理提交完成后，在工作台确认关联及前置，再生成本批清单
$repo = Join-Path $lab repo
$changes = @(
  @{pr=101; jobs=@(11); head=(git -C $repo rev-parse ticket-11)}
  @{pr=102; jobs=@(12); head=(git -C $repo rev-parse ticket-12); needs=@(101)}
)
$inbox = Join-Path $lab inbox
$out = Join-Path $lab reports
New-Item -ItemType Directory $inbox,$out
@{base=$base; changes=$changes} | ConvertTo-Json -Depth 8 | Set-Content "$inbox/run-1.json" -Encoding utf8NoBOM
$check = (Resolve-Path checks/fixed_suite.py).Path
$pin = (Get-FileHash $check).Hash.ToLowerInvariant()
python -I -B checks/batch_git.py watch --repo $repo --engine "$bin/workflow-batch.exe" --input $inbox --out $out --checker $check --pin $pin --seconds 900
~~~

例中 `utf8NoBOM` 需 PowerShell 7。替换为 `run`，将 `--input` 指向单个文件并去掉 `--seconds` 可执行一轮。自定义测试入口是已审阅的外部 Python 文件，工作目录为固定 Git 候选，退出 0 表示通过，10 表示已确认回归，其他值代表环境阻塞。基线不绿、证据不足、不稳定或超出预算均需核查，禁止归责。监听命令非零退出时应同时检查报告和阻塞提示。

## 从失败恢复

- Rust 引擎按声明顺序试合并，逐步缩小失败集合，并把前置带入测试。发现多个独立故障时继续剔除。结果是按照该删除顺序无法再缩减的复现组合，不能独自证明具体哪一行有错。等待前置的后继不归责。再次复现后，对保留组重测，最多 128 次观察。保留本地 `refs/workflow/candidates/<批次摘要>`。确认故障时同时记录[原报告摘要与修订基线](s719.md)。不自动改写主分支或远端。
- 在“隔离验证 → 多分支集成”粘贴本地报告，确认后登记。亦可在可信运行环境显式指定 `--office <本机运行目录> --project <对应源仓库根>`，仅向绑定的本地工作台提交报告。测试进程不接收工作台访问参数。工作台核对现存工单、首尾绑定、每次选择顺序和重放结论。报告仍依赖导入者核实来源，摘要不构成独立签名。
- 每个失败批次只建一张故障工单，成功只记关联。原工单和故障工单显示关联 PR、复现组合及候选提交。排程及授权沿用现有规则。批次键来自基线、按序关联和套件；同键不同证据拒绝覆盖。新提交或变更套件形成新批次。导入不会代签、扩大权限或将已签收工单自动重开。
- 由原责任人对照复现组合、原始提交和差异确认原因。在已通过测试的新候选上，以 `python -I -B checks/batch_git.py revise $repo <本地报告路径> 101 <新目录>` 创建修订分支。选择各仓库及其 Git 元数据外的新目录。须保有原候选和完整报告的直接引用，缺失时保留原件，按修订说明核查。三方应用原差异，有冲突时留给对应代理。核查、修订、补回归后提交，前置修完再接续依赖项。以新候选为基线重新送测，确认关联和证据后沿故障单独验。
- 不将一次性试验、固定检查、真实供应商并行写仓和 GitHub 正式合入混为一项验收。真实线上合并、外部不可信提交执行和无人审批的供应商调度不在这一版内。
