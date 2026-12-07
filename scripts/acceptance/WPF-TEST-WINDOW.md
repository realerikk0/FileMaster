# 独立 WPF 验收窗口

`Start-TestWindow.ps1` 是真实 WPF 测试目标，用于 A09／A11／A17 及焦点、文字读回的验收准备。它不连接 FileMaster，不注入输入、不读取剪贴板、不运行终端命令，也不安装组件。**窗口收到事件不等于 FileMaster 已被验收**；事件来自人工还是远控不能由本窗口确定，必须与控制端操作回执关联。

## 运行

在独立 Windows 11 测试机上使用系统自带的 **Windows PowerShell 5.1／.NET Framework 4.8 WPF**，无需 .NET SDK 或管理员权限。每次使用新的 PowerShell 进程和新的输出目录：

```powershell
powershell.exe -NoProfile -STA -File .\scripts\acceptance\Start-TestWindow.ps1 `
  -OutputDirectory "$env:TEMP\FileMasterAcceptance\baseline-wpf-001"
```

输出目录已存在时脚本拒绝启动，不覆盖已有证据。显示测试窗口时 `ShowDialog` 会按正常 WPF 行为激活该窗口，可能改变前台窗口；脚本不自动聚焦 Editor，操作者仍须明确选择并核实输入目标。关闭窗口即结束；脚本不调整 FileMaster、权限、防火墙或设备配置。若本机执行策略禁止脚本，按现有组织规则处理，不由脚本绕过。

脚本只在当前测试线程启用 per-monitor-v2 DPI awareness；设置失败会停止。真实窗口创建后还会检查窗口和调用线程的实际 DPI awareness，每次坐标观测再次校验；失败则停止物理像素观测并使运行失败。`GetWindowRect` 失败时记录 `windowRect=null`，不以全零坐标代替事实。成功设置线程不等于 WPF 窗口已经完成运行验收。

先做本机加载检查，不显示窗口、不创建日志目录：

```powershell
powershell.exe -NoProfile -STA -File .\scripts\acceptance\Start-TestWindow.ps1 -ValidateOnly
```

这只验证入口条件及实际 WPF XAML 加载，不能代替 UIA 或远控测试。PowerShell 7、macOS／Linux 均不支持运行本脚本。

## 控件与复现步骤

| AutomationId | 用途 |
| --- | --- |
| `fixture.window` | 独立测试窗口，不按标题猜测窗口身份 |
| `fixture.editor` | 空白多行 TextBox；Enter 只插入换行，可用于 UIA Value／Text 读回 |
| `fixture.text.status` | 当前 UTF-16 长度；不是 UTF-8 字节数或 Unicode 码点数 |
| `fixture.readonly` | 只读 TextBox；set_value 必须拒绝 |
| `fixture.password` | PasswordBox；UIA 不得读值，fixture 不读取 Password 属性、不记录此控件的键盘事件 |
| `fixture.increment`、`fixture.counter` | Invoke／点击后计数加一；用重复请求验证没有重复副作用 |
| `fixture.duplicate.one`、`fixture.duplicate.two` | 两个名称均为 `Same name` 的按钮；只按名称匹配应报告歧义 |
| `fixture.disabled` | 禁用按钮；操作应拒绝 |
| `fixture.replace.node`、`fixture.dynamic.target` | 替换真实 Button 实例但保留 AutomationId；每个实例的 Tag 保存自己的创建代次。调用事件分别记录该实例的 `nodeGeneration`、当前 `currentGeneration` 和 `isCurrentNode`，旧节点即使被错误调用也不会记成新节点成功 |
| `fixture.dynamic.status` | 当前动态节点代次；不能用它冒充 FileMaster treeRevision |
| `fixture.target.nw/n/ne/w/center/e/sw/s/se` | 九个独立坐标目标；点击事件返回实际目标 ID |
| `fixture.drag.handle` | 可拖动方块；drag_started／drag_completed 及期间采样记录实际位置 |
| `fixture.scroll.area`、`fixture.scroll.status` | 二维滚动区域及实际偏移；测试前将指针放在区域内 |
| `fixture.snapshot` | 记录当前 HWND、PID、DPI、窗口及目标的屏幕物理像素几何 |
| `fixture.reset` | 明确清空测试编辑框并归零计数，便于下一轮；不清空日志 |

1. **文字读回**：先用 UIA 定位空白 `fixture.editor`，执行待测粘贴或 set_value，再由 UIA 读取该控件的实际值。默认日志只记长度，不能拿长度相等当成文本一致。密码控件使用专门测试字符串，不能使用真实密码。
2. **坐标和 DPI**：点击 `Record geometry`，保存候选截图的 frameId／映射，将目标中心换算到返回截图坐标；实际点击后核对 `button_clicked.targetId` 和 pointer_down／up 的 `screenPx`。修改 DPI、分辨率、显示器、窗口位置后重新记录几何。滚动区域外或被祖先裁剪的目标不应按几何中心直接点击。
3. **拖动**：记录拖动方块起点，执行拖动，核对 drag_completed 的屏幕物理像素终点及 `cancelled`。移动采样最多每 100 ms 一次，不是完整原始输入轨迹。
4. **滚动**：先移到 `fixture.scroll.area`。垂直滚动使用 WPF 自身行为；水平滚动由 fixture 对 `WM_MOUSEHWHEEL` 实现 **每 tick（120 原始单位）40 WPF DIP**。日志同时包含原始 Windows delta 和实际 WPF 偏移，不能将 DIP 当成远端物理像素。垂直原始正数向上，水平原始正数向右；与 FileMaster 的正数右／下契约分别核对。
5. **旧节点和歧义**：保存动态节点，点击 Replace dynamic node 后尝试旧节点；应由 FileMaster 返回 stale_element。重复名称用例应返回歧义，不能默认第一个。fixture 本身不会替 FileMaster 生成这些错误或成功结果。

Window／TextBox 的名称、AutomationId 都通过真实 WPF UIA provider 暴露；是否被候选语义桥正确返回仍需实测。此窗口不能用于证明“不支持 UIA”或安全桌面拒绝场景，这两项需要独立真实目标。

## 日志和隐私

每次输出：

- `environment.json`：脚本 SHA256、进程、PowerShell／CLR／Windows build、DPI 设置请求、是否启用测试文本记录。`acceptanceStatus` 固定为 `not_run`，只表示 fixture 不自行裁定通过。
- `events.jsonl`：递增序号、UTC 时间、进程内单调 elapsedMs、真实 WPF 事件及观测值。`source=wpf_fixture_observation`；不宣称是 FileMaster 的 remote_received／os_applied 回执。

默认不记录文本值、文本哈希、剪贴板、密码值；字符键名也会变成 `redacted_text_key`，避免从键序列重建文字。只有显式添加 `-RecordTestText` 才记录 **本窗口 Editor** 的测试文本，最多 65,536 UTF-16 单位，并标记截断。该模式只用于公开测试数据；密码控件始终不记录值和键盘事件。

全局修饰键／鼠标按钮状态用只读 `GetAsyncKeyState` 观察，名义采样间隔 100 ms，在测试窗口失焦后仍可观察。采样前后要求当前 Windows 会话为 `WTSActive`、前台窗口可读取且属于同一会话、输入桌面可读取且为 `Default`；不满足时返回 `UNKNOWN` 和具体原因。

即使这些检查通过，`GetAsyncKeyState` 返回零仍可能表示访问不可用，不能直接证明已释放。每条状态记录包含 `stateAvailable`、`observationUncertainty`、`releaseConfirmed=false`，画面显示“release unconfirmed”；它只作辅助观测，不能取代被控端注入／清理回执或人工确认。它不能区分人工与注入来源，不覆盖任意字符键；WPF 调度阻塞时采样会延迟，检查与读取之间也可能变化。保留实际时间戳，不能把 100 ms 采样间隔当成端到端释放保证。

事件最多 20,000 条或约 16 MiB。达到限制或写入失败会在窗口显著显示 `LOG FAILED`，并在退出时报错；该轮证据不完整，需要新目录重跑。正常退出有 `fixture_closed` 事件；进程被杀、日志失败或缺少结尾事件的运行不能自动判为完成。原始证据只保存在显式选择的测试目录，删除该目录即可清理。

## 当前验证边界

本仓库新增此 fixture 时仅做了 macOS 上的静态 XML／隐私路径检查；未在 Windows 加载 WPF、读取 UIA、发送远控输入或完成跨机验收。`wpf-fixture.test.mjs` 检查公开控件契约和敏感数据边界；XML 检查使用已有 Python 3，缺少时明确跳过。Windows 专用加载检查在其他平台明确跳过，不能把静态测试通过写成 PowerShell 已执行。测试机到位后必须先执行 `-ValidateOnly`，再完成上述原生及跨机步骤，保留失败输出，不把本说明当成已通过证据。
