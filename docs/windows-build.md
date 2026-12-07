# Windows 10/11 x64 构建

FileMaster 使用 MSVC 目标 `x86_64-pc-windows-msvc`。NSIS 安装包含主程序、MCP 适配器和 WebView2 离线安装器。便携版含两份程序，依赖系统已安装的 WebView2 Runtime。

## 在 Windows 本机或 CI 构建

安装 Node.js LTS、Rust 1.93.0、7-Zip、Visual Studio C++ Build Tools 和 Windows SDK，然后从仓库根目录执行。

```powershell
npm ci
rustup target add x86_64-pc-windows-msvc
npm run package:release -- windows
```

发布目录为 `artifacts/releases/FileMaster_<版本>_x86_64-pc-windows-msvc_<构建号>/`，包含安装包、`portable/`、`build-manifest.json` 及 `SHA256SUMS`。打包流程从安装包中提取主程序和 MCP 适配器，将哈希与便携程序逐一核对，并检查离线 WebView2 安装器是否齐全。需要时用 `npm run package:release -- windows --portable-only` 只构建便携版。

## 在 macOS 交叉构建

使用原生 Rust 工具链和 cargo-xwin。Apple Silicon 构建机应优先使用 ARM Rust。安装后从仓库根目录执行。

```bash
brew install llvm lld nsis sevenzip
cargo install --locked cargo-xwin --version 0.23.1
rustup target add x86_64-pc-windows-msvc
export PATH="$(brew --prefix llvm)/bin:$(brew --prefix lld)/bin:$PATH"
./scripts/build-windows-cross.sh
```

此脚本调用相同的发布入口。传入 `--portable` 时只生成便携目录。可通过 `CARGO_TARGET_DIR` 与 `XWIN_CACHE_DIR` 覆盖中间产物和 SDK 缓存位置。遇到 WebView2 下载失败，可保留构建缓存并重跑完整的发布命令。

## 使用便携版

运行 `portable/FileMaster.exe`。MCP 客户端需要同目录里的 `filemaster-mcp.exe`。Windows 11 通常自带 WebView2。Windows 10 上缺少运行时时，可以使用完整离线安装包，或安装官方 Evergreen Runtime。 [微软 WebView2 分发说明](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)

如需创建当前用户的桌面快捷方式，可运行 `portable/install-windows-portable.cmd`。保留上一级的 `build-manifest.json`，脚本会校验两份程序。目标路径存在哈希不同的程序时，脚本会保留现有文件并停止，升级已有安装请使用同版 NSIS 安装器。

便携版和安装版共用当前用户的应用数据。切换前从托盘退出已运行的版本。移动便携程序后，如有需要，应重新设置开机启动。

## Windows 实机验收

- 在 Windows 10 和 Windows 11 上启动安装版与便携版，检查托盘、退出、开机启动及普通用户权限。另在没有 WebView2 的离线环境核对安装。
- 用验证码配对 Mac 与 Windows，双向传输中文目录、emoji 文件名、空文件、空目录和大文件。核对数据完整性、断点恢复，以及外置盘空间预检。
- Windows 被控时，复测释放和重新接管远控、多个控制端的键鼠状态，以及安全释放后保持会话。
- 从两种分发方式启动配套 MCP 适配器，并验证人工剪贴板和需要确认目标的粘贴。

发布清单记录实际构建与校验结果。Windows 桌面验收需要在目标环境单独执行。
