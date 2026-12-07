# FileMaster 远控与 MCP 实现及验证记录

0.5.0 阶段完成了源码验证、候选构建和部分跨机实测。完整 A01–A20 验收、同环境旧版对照和 P95 对比尚未完成。

[早期跨机观察](validation-cross-machine-2026-10-29.md)记录了中转链路的连接阻塞。[后续直连](validation-connection-2026-10-30.md)完成约一分钟状态观察和一次复杂文本粘贴，独立读回一致。本机安装与程序包交付见[交付摘要](delivery-2026-10-30.md)。实测结果只对应各自的候选和环境。

## F → 实现 → MCP → 验收

下表概述源码审查与实现对应关系。F01 的实际误投和 F05 的底层映射错误仍待复现。实机另行确认并修复了文件选择后的主窗口焦点权限问题。

| F | 原有事实与本批改动 | 实现位置 | MCP | A |
|---|---|---|---|---|
| F01 | 原来只知本机画布焦点；新增真实远端前台窗口、生命周期 ID、focusVersion、租约和前置检查 | `RemoteViewer.tsx`、`remote/operations.rs`、`native/operations_windows.rs` | session_state、control、window_focus | A01/A16 |
| F02 | 复用已有 UUID 接收握手；新增剪贴板写入读回、版本校验、窗口保存/恢复复查及可用时 UIA 内容验证 | 同上，`native/uia-helper.ps1` | clipboard_read/write、input_paste | A03–A05 |
| F03 | 复用 Cmd/Meta→远端 Win、Ctrl→远端 Ctrl；新增 Win+R/Alt+Tab/Ctrl+V/Esc，顺序注入/逆序释放、期限与本地看门狗 | `RemoteViewer.tsx`、`remote/mod.rs`、`native/operations*.rs` | input_key、control_release | A02 |
| F04 | 修复旧错误与新读取内容并存路径；分离草稿、当前结果和历史；新请求清旧读取结果，代次/递增版本限制更新 | `RemoteViewer.tsx`、`remoteOperations.ts` | operation_get | A05/A06 |
| F05 | 原面板改变画布位置；改固定侧栏与共享帧；截图含裁剪/缩放/原点/布局版本，过旧帧或几何改变拒绝坐标动作 | `remote.css`、`remote/operations.rs`、`remote/mod.rs` | screen_capture、input_pointer | A09–A11 |
| F06 | 原无语义服务；新增窗口枚举、受监督 Windows PowerShell UIA 辅助进程、有限树/文本、节点生命周期和实际 Invoke/SetValue | `native/operations_windows.rs`、`native/uia-helper.ps1` | windows_list、window_focus、ui_tree/action | A17 |
| F07 | 复用现有分块/哈希/完成确认；保留接收端最终重读收据、实际路径、双方 SHA256；改名附件使用实际落盘路径 | `receiver.rs`、`sender.rs`、`media.rs`、`ChatTimeline.tsx` | file_transfer_* | A12/A13 |
| F08 | 原输入入队即返回且无统一日志；新增持久幂等、关联操作/请求/代次、分阶段证据、只查不重放、未知结果和单调状态版本 | `remote/operations.rs`、`automation.rs`、`mcp/` | operation_get、events_poll、全部写工具 | A07/A08/A16/A19 |
| F09 | 增加主/远控窗口返回入口，原生文件选择取消后恢复发起按钮焦点，可访问名称与稳定测试标识 | `App.tsx`、`RemotePage.tsx`、`RemoteViewer.tsx`、`McpSettings.tsx` | 桌面导航/授权 | A14/A20 |

## 实现边界

- UI 复合输入和 MCP 复用同一远端操作服务。人工画布保留已有多人协议；人工接管撤销 AI 租约并停止后续注入，已注入内容不会回滚。
- 租约绑定取消代次；已经取消但尚未启动的工作不能重新采纳新代次。旧定时器/释放请求不能撤销同会话的新租约。取消失败留下 unknown，旧完成回执不能清掉新故障。
- 持久日志保存受保护参数摘要和阶段，不保存剪贴板/截图/UIA 值。完整结果仅在有限内存缓存中保留；重启或过期后标记结果载荷不可用，不伪造原结果。注入与记账之间崩溃仍可能 unknown。
- Windows 语义与复合输入后端已在一次真实 FileMaster 直连会话中完成 Notepad 单轮粘贴及两次 UIA 树读回；此范围以外的控件/故障/权限边界仍待验。其他平台对未实现的原生能力明确 unsupported。原人工通道保留；旧版远端仍可人工读写剪贴板，界面明确缺少内容读回/版本证据，目标验证的组合粘贴要求升级。
- 剪贴板/前台窗口为全局共享资源，验证不构成跨进程原子事务；文字中换行仍可能触发终端执行。系统注入成功只能说明 os_applied。
- 传输仍走已有二进制通道；默认不覆盖，严格续传验证源清单和检查点。额外目标/替换由被控端本机授权。历史 transferId 仅创建者或被显式授予继承权限的客户端可查/取消/恢复。
- 截图坐标绑定 frameId、displayId、layoutVersion 和观测时的窗口几何；2 秒新鲜度是拒绝过旧输入的策略，不是性能保证。
- 20 个 MCP 工具由真实 stdio 适配器经受限本机 IPC 调用服务。没有增加默认 Shell 工具或无鉴权网络端口。完整 schema 用 `filemaster-mcp --print-tools` 或 `tools/list` 取得。

接口、配置、错误和三条可复跑演示见 [MCP 文档](remote-mcp-api.md)，文件语义见 [传输文档](verified-transfers.md)。演示分别核对空白记事本的精确读回、传输收据的任务/清单/双端哈希、WPF 实际计数变化；脚本存在及其拒绝策略测试不等于三条演示已实机通过。

## 软件验证

这一批软件测试在 Apple Silicon macOS 上运行，使用 Rust 1.93.0 和 Node 22.19.0。A 项的跨机验证另行记录。

| 检查 | 结果 |
|---|--- |
| Rust 完整核心回归 `--no-default-features --locked -- --test-threads=1` | 192 passed、0 failed、2 ignored；两个可选10GiB/10,000文件压力测试未运行 |
| 最后取消修复/格式化后 `--lib --test remote` | 77 passed、0 failed（lib55、remote22） |
| Windows 原生操作针对性单测 | 10 passed；取消TLS2项与租约/幂等3项通过 |
| Windows MSVC release 交叉 check | pass，非实机运行 |
| React/Vitest | 49 passed |
| TypeScript/Vite 生产构建 | pass |
| 真实客户端脚本拒绝策略 | 7 passed |
| 验收工具 | 44 passed、1 skipped；Windows WPF加载检查在macOS跳过 |
| 独立adapter导出schema | 真实CLI输出20工具；最终Mac包内adapter再次导出20项 |
| Windows首批候选构建 | 两个x64 PE成功，无VCRUNTIME/MSVCP DLL导入；该批构建记录时未实机执行 |
| Mac首批候选构建 | app与adapter成功，ad-hoc签名验证通过；该批构建记录时未启动GUI/建立会话 |

完整Rust回归的MCP12项含真实stdio子进程与本机IPC，但dispatcher为测试替身；remote22项使用真实TLS/WSS与FakeDesktop，不代表Windows系统输入。最终77项补跑覆盖完整回归编译之后的取消代次修复，不把两轮相同测试合计为新增测试数。编译保留一个 `FrameMapping.captured` 未读取告警。

## 完整实机验收矩阵

下表记录历史候选的验收进度。partial 表示部分子项取得实机证据，blocked 表示整项仍待验证。详细方法见 [验收规程](remote-mcp-acceptance.md)。

| A | 操作与预期要点 | 当前结果 | 当前证据/仍需取得 |
|---|---|---|---|
| A01 | 面板/本机窗口/远端窗口切换后输入，目的端可读且无误投 | blocked | 需真实焦点观察与输入目标记录 |
| A02 | 四种快捷键、取消/断线/崩溃，有限释放或明确 unknown | blocked | 单机取消回归仅辅助；需 Windows 键状态与恢复证据 |
| A03 | 一次粘贴复杂文本并精确读回 | pass（限定单轮） | Mac 与 Windows 直连，一次 input_paste 后读回逐字一致，LF 规范化后的 SHA-256 匹配 |
| A04 | 空/非文本/长文本/末尾换行/权限拒绝正确区分 | blocked | 需 Windows 剪贴板格式及实际接收证据 |
| A05 | 迟到回包与人工改剪贴板，不贴旧内容 | blocked | 需受控竞争时序与结果 |
| A06 | 失败→成功、成功→失败、快速读，无旧状态混淆 | blocked | 前端状态单测辅助；需桌面观察 |
| A07 | 幂等重试/异参/丢回执/崩溃不重复副作用 | blocked | 持久日志单测辅助；需真实故障每类至少3轮 |
| A08 | 连续操作、超时查询、有界事件等待及阶段一致 | blocked | 需远端阶段/耗时观测 |
| A09 | 1080p及更高分辨率、100/150/200%缩放准确点击 | blocked | 需真实 DPI/像素与命中记录 |
| A10 | 多屏/负原点/裁剪/布局变更，旧映射拒绝 | blocked | 映射代码检查辅助；需实机显示配置 |
| A11 | 移窗/左右双击/拖动/双轴滚动及非法字段 | blocked | schema拒绝测试辅助；需实际命中和释放 |
| A12 | 中文空格路径、72MiB、1025MiB及目录最终校验 | partial | 本轮候选文件夹30.0MiB/5文件完成且已校验，Windows独立核对两个EXE哈希；指定大文件与中文空格路径仍待测 |
| A13 | 冲突/改名/替换竞争/恢复/损坏/取消可恢复 | blocked | 接收器与TLS回归辅助；需 Windows 文件系统故障验证 |
| A14 | 原生选择取消、窗口返回及本机辅助功能 | partial | 文件夹选择后的set_focus ACL已修复并实际发送成功；返回主窗口和MCP授权界面可访问。取消等完整交互仍待测 |
| A15 | 真实MCP客户端调用全部16核心工具，图片可读 | partial（历史fail保留） | 新直连实际完成sessions_list/state、capture、租约、剪贴板、input_paste及ui_tree，图像可读；全部16工具尚未覆盖 |
| A16 | 断线/重连/租约到期/人工接管，旧请求拒绝 | blocked | 同机TLS/FakeDesktop回归辅助；需实际 Windows 输入 |
| A17 | 记事本/WPF UIA、旧节点/歧义/密码/权限边界 | partial | 真实FileMaster受限helper已读到Notepad空值与粘贴结果；Infinity坐标修复后产品链通过。WPF、旧节点/歧义/密码/权限边界仍待验 |
| A18 | 会话/路径越界/链接/权限不足且无泄密 | blocked | 本机授权/路径测试辅助；需 Windows 重解析点及双机权限 |
| A19 | 人与AI/双客户端控制，串行并可接管 | blocked | 租约竞态回归辅助；需真实并发输入 |
| A20 | 原人工远控/剪贴板/文件/目录/MCP关闭回归 | blocked | 原有自动回归辅助；需新候选原生双机运行 |

P0、第一阶段和第二阶段的交付门禁均待完成。仅有一个有效的核心样本，失败率、P50、P95 和旧版对照仍待统计。

## 独立候选构建

`scripts/build-remote-candidate.sh macos|windows /absolute/new-output-directory [/absolute/tauri-config.json]` 构建本机 review candidate，拒绝已有输出目录，不安装、不启动、不覆盖旧正式产物。目录包含桌面应用、配套 filemaster-mcp、接口/传输文档和二进制 SHA256 manifest。macOS 使用 Tauri app/ad-hoc 签名；Windows 为需要已有 WebView2 的便携 EXE。Windows 在 macOS/Linux 构建仍需 `docs/windows-build.md` 所列 cargo-xwin/LLVM/SDK 工具。

运行独立验收实例时必须传入 `scripts/acceptance/tauri-candidate.json` 的绝对路径；其 identifier 为 `com.filemaster.acceptance.candidate`，由 Tauri 分配独立应用数据目录。旧版对照使用 `tauri-baseline.json` 的 `com.filemaster.acceptance.baseline`。仅复制 EXE/app 到另一目录不会隔离数据。额外配置的值与 SHA256 写入构建 manifest。监听端口和接收目录仍须在独立实例的界面中设置；这两个配置文件不建立配对、不授予权限，也不修改日用实例。

粘贴原生阶段计时见 [计时定义](paste-timings.md)，真实 MCP 连续运行工具见 [循环观察规程](../scripts/acceptance/MCP-PASTE-ROUNDS.md)。2026-10-29 后续本机补测：原生单测 11/11（含计时空值边界），Windows release 交叉 check 通过，MCP 客户端与循环脚本 19/19；这些仍不是跨机验收。

候选的构建成功不等于桌面启动、远控权限、LAN、Windows UIA 或任一 A 项通过。最低平台声明沿用 macOS 12+ 控制端、macOS 13+ 被控端、Windows 10/11 x64；新的 Windows 原生操作当前仅交叉编译验证，未扩大支持承诺。
