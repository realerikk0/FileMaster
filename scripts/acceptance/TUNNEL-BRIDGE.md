# 临时跨机验收桥

这是验收工具，不属于 FileMaster 产品。仅当两端不能直连时，由操作者另行启动 Cloudflare quick tunnel 指向 Mac 的 loopback HTTP 端口。桥只转发原始二进制字节；FileMaster 内层 TLS、证书校验和正常配对继续生效。中转结果必须标为 **Cloudflare 中转**，不能算直连 LAN 基线。

固定拓扑：Mac FileMaster 使用 39872，Windows FileMaster 使用 39873；Mac 桥监听 `127.0.0.1:39873` 转到 Windows `127.0.0.1:39873`；Windows 桥监听 `127.0.0.1:39872` 转到 Mac `127.0.0.1:39872`。这样回连使用对方宣告的真实端口。日用 39871 不被使用。HTTP 仅绑定 `127.0.0.1`，端口在私有配置中指定，例如 49870。没有修改防火墙的代码。

## 依赖与启动

Mac 服务端依赖 `ws@8.22.0`，只装在 Git 忽略的独立 prefix：

```sh
npm install --prefix artifacts/acceptance-bridge-deps --no-save --package-lock=false --ignore-scripts --omit=dev --no-audit --no-fund ws@8.22.0
node scripts/acceptance/tunnel-bridge-server.mjs --config /absolute/private/server.json
```

Windows 使用 Node 24 自带 `WebSocket`，无需 npm。两端须一起更新到本文的 v2 池协议，旧桥不兼容；先停止本次验收旧进程并核对新脚本哈希，再启动新两端。把 `tunnel-bridge-client.mjs` 和 `tunnel-bridge-common.mjs` 放在同一目录，以 `node.exe tunnel-bridge-client.mjs --config C:\absolute\private\client.json` 启动。启动参数只有配置路径。服务端不启动公网 tunnel，客户端不重写主机网络设置。启动后，日志应出现两个方向各 4 条 `pool_ready`；这只证明传输通道已就绪，尚未连接任何目标 FileMaster。

配置由操作者生成。令牌为 `crypto.randomBytes(32).toString('hex')` 的 64 位小写 hex；仅存于私有文件，不能写入命令行、URL、聊天或 Git。`expiresAtMs` 是未来的 Unix 毫秒，最多 8 小时，过期会关监听和全部连接。Unix 配置要求当前用户所有、无组/其他权限并拒绝链接；Windows 部署者必须设置仅当前用户可读的保护 DACL，JS 不代替 Windows ACL 验收。

服务端字段（占位符不能直接运行）：

```json
{
  "token": "<64 lowercase hexadecimal characters>",
  "expiresAtMs": 0,
  "httpPort": 49870,
  "wsModulePath": "/absolute/repo/artifacts/acceptance-bridge-deps/node_modules/ws/wrapper.mjs",
  "downloads": [
    {"name":"candidate-windows.zip","path":"/absolute/public/candidate-windows.zip"},
    {"name":"tunnel-bridge-client.mjs","path":"/absolute/repo/scripts/acceptance/tunnel-bridge-client.mjs"},
    {"name":"tunnel-bridge-common.mjs","path":"/absolute/repo/scripts/acceptance/tunnel-bridge-common.mjs"}
  ]
}
```

Windows 客户端只有 `token`、`expiresAtMs`、`baseUrl` 三个字段；`baseUrl` 必须是 `https://<实际名称>.trycloudflare.com` 根 origin，不能带用户名、密码、端口、路径、query 或 fragment。只读下载为 `GET/HEAD /download/<name>`，请求头需 `Authorization: Bearer <token>`。部署者从私有 JSON 读令牌设置请求头，不把令牌打印或拼进命令行。每份待下载的候选包、baseline 包、脚本必须逐项列白名单（最多 16 项），不提供目录浏览、上传、任意路径、任意目标或命令执行接口。

白名单启动时打开并固定普通文件句柄，只读取当时长度；路径被改名或替换不会转读另一文件，大小/mtime变化会拒绝新下载。启动期间不要修改这些公开材料。下载后仍核对预先记录的 SHA256，桥的字节计数不代替文件完整性验证。

## 协议及限制

- WS 请求带两个 subprotocol：固定 `filemaster-test-bridge-v2` 与 `fm-auth.<token>`；服务器只回应固定协议，不回显令牌。路由精确限于 `/control` 和单次 `/pool/<随机UUID>`，拒绝 query、未认证请求和浏览器 Origin。旧 `/stream/…` 与 `/to-mac` 不再接受。
- 只有一个 Windows control。服务器在收到匹配当前代次的 `ready` 后，按方向签发池 ID。每方向最多 4 个槽位，包含待开连接、正在握手、空闲和等待消费确认的槽位；不能靠并行建连超额。Windows 只按这些固定方向的 ID 开认证 WS，不接收自定义 host/port/路径。
- 每个槽位经历 `opening → idle → claimed/closed`，只可使用一次。WS 上匹配 ID/代次/方向的 `park/parked` 握手完成后才可 claim。**空闲池不建立目标 TCP，也不发送 FileMaster 数据。** 本机实际 TCP 到来后，固定源侧发带随机 stream ID 的 `claim`；接收端先检查代次、一次性状态及额度，再连接固定的目标 FileMaster。池监听同步移除并交接给字节桥，随后双方 `ready` 才放行数据。重复 claim、错误方向/代次、空闲池上的应用数据均关闭该连接。
- 补池必须同时满足本地已消费/关闭和 Windows 在 control 上的 `pool_released` 确认；确认可先于跨 WS 的 claim 到达，但不能提前释放槽位。主动关闭通过 control `retire` 通知，确认不全超过 15 秒关闭整个 control。这样控制消息不会越过慢数据通道，造成合法旧槽位仍在时被误判超额。若客户端建连失败并在服务端还未建立该槽 WS 时发送释放确认，服务端直接退休并完成该单槽；这种状态不可能已有合法 claim 在途，迟到 upgrade 会被拒绝。已有服务端 WS 的早到确认仍等待本地 claim/close。重复/未知释放确认不创建任何动作。补池共用一个 250 ms 定时器，不紧密循环重试。
- 每端桥实例的双方向流记录合计最多 32 个；其中等待池或双方 `ready` 的 pending 最多 8 个（含本机等待和对端已认领、尚未就绪的流）。等待池的本机 TCP 保持暂停并有 15 秒期限，满额立即拒绝，不另建临时通道绕过池。另有最多 8 个池槽位；HTTP 总计最多 64 个 socket、2 个下载。单帧 64 KiB，credit 窗口 256 KiB，单流应用队列最多 1 MiB；不启用 WS 压缩。Windows 内置 WS 没有可配置的预解析 `maxPayload`；可信 Mac 发送端固定拆成 64 KiB，公共服务端另以 `ws` 在解析时限制帧/分片/消息。
- 池握手/claim确认/目标连接上限 15 秒；空闲池 120 秒到期并有界补建；流无进展 120 秒关闭。服务端每 15 秒 ping control 和已打开池 WS，control 45 秒无 pong 则关闭全部。TCP EOF 独立于 WS close，等待 credit/写入完成，保留半关闭返回数据。
- control 断开、进程停止或配置过期会取消补池、关闭所有待连接/空闲池、pending TCP 和已分配流；旧代次回调不能给新代次补池。客户端关闭先注册原生 WS 的 close 监听，再发送关闭并统一最多等待 1 秒，避免操作者紧接着停止服务端而打断正常关闭握手。客户端不会自动重建已有 TCP，需要重新启动桥并让 FileMaster 正常重新连接。
- 日志仅固定事件/错误码、随机 pool/stream ID、方向、阶段、耗时和排入转发的字节数；offer、upgrade、释放确认、退休及超时另外记录 `finished/peerReleased/upgradeStarted/hasServerWs` 四个布尔状态，不保存 token、请求头、完整 URL 或流内容。`tcp_accepted/waiting_for_pool/pool_assigned` 从本机接受 TCP 起计；`pool_ready/pool_claimed` 从该端池 WS 包装器创建起计；`target_connect_start/tcp_connected/ready_sent/peer_ready/forwarding_ready` 描述桥内部阶段。池和流的 `durationMs` 均来自 `performance.now()` 单调时钟；UTC `at` 与配置 `expiresAtMs` 使用系统时间。两端计时起点独立，不能直接相减，也不能把这些阶段当成 FileMaster TLS/配对耗时或两机同步证据。下载计数是读取/排入输出量，不能当远端已落盘。
- `SIGINT/SIGTERM` 或配置过期关闭双方。运行完毕还需操作者停止外部 quick tunnel，并保留原始验收证据。没有自动删除测试文件的功能。

## 本地验证及边界

```sh
node --test scripts/acceptance/tunnel-bridge.test.mjs
```

测试在进程内注入临时 loopback echo 目标/端口，避免碰到真实 FileMaster；生产 JSON 和协议不接受这些测试入口。集成依赖未单独安装时会明确 skip，不把 skip 当通过。当前 macOS Node 22.19 内置 WebSocket 已完成双方向各 72 MiB（75,497,472 字节）SHA256 一致、4 流并发、半关闭、认证/路由拒绝、下载限额、单次池 claim、control 断开、配对超时/目标拒连、超大消息/非法 credit、队列和过期关闭回归。池专项覆盖：真实 Native WebSocket 在两次 HTTP upgrade 被拒绝后释放旧槽，服务端补满 8 槽并保持 control，等待超过原释放期限后双向传输成功；8 个就绪槽位下目标连接计数为 0；注入 800 ms 新 WS 握手延迟后，预建池传输不再等待该次握手；两个方向的 claim 分别延迟 700 ms 时，控制信道先到的释放确认不会提前补池；耗尽时 pending 有界；缺失释放确认关闭代次；池过期/停机不连接目标、不持续补建；拒绝 claim 或关闭池后追加非法帧不会因未处理 error 终止进程。上述延迟仅为本地测试注入，不是 Cloudflare 实测值。Windows Node 24 与 Cloudflare 真实链路仍须实机执行；byte echo 本身不能证明 FileMaster TLS/配对或 A12/A13 验收通过。

API依据：[Node 24 内置全局对象](https://github.com/nodejs/node/blob/v24.x/doc/api/globals.md#class-websocket)、[ws 官方 API](https://github.com/websockets/ws/blob/master/doc/ws.md)。
