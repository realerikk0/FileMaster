# FileMaster 本机 MCP 接口

该适配器使用官方 Rust SDK `rmcp = 3.8.0`（Rust 最低 1.88；项目仍使用 1.93）。它通过 stdio 提供 MCP，经当前用户专属本机 IPC 调用正在运行的 FileMaster，再复用已有设备认证、远控会话及二进制文件通道。没有 HTTP 监听器。MCP 本身不能配对设备、创建无人值守权限、提升权限或开始新的远控会话。

协议按客户端与 SDK 协商，当前实现明确支持 `2025-06-18`、`2025-11-25`。后者是本次校验基线，不宣称为所有客户端的“最新版本”。协议依据：[Tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)、[Transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)；SDK：[官方仓库](https://github.com/modelcontextprotocol/rust-sdk)、[3.8.0 API](https://docs.rs/rmcp/3.8.0/rmcp/)。

## 构建、授权与启动

```sh
cargo build --manifest-path src-tauri/Cargo.toml --locked --release --no-default-features --bin filemaster-mcp
```

Windows 在相同命令末尾加 `--target x86_64-pc-windows-msvc`，生成 `filemaster-mcp.exe`。独立 Cargo 构建默认可能依赖 VC++ Runtime；需要便携分发时使用 `scripts/build-remote-candidate.sh`，让两个二进制共用 Tauri 的 Windows 静态 CRT 构建设置。这只是适配器；仍须运行含自动化操作服务的 FileMaster 桌面程序，并在远端运行支持相关能力的版本。仅构建适配器不会给旧版远端增加 UIA 或确认回执。

在 FileMaster 桌面授权界面显式选定现有会话、允许工具和本机源目录。授权最长 24 小时，应用重启后不恢复授权。文件任务默认归创建它的客户端主体所有；新客户端不会因为获准同一设备就获得旧任务的查询、取消或续传权限。桌面生成仅当前用户可读的 `client-<id>.json`；配置包含随机令牌，不能贴入聊天或提交 Git。

`mcp_grant` 是本机 FileMaster 主窗口响应用户授权操作的桌面命令，不是这 20 个 MCP 工具之一；MCP 客户端不能调用它、自己签发授权或添加历史任务继承范围。

客户端配置示例（路径替换为实际构建产物与桌面返回路径）：

```json
{
  "mcpServers": {
    "filemaster": {
      "command": "/absolute/path/filemaster-mcp",
      "args": ["--config", "/absolute/path/client-<id>.json"]
    }
  }
}
```

Windows 使用可执行文件和配置的绝对 Windows 路径。不要把令牌放在参数或环境变量中；启动仅需要配置路径。标准输出只传 MCP 消息；启动失败写标准错误。

macOS/Linux 使用 `0700` 目录和 `0600` Unix socket/config，并检查 IPC 对端 UID。Windows 使用拒绝远程客户端的命名管道，保护 DACL 仅授予当前进程用户 SID；客户端配置和运行目录也使用同一保护 DACL。桌面授权和撤销接口不向 IPC 暴露。每次调用重新检查令牌、有效期、工具及会话范围，拒绝通配会话授权。连接 MCP 不自动继承其他客户端的授权。

Unix 运行目录较长、超过系统 Unix socket 路径字节限制时，仅 socket 改放在解析后的系统 `/tmp` 下新建的随机 `0700` 目录；客户端配置仍保留在原运行目录。socket 仍为 `0600`，同用户对端检查和令牌授权不变。服务句柄释放及启动失败时，仅在保存的文件身份仍匹配时尽力清理本实例创建的 socket 与空临时目录；身份不匹配或删除失败则保留。创建不覆盖已有 socket，清理不递归删除目录。身份检查与删除并非原子操作，不承诺抵御同 UID 进程的恶意并发替换。

重连或重启后如需接管原 `transferId`，须在新桌面授权中明确选择历史任务。桌面先核对这些任务属于所选会话的对端，再记录 `ClientGrant.transferIds`（默认空，最多 1,000 个合法 UUID）。授权不会通过 MCP 工具参数扩大；查询、取消和续传均由核心服务验证任务所有者或这份显式继承清单，续传还会重新检查源目录、远端目标目录、设备身份与清单摘要。

撤销后新调用返回 `permission_denied`。已开始的输入还由操作服务撤销控制租约并终止后续注入；读操作返回的旧观察不代表撤销后的新状态。配置文件在撤销后仍可能存在，但令牌已失效；请按桌面授予的新路径重新配置。

## 工具与参数

`filemaster-mcp --print-tools` 输出全部 20 个工具的机器可读 `inputSchema`、`outputSchema` 和 annotations。此输出与执行前校验使用同一 `schema.rs` 定义。也可使用真实客户端的 `tools/list` 获取。

所有有副作用的请求必需 `requestId`。除会话列表外，所有调用明确给出 `sessionId` 和 `sessionGeneration`；它们与 MCP JSON-RPC `id` / 传输会话不同。输入请求还要求 `controlLeaseId`、`expectedWindowId`、`expectedFocusVersion`。`timeoutMs` 为 100–30,000 ms。

| 工具 | 专有参数／边界 |
|---|---|
| `filemaster_sessions_list` | 可选 `deviceId`；只列当前授权范围内已存在会话 |
| `filemaster_session_state` | 获取真实连接、焦点、输入及显示信息 |
| `filemaster_control_acquire` | 可选 `leaseMs`，1–30 秒；默认 15 秒 |
| `filemaster_control_release` | `controlLeaseId`；释放输入控制，不断开远控会话 |
| `filemaster_screen_capture` | `displayId`，可选 `region:{x,y,width,height}`、`maxWidth/maxHeight`；标准图片内容及结构化映射 |
| `filemaster_input_key` | `keys` 数组，1–8 个明确远端键名；按序按下、逆序释放 |
| `filemaster_input_pointer` | `frameId/layoutVersion/displayId` 和下述严格动作分支 |
| `filemaster_clipboard_read` | 可选 `maxCharacters`，1–65,536；返回本次文本和版本 |
| `filemaster_clipboard_write` | `text`、可选 `expectedClipboardRevision`；不粘贴 |
| `filemaster_input_paste` | `text` 或 `clipboardRevision` 二选一；`multilinePolicy:reject\|allow` 必填 |
| `filemaster_file_transfer_start` | `paths:string[]`、可选 `targetDirectory/conflictPolicy/expectedPreviousHashes`；默认冲突报错，`strictResume` 若传入只能为 `true` |
| `filemaster_file_transfer_status` | `transferId`；可选 `offset/limit` 分页 |
| `filemaster_file_transfer_resume` | `transferId/manifestDigest`；使用当前代次和新请求键 |
| `filemaster_file_transfer_cancel` | `transferId`；已完成时不能伪称取消 |
| `filemaster_operation_get` | `operationId` 或 `requestId` 二选一，只查不执行 |
| `filemaster_events_poll` | `afterRevision`，可选 `waitMs`（0–5,000）、`limit`（1–100） |
| `filemaster_windows_list` | 同用户桌面窗口，不跨安全桌面 |
| `filemaster_window_focus` | `windowId/controlLeaseId`；系统拒绝聚焦时如实返回 |
| `filemaster_ui_tree` | `windowId`，可选 `maxDepth`（1–16）、`maxNodes`（1–2,000）、`maxTextLength`（1–65,536） |
| `filemaster_ui_action` | `treeRevision/nodeId`，`action:invoke` 或 `action:set_value,value`；不接受混字段 |

精确键名以 schema 为准。`Win` 明确表示远端 Windows 键，`Ctrl` 表示远端 Control；MCP 不接受含义不明确的 bare `Cmd`、`Meta`、`Command` 别名。原人工通道的物理键映射另见界面说明。组合键注入成功不表示应用已完成业务。

`ui_tree` 保留隐藏节点；提供程序返回非有限矩形坐标时，该节点的 `bounds` 为 `null`，其余语义属性仍保留。`ui_action` 拒绝当前节点或树快照缺少有效矩形的操作，不把不可用坐标当作零。

`input_pointer` 使用返回截图中的像素，原点为该截图左上角，不能传本机 CSS 像素或 macOS 点。各分支禁止混入其他动作字段：

```json
{"action":"click","x":120,"y":80,"button":"left","clickCount":1}
{"action":"drag","from":{"x":120,"y":80},"to":{"x":240,"y":80},"button":"left","durationMs":500}
{"action":"scroll","x":120,"y":80,"axis":"vertical","delta":3,"unit":"wheel_tick"}
```

完整请求还须前述公共参数及截图版本。坐标范围 0–131,072，点击次数 1–2，拖动 50–5,000 ms、可选路径最多 64 点。滚动正数向右／下，负数向左／上；最多 ±100 wheel ticks 或 ±4,000 pixel，1 tick 对应 120 Windows wheel units，pixel 用 40 px/tick 换算。实际映射和窗口／帧新鲜度仍由远端检查；schema 上限不是保证存在那么大的显示器。

输入原始文本上限为 64 KiB UTF-8，换行规范化不会放宽该上限，JSON 不进行 shell 或 HTML 解释。协议以 LF 表示换行，Windows 剪贴板采用 CRLF；远端返回接收内容标识。`input_paste` 不隐式追加 Enter，但多行文本本身可能触发终端执行；拒绝策略和焦点前置条件不能省略。

当前 `multilinePolicy:reject` 对终端和未知目标拒绝多行或尾随换行；已识别的 Notepad 与隔离测试编辑器允许多行。因此记事本演示使用 `reject`，并继续要求空编辑区、稳定焦点和内容读回。

## 结果、错误及图片

`structuredContent` 使用统一操作 envelope，字段至少包括 `operationId/requestId/sessionId/sessionGeneration/status/completedStage/verification/stateRevision/observedAt/result/error/retryPolicy`。`stateRevision` 与时间属于真实服务观察，不以本机按钮点击推测远端效果。

```json
{
  "operationId":"<operation>", "requestId":"<idempotency-key>",
  "sessionId":"<remote-session>", "sessionGeneration":"<generation>",
  "status":"succeeded", "completedStage":"os_applied",
  "verification":"unverified", "stateRevision":42, "observedAt":1790000000000,
  "result":{"injectedEvents":4}, "error":null,
  "retryPolicy":"safe_same_request"
}
```

上例仅表示注入完成；应用内容读回一致后才能标记 `postcondition_verified`。预校验尚未进入操作服务时，`operationId/completedStage` 可以为 null。有副作用的远端请求未取得有效回执时保留 `requestId`，返回 `status:unknown`、`error.code:result_unknown`、`retryPolicy:query_first`，不重发动作；没有查询标识的内部写操作要求 `manual_action`。只读远端请求的传输失败返回 `failed/transport_failed`、`completedStage:null`、`new_observation_required`，允许恢复连接后重新观察，不要求查询不存在的请求 ID。查询旧操作失败也不改变被查询操作的状态。

控制端 UI 与 MCP 共用当前远控会话的 HTTP client，复用建立会话时的认证连接池；每次仍核对配对授权、会话及代次，禁用 reqwest 请求重试策略，不重放已发送的副作用操作。底层在陈旧连接上尚未开始写请求时仍可能重新取得连接，这不等于重放已发送请求。不同设备或新会话不继承连接池。连接预算仍为 5 秒，单次操作总请求预算为 `timeoutMs + 2 秒`；服务端空闲连接可能在 10 秒后关闭，失效连接仍需重新握手，因此复用不是网络可达或时延保证。

远端传输失败的 `error.transportKind` 只返回固定分类：`connect_timeout`、`request_timeout`、`connect_failed`、`response_interrupted`、`transport_failed`、`http_status`、`response_too_large`、`invalid_receipt`、`receipt_session_mismatch`。收到非成功 HTTP 状态时可附 `httpStatus`。不返回底层 URL、请求头、凭据、响应正文或原始异常字符串；分类指出未取得有效回执的边界，不能证明副作用未发生。

未知工具／错误协议消息按 JSON-RPC 错误处理。已知工具的参数、权限、执行失败使用 `isError:true` 和结构化错误；`unknown` 也带 `isError:true` 以避免客户端误当成功，但仍可通过操作查询继续观察。`running` 不带执行失败标志，必须读取后续结果；主动取消成功返回 `cancelled` 且没有结构化错误时，也不伪报工具执行失败。超时不证明没有执行，持久化与注入间崩溃不承诺“恰好一次”。

截图返回标准 `image` 内容块，元数据留在 `structuredContent.result`，图片 base64 不在结构化字段重复。仅返回远端磁盘路径不算成功提供图片。适配器不在日志保存截图、文本或令牌。

## 验证范围

本模块测试覆盖真实子进程 stdio 的 initialize/tools/list/tools/call、schema 混字段与边界、token/session授权、撤销、配置文件权限、标准 image 内容。测试使用明示的 fake dispatcher，仅证明 MCP 与本机 IPC 行为；不计入 Windows 输入、UIA、真实文件传输或跨机 A01–A20 验收。实机结果仍记录在 `remote-mcp-acceptance.md` 和对应证据目录。

## 可复跑的真实客户端与三条演示

`scripts/mcp-client.mjs` 使用 Node 标准库启动实际适配器，通过 stdin/stdout 执行 MCP 协商及工具调用。默认只列出获准会话：

```sh
node scripts/mcp-client.mjs --binary /absolute/path/filemaster-mcp --config /absolute/path/client-<id>.json
node scripts/mcp-client.mjs --binary /absolute/path/filemaster-mcp --config /absolute/path/client-<id>.json --list-tools
```

单次调用使用 JSON 请求文件，例如 `{"tool":"filemaster_session_state","arguments":{"sessionId":"<id>","sessionGeneration":"<generation>"}}`，通过 `--request-file /absolute/path/request.json` 传入。不会选择最近设备。截图仅在指定 `--output` 时写入新证据目录；否则输出明确标记图片省略，不能把摘要当作已查看截图。

三条演示均要求先在 FileMaster 中建立并授权目标会话，在独立 Windows 测试机上准备指定窗口。`scenario.json` 用真实会话列表的 `id/session_generation` 和状态中 `foreground.foregroundWindow.windowId` 填写，不能复制下述占位符运行：

```json
{
  "sessionId":"<existing authorized session>",
  "sessionGeneration":"<current generation>",
  "expectedWindowId":"<observed test window>",
  "timeoutMs":120000
}
```

统一命令：

```sh
node scripts/mcp-client.mjs --binary /absolute/path/filemaster-mcp --config /absolute/path/client-<id>.json --scenario paste --scenario-config /absolute/path/scenario.json --output /absolute/path/new-paste-evidence
```

- `--scenario paste`：手动将空白记事本编辑区置于前台。脚本核对真实可执行文件为 Notepad、显式窗口 ID、空编辑区及 UIA 唯一性，再申请 30 秒租约，发送含中文、emoji、引号、反斜杠、空行的测试文本；要求原生粘贴回执为应用内容已验证，并再次取得 UIA 树核对同一运行期编辑控件和精确内容。不会清空已有文字。必要时在配置中加 `editorAutomationId` 明确选择唯一编辑器。
- `--scenario file`：配置增加 `filePath`（绝对本机常规文件路径）及可选 `targetDirectory`（明确获准的远端路径）；`expectedWindowId` 不使用。脚本独立流式计算源 SHA256，启动默认报错冲突策略的传输，查询到接收端收据，核对收据属于同一 `transferId/manifestDigest`，再核对字节数、双方 SHA256 和真实远端绝对路径。可用于 72 MiB 或超过 1 GiB 的测试文件，不把文件内容编码进 MCP。
- `--scenario uia`：先在独立 Windows 机运行 `scripts/acceptance/Start-TestWindow.ps1` 并将该测试窗口置前。脚本要求真实 UIA 树中唯一 `fixture.window`，用 `fixture.editor` 设置测试文字并读回，再 Invoke 唯一 `fixture.increment`。Invoke 回执本身不会算业务验证；脚本重新读树，只有计数恰好增加一才通过。

演示结束会释放自己的控制租约。目标不符、歧义、旧代次、未知结果、UIA 不支持、内容不一致、文件校验缺失或释放未确认均以失败退出（exit code 2），不会伪造 pass，也不重发副作用操作。若传输或操作仍在运行，输出保留 ID，后续应查询，不能重新 start。`--output` 必须指向尚不存在的目录；其中保留实际工具请求、回执和观测时间，因此验收只使用测试文字与测试文件。

每条成功只证明该次指定演示的断言，不能替代完整 A01–A20、30 轮统计、故障注入和真实旧版基线。当前未执行 Windows 演示，不能从脚本存在或拒绝策略单测推断跨机成功。
