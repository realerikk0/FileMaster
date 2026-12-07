# 远控与 MCP：基线及验收准备

本文件记录 0.5.0 阶段的基线计划和验收方法。后续的部分跨机实测见 [远控和 MCP 验证记录](validation-remote-mcp.md)，工具接入见 [MCP 接口文档](remote-mcp-api.md)。完整实机矩阵和旧版基线 P95 尚未完成。

## 改造前检查的源码事实

下列内容为 0.5.0 阶段的源码静态检查。

| F | 当前模块／代码位置 | 结论及下一步 | MCP 对应 | A |
| --- | --- | --- | --- | --- |
| F01 | `src/RemoteViewer.tsx` 的键盘/画布焦点；`remote/types.rs::DesktopBackend` | 缺远端窗口事实；本机 focus 不能证明远端目标，误投仍待复现 | session_state、control、window_focus | A01/A16 |
| F02 | `RemoteViewer::clipboardAction`、`RemoteManager::clipboard` | 已有 UUID 回包握手，不是固定 sleep；缺内容读回、版本及目标复核 | clipboard_read/write、input_paste | A03–A05 |
| F03 | `remote/native/windows.rs` 的键映射 | Meta→Win／Control→Ctrl 已有；需要显式远端快捷键及本机拦截实测 | input_key | A02 |
| F04 | `RemoteViewer::clipboardAction` | 新操作未清旧 error，读取失败保留旧 text；底层迟到 UUID 已隔离 | operation_get、请求状态 | A05/A06 |
| F05 | `RemoteViewer` 面板布局、`remote.ts::imagePoint` | 面板改变画布位置；已有留白/比例映射，底层坐标错误未证实 | screen_capture、input_pointer | A09–A11 |
| F06 | `DesktopBackend`、Windows 原生层 | 尚无前台窗口／窗口枚举／UIA 服务，权限字段不是控件树 | windows_list、ui_tree/action | A17 |
| F07 | `receiver.rs::complete_sync`、`sender.rs::apply_completion` | 已有接收端校验及完成回执；发送端未保留远端路径／独立校验收据 | file_transfer 系列 | A12/A13 |
| F08 | `RemoteManager::input`、`ControlMessage` | 入队成功无注入回执；旧 revision 可静默丢弃；缺通用持久幂等与查询 | operation_get、events_poll、全部写工具 | A07/A08/A16/A19 |
| F09 | `App.tsx` 文件选择、`RemotePage`、`RemoteViewer` | 已有部分可访问名称；对话框取消焦点与双向返回入口待补，原生编号另行归因 | 人工导航／本机辅助功能 | A14/A20 |

复用时另有四处需要避免语义误用：`Receiver::status` 会 reconcile 并改变文件／状态，不能直接作为 MCP 只读查询；原有恢复会修复损坏断点，严格 resume 需先校验并拒绝不匹配；`RemoteManager::frame` 消费唯一最新帧，MCP 截图需共享快照；现有释放接口忽略部分原生失败，不能把它作为“已确认释放”的证据。

## 可运行的准备工具

要求 Node.js 22.19+。Windows 采集与 WPF fixture 使用 Windows PowerShell 5.1／系统 .NET Framework WPF，不需要安装 SDK。现有 FileMaster 支持声明仍为 macOS 12+ 控制端、macOS 13+ 被控端、Windows 10/11 x64；本次新的真实验收目标是独立 macOS 和 Windows 11，其余平台不能由此自动获得通过结论。

Node测试中的可选XAML静态解析使用Python 3；未安装时明确skip，不自动安装。Windows上的加载测试使用系统powershell.exe，其他系统明确skip；静态检查不能替代它。

在仓库根目录执行：

```sh
# 自动化检查；只测工具及数据处理，不操作远端
npm run test:acceptance

# 创建绑定当前源码的准备档案：A01–A20 blocked、零实测样本
node scripts/acceptance/prepare.mjs \
  --out artifacts/remote-acceptance/preparation-001

# 可重复的公开测试文本、中文空格路径、空文件及空目录
node scripts/acceptance/make-test-files.mjs \
  --out artifacts/remote-acceptance/fixtures-small-001

# 另建一套，追加真正写入的72MiB及1025MiB文件，约需1.1GiB空间
node scripts/acceptance/make-test-files.mjs \
  --out artifacts/remote-acceptance/fixtures-large-001 --large

# 本机只读环境观察，输出目录必须已经存在
node scripts/acceptance/collect-environment.mjs \
  --binary /Applications/FileMaster.app/Contents/MacOS/FileMaster \
  --role controller --repository "$PWD" \
  --output "$PWD/artifacts/remote-acceptance/preparation-001/evidence/mac-environment.json"
```

所有输出文件／运行目录都拒绝覆盖；重新运行使用新目录，不能删除旧证据后把新结果冒充原结果。素材是输入，素材 manifest 的本机哈希不等于远端文件已验证。大文件为公开重复数据，不用于证明压缩吞吐能力。测试文本同时提供 LF／CRLF、空文本、末尾换行、恰好 65,536 UTF-8 字节及超限版本；多行内容只先发往空白测试编辑器，不能直接发往终端。

Windows 命令中的路径必须替换为实际观测的路径，不假定程序装在示例位置：

```powershell
powershell.exe -NoProfile -File .\scripts\acceptance\Collect-Environment.ps1 `
  -BinaryPath 'C:\Tools\FileMaster.exe' -Role host `
  -OutputPath 'C:\FileMasterTest\windows-environment.json'

# 先进行实际XAML加载检查，不显示窗口、不创建输出目录
powershell.exe -NoProfile -STA -File .\scripts\acceptance\Start-TestWindow.ps1 -ValidateOnly

# 实际独立测试窗口；必须使用新目录
powershell.exe -NoProfile -STA -File .\scripts\acceptance\Start-TestWindow.ps1 `
  -OutputDirectory "$env:TEMP\FileMasterAcceptance\baseline-wpf-001"
```

执行策略或系统权限阻止时记录原始错误，遵守现有组织规则，不在脚本内绕过。WPF 控件标识、坐标／拖动／滚动步骤及隐私说明见 [WPF 测试窗口说明](../scripts/acceptance/WPF-TEST-WINDOW.md)。该窗口记录真实收到的事件，但不能判断事件来自人工还是 FileMaster；必须与控制端证据关联。

两端环境采集格式为 `filemaster_environment`，是原始观察，不是可以直接替代 run.json 的身份声明。显示器物理像素、桌面点和有效 DPI 分别保存；无法可靠读取的缩放留空。仓库提交与已安装二进制的关系默认 `unverified`，需用构建记录和 SHA256 核对，不能因为在源码目录执行采集就宣称程序来自当前提交。

## 先建立真实基线

1. 确认远端机器身份、Windows 11 版本和可执行入口，确认它用于本次独立测试。只读主机检查不等于获准新建 FileMaster 远控权限；沿用已授权配对，缺权限时由操作人员按产品正常流程处理。
2. 保存两端旧版程序的版本、SHA256、实际源码来源和环境观察；冻结显示器、DPI、网络、目标应用版本和测量协议。不要用历史 0.4.0／0.5.0 文档代替本次记录。
3. 按上表复现 F01–F09。基线核心任务固定为“空白目标已准备→同一文本发送／粘贴→目标实际内容读回核对”。记录旧版所有截图、点击、展开、定位、重试及人工补救，不能仅统计优化后的按钮数。
4. 同一观察者使用单调时钟测量每个区间；不能用未经同步的 Mac／Windows UTC 时间相减。总流程与各阶段独立统计，不将系统调用耗时解释为应用完成耗时，也不把重叠区间相加。
5. 至少30轮核心任务。旧版不可观测的接收／注入阶段写 null 和原因；不能倒填“成功耗时”。另行规划断线、回执丢失、被控进程崩溃、取消及其他已声明故障，每类至少3轮。
6. 原计划要求功能实现前写入真实基线；用户后来调整为先实施、最后验证。后续须使用保留的旧版在同一环境补测，不能将新版结果作为旧版基线。记录具体 P95 值及目标：核心往返次数减少至少50%，完整流程和可比较阶段 P95 不退化。未知的新阶段单独声明观测方法与有限超时，不凭空设性能达标值。

连接中断、崩溃、目录冲突或损坏注入只在隔离测试实例／目录执行。不得碰生产采集进程、现场驱动、控制器参数或工业设备。

## 证据记录与比较

`scripts/acceptance/evidence.mjs` 是严格元数据记录器，不是远控执行器，也不能独立证明操作者提交的文件来自真实机器。使用 `--help` 查看命令；输入均由 JSON 文件提供，避免把文本／凭据写入命令行。

```sh
node scripts/acceptance/evidence.mjs init --run-dir artifacts/remote-acceptance/baseline-001 --input baseline-manifest.json
node scripts/acceptance/evidence.mjs add-sample --run-dir artifacts/remote-acceptance/baseline-001 --input sample.json
node scripts/acceptance/evidence.mjs case --run-dir artifacts/remote-acceptance/baseline-001 --input case.json
node scripts/acceptance/evidence.mjs report --run-dir artifacts/remote-acceptance/baseline-001 --output baseline-report.json
node scripts/acceptance/evidence.mjs compare --baseline artifacts/remote-acceptance/baseline-001 --candidate artifacts/remote-acceptance/candidate-001 --output comparison.json
```

格式可以从 `prepare.mjs` 和 `evidence.test.mjs` 的明确测试输入学习，**不能把单测假设备、假哈希或假样本导入实测运行**。准备目录不升级为实测目录；确认实际环境后创建独立 baseline／candidate 运行。manifest 的 measurement 保持同一逻辑任务定义，原始工具调用序列保存在证据中。

关键字段：

- `run.json`：runId、kind（preparation/baseline/candidate）、evidenceKind（automated_test/real_cross_machine）、完整源码提交及dirty标志、两端设备/OS/显示/程序身份、网络和目标应用版本、共同测量口径。真实运行要求两个独立物理设备及两端程序哈希；缺字段拒绝，不猜测。
- `sample.json`：sampleId、scenarioId、轮次、起止时间、测试结果、分阶段耗时、各缺失原因、工具往返／重新定位／人工补救次数、安全错误标志、实际证据路径。故障场景与正常场景分组；动作结果 unknown 与“正确处理 unknown 的故障测试通过”必须在证据里区分。
- `case.json`：caseId（A01–A20）、递增revision、pass/fail/blocked/not_run、观察时间、步骤、预期、实际及证据。失败不得通过旧成功卡或人工修好改写为自动通过；新的修订保留历史。
- 先把证据放入运行目录的 `evidence/`，再记录相对路径；记录器计算文件哈希，后续报告重新校验，证据丢失／改变会阻止通过。它不能抵抗有权限操作者同时重写证据和元数据，不能作为签名审计系统。
- 同 sampleId 同内容幂等；异内容冲突，同场景同轮次拒绝重复计数。用例更新追加revision；报告输出也拒绝覆盖。
- 空样本输出 n=0、分位数/失败率=null；缺阶段输出missing及原因。分位数使用nearest-rank，保留失败样本，不忙轮询、不合并故障耗时来美化正常流。比较全部声明的正常场景；核心要求30轮，其他场景至少1轮并显式报告小样本局限，不能凭一轮证明稳定的尾延时。
- `functionalGates` 仅判断功能／可靠性记录，不独自宣告交付；比较报告结合前后环境、性能及功能门禁。场景用 `minimumPhase` 声明开始要求的阶段：核心输入／故障为p0，文件为phase1，后续阶段继承前面阶段要求。P0不因尚未实施的P1文件场景缺测而判失败。缺少必要观测不能因“旧版不可观测”而被当成候选通过。

退出码：记录／报告输出成功为0，输入或I/O错误为1；compare失败为2、blocked或不可比较为3。**report退出0只表示报告生成，不表示验收通过；compare性能通过也仍须检查对应delivery阶段。**

默认不收集屏幕、完整剪贴板或密码。WPF fixture 只有显式 `-RecordTestText` 才记录其测试编辑框内容；只能使用公开素材。原始记录留在 Git 忽略的 `artifacts/` 或明确指定的测试目录，不提交用户数据。所有准备工具都不冒充候选 MCP 实现。

## A01–A20 的当前状态和门禁

准备工具为每项生成步骤和预期。新准备档案初始状态为 `blocked`，包含零实测样本。后续验收以实际记录的执行结果为准。

| 阶段 | 必须通过的用例 | 额外条件 |
| --- | --- | --- |
| P0 | A01–A08、A16、A19及A20相关回归 | 核心连续30轮、每故障至少3轮；无误投、损坏、重复和未标明不确定状态 |
| 第一阶段 | A01–A16、A18–A20 | 全部16个MCP工具真实客户端验收、图像可读取、文件落盘与独立哈希收据 |
| 第二阶段 | A17及受影响回归 | 真实记事本／WPF语义读取和操作，权限及降级结果 |

最终还须人工审查证据与版本、实际分发包、完整schema、客户端接入说明及三条演示。代码测试、包生成、输入发送、TCP可连接和最终靠人工修好，均不能替代这些证据。

## 本批准备工具的验证记录

历史准备阶段在 Apple Silicon macOS 上核对了以下工具。

- `npm run test:acceptance`：45项，44通过、1跳过。跳过项是必须在Windows执行的PowerShell/WPF加载检查；通过项包括元数据校验、FIFO拒绝、Rosetta架构识别、证据去重与完整性、阶段门禁、空数据、不覆盖、公开素材和静态XAML契约。
- `npm test`：原有前端47项通过；未修改产品Rust或React逻辑，没有重复运行原生Rust全套或生成新版安装包。
- 生成公开72MiB及1025MiB文件后，重新打开全部10个素材文件，字节数和SHA256与素材清单一致；**仅是本机素材验证，没有传到远端，不计A12通过**。
- Mac 环境采集器能够读取已安装程序和显示配置。程序与待测源码的对应关系需要独立确认。
- 默认日志、密码字段、DPI未知状态、动态节点生命周期、阶段门禁已经交叉审查；Windows采集器与WPF运行仍未验证，不声称PowerShell编译或原生UIA通过。
