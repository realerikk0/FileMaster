# FileMaster

面向 macOS 与 Windows 的局域网聊天、文件直传与远程控制工具。左侧选择电脑，右侧发送文字、文件或截图，并查看媒体与传输进度。

## 0.5.1

- 释放控制、按 Esc 或远控画面失焦后，键鼠留在本机，直到主动重新进入控制。Windows 被控端确认安全释放时保留会话并同步协作画面状态。
- 旧协议与 macOS 被控端可继续手动收发文字剪贴板。自动粘贴需要验证远端目标窗口。
- 指定授权接收目录时，按实际暂存位置所在磁盘检查剩余空间。
- Mac 和 Windows 的发布版本共用打包入口，应用内显示构建号，发布目录提供主程序与本机 MCP 适配器、构建清单及 SHA-256 校验。

## 0.5.0

- 多行文字仅点击发送，草稿与消息按设备持久保存，单条最多 64 KiB。
- 文件／文件夹拖入或选择后通过前置检查即传输；保留 SHA-256、8 MiB 分块、暂停、取消和断点续传。
- 图片预览、音视频内嵌播放，编解码不支持时可用系统应用打开。
- 框选截图后预览确认发送；Mac 使用系统截图，Windows 使用冻结屏幕选区。
- 新设备用对方生成的六位临时验证码完成双向配对，后续按固定证书身份授权。旧连接缓存与任务身份在升级时一次性保留聊天和文件授权；远控须完成验证码验证。
- 移除接收开关；未授权设备不能发消息、文件或访问旧传输。解除配对保留历史与文件并停止目标设备通信。
- 配对后可从聊天工具栏直接发起远控；对方仍须允许远控并满足系统权限。保留最多四人协作、独立控制窗口和可随时断开的浮窗，不再使用远控密码。
- 左下角本机菜单集中展示版本、IP、接收位置、配对、设置、历史与帮助；点击会话顶部设备名展开详情。

双方最低需要 0.5.0，建议升级到 0.5.1。文件协议的分块和持久化格式保持 v2，已有身份、文件与续传记录保留。新安装远控默认关闭，升级保持原有开关。更换证书后需重新配对。

使用方法见 [使用指南](docs/user-guide.md)，内置离线帮助直接加载同一文件。协议见 [协议说明](docs/protocol.md)，本次验证范围见 [0.5.0 验证记录](docs/validation-0.5.0.md)。历史 Word 说明与已发布的 0.4.0 安装包不代表新版功能或新版发布验收。

本机 MCP 适配器通过 stdio 接入 FileMaster。桌面设置中可为已有远控会话授权。工具、平台能力与使用方法见 [MCP 接口](docs/remote-mcp-api.md)，双机测试工具见 [验收准备](docs/remote-mcp-acceptance.md)。

发布结果默认保存在 `artifacts/releases/`。旧版产物的构建来源和验收范围见 [0.5.0 打包记录](docs/release-0.5.0.md)。

接收文件仍保存到设置位置的任务目录；关闭主窗口隐藏到托盘／菜单栏。已有任务断线自动等待，重启后手动继续；新发送离线失败不自动排队。历史清除只隐藏记录，不删除文件或协议回执。

## 开发与构建

需要 Node.js 22.19+、Rust 1.93.0，以及对应系统的 Tauri 原生构建依赖。macOS 需要 Xcode Command Line Tools；Windows 需要 Visual Studio C++ Build Tools 和 WebView2。

```sh
npm ci
npm run tauri -- dev
```

浏览器预览：`npm run dev`。浏览器模式明确禁用原生传输、远控和文件访问，没有模拟连接或传输数据。

```sh
# 前端检查
npm test
npm run build

# 内核与真实 HTTPS 集成测试
cargo test --manifest-path src-tauri/Cargo.toml --no-default-features

# 原生应用检查
cargo check --manifest-path src-tauri/Cargo.toml

# macOS Universal DMG（Intel + Apple Silicon，在 Mac 构建）
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npm run package:release -- macos

# Windows x64 安装版和便携目录（在 Windows 构建）
rustup target add x86_64-pc-windows-msvc
npm run package:release -- windows
```

完整发布构建需要 7-Zip（`7zz` 或 `7z`）核对包内文件，Mac 可用 `brew install sevenzip`。每份发布目录按版本、平台和 Git 提交命名，附 `build-manifest.json` 和 `SHA256SUMS`。Windows 安装包内含离线 WebView2 安装器。CI 与本地共用 `package:release`，Windows 交叉构建见 [Windows 构建说明](docs/windows-build.md)。

若 Xcode 27 的链接器导致 `mis-aligned LINKEDIT string pool` 或宏依赖 `E0463`，可安装 `brew install lld` 后，仅对此次构建使用仓库的链接器适配脚本（使用本机原生 Rust 工具链）：

```sh
PATH="$(brew --prefix lld)/bin:$PATH" \
CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$PWD/scripts/macos-clang-lld.sh" \
CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER="$PWD/scripts/macos-clang-lld.sh" \
npm run package:release -- macos
```

自行构建的安装包签名状态取决于构建配置。面向用户分发时应按平台要求签名及公证。本次代码验证边界见 [0.5.0 验证记录](docs/validation-0.5.0.md)，历史发行证据见 [0.4.0 验证记录](docs/validation-0.4.0.md)。

## 平台与边界

- macOS 12+（Intel、Apple Silicon），Windows 10/11 x64；Mac 被控要求 macOS 13+。
- 手动 IPv4／端口直连，不含自动发现、NAT穿透、中继、自动更新或移动客户端。
- 只传普通文件与目录；链接和特殊文件在预检阶段拒绝。每批最多100,000条目，清单最大8 MiB；普通大文件不限于4 GiB。
- 媒体播放受系统编解码支持影响，文件本身仍能完整传输。截图只访问当前普通桌面。
- 远控不提供系统登录、锁屏操作、UAC或管理员桌面、声音或独立用户桌面。
- 公网 IP 查询默认关闭。开启设置中的「显示公网出口 IP」后，FileMaster 向 ipify 查询 HTTPS 出口地址。局域网和 VPN 直连可独立使用。

诊断节点可用 `cargo run --manifest-path src-tauri/Cargo.toml --no-default-features --example filemaster-node -- --state /tmp/filemaster-test-peer --port 39872 --name TestPeer` 启动；必须使用独立数据目录。新增配对功能通过桌面本机菜单使用，协议测试直接调用服务API。
