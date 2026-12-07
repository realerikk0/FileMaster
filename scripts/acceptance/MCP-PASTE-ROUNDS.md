# 真实 MCP 记事本循环观察

`run-paste-rounds.mjs` 复用一个 `StdioClient` 子进程和一次 initialize，默认运行 30 轮。它只使用桌面 UI 已明确授权的现有会话，不配对、不连接远端、不修改授权数据库。必须在独立 Windows 测试桌面准备空白真实 Notepad，并从当前会话及前台状态取得真实标识。

```json
{
  "sessionId": "<actual authorized session>",
  "sessionGeneration": "<actual current generation>",
  "expectedWindowId": "<observed Notepad window>",
  "expectedPeerDeviceId": "<observed Windows device ID>",
  "expectedPeerName": "<observed Windows device name>",
  "timeoutMs": 120000
}
```

`editorAutomationId` 可选，用于明确选择唯一编辑控件。设备 ID/名称两项可选；填入后会逐次检查，名称不能替代单独收集的机器身份和程序 SHA256。

```sh
node scripts/acceptance/run-paste-rounds.mjs \
  --binary /absolute/path/filemaster-mcp \
  --config /absolute/path/client-id.json \
  --scenario-config /absolute/path/target.json \
  --output /absolute/path/new-rounds-directory \
  --rounds 30 --allow-owned-text-cleanup
```

默认载荷取自 `make-test-files.mjs` 的“复杂文本 LF.txt”，与 `prepare.mjs` 的 `filemaster-public-test-data-v1-complex-lf` 一致。可用 `--payload-file` 指定不超过 64 KiB 的绝对路径 UTF-8 常规文件；记录源字节和 LF 规范化文本的 SHA256。基线与候选必须使用同一内容和边界。`--rounds 1` 可单次观察，不需要清理开关。

每轮都检查当前会话代次、明确窗口、Notepad 可执行文件、唯一编辑器、运行期身份及实际文本。第一轮不清空任何内容。后续轮次仅在窗口、控件 runtimeId 和内容仍精确等于上一轮的测试文字时，用定向 UIA `set_value` 清空，然后再取新树验证空白。必须具备可写 ValuePattern；TextPattern-only、歧义、文本改变、身份变化、未知结果或失败均停止，不回退到宽泛的键盘清空。最后一轮保留测试文本，便于现场核对。

输出目录必须不存在。`run.json` 保存目标、载荷哈希和测量定义；`events.jsonl` 在每次发请求前同步记录意图、返回后同步记录原始回执；每轮立即写入独立 `round-NNNN.json`，最后写 `summary.json`。发生丢回执时保留原 requestId，查询不重放。证据包括测试文本和实际 UIA 树，仅在独立测试窗口使用；客户端令牌内容不会写入记录。

核心计时使用控制端 `performance.now()`：空白目标与当前焦点检查完成后、发送粘贴请求前开始，在同一编辑器的新 UIA 内容逐字核验通过时结束，先于控制租约释放。初始化、准备、上一轮文字清理、释放租约分别记录。每工具往返均保留；核心间的证据落盘开销包含在总时延中，不能通过包装批量操作隐藏调用次数。

`visibleChange` 明确表示“控制端观察到新 UIA 内容核验完成”的耗时，不是第一帧像素变化时刻。`ack` 和 `osInjection` 没有独立控制端阶段观测，固定为 null 并注明原因；原生 `result.timings` 原样保存在回执里，不自动混入控制端统计。准备失败时核心 total 也为 null，另保留整个尝试耗时。失败、unknown 和释放未确认都保留并停止后续轮次；不自动重试动作。

此输出是原始观察资料，不直接替代 `evidence.mjs` 的环境声明、样本审核或门禁报告。30 轮完成仅说明这批 paste/readback 断言通过，缺失的阶段、旧版对照、故障注入与 A01–A20 仍需分别验收。退出码 0 代表指定轮数全部通过，2 代表失败、不确定或输入错误。

单测使用明示的 `test_double`，不构成真实 Windows/MCP 跨机证据：

```sh
node --test scripts/acceptance/run-paste-rounds.test.mjs
```
