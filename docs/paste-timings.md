# Windows 粘贴阶段计时

Windows 原生 `input_paste` 回执的 `result.timings` 记录同一 `std::time::Instant` 时钟下的阶段区间。`origin: native_input_paste_start` 是进入原生粘贴流程的时刻；`startMs`、`endMs` 是相对该起点的毫秒数，`durationMs` 是该阶段自身耗时。字段可有小数，不是 UTC 时间戳，也不包含网络往返。

| 字段 | 起点与终点 |
| --- | --- |
| `clipboardMode` | `write_and_readback` 表示本次提供了文本；`existing_revision_readback` 表示使用指定剪贴板版本。 |
| `clipboardConfirmation` | 从实际写入并读回剪贴板开始，到内容／版本确认完成；版本模式从最终的剪贴板读取开始，到版本和内容比较完成。最初为解析输入而进行的读取、焦点预读不包含在内。 |
| `osInjection` | 从实际调用 `SendInput` 批次前开始，到全部批次输入已被接受、已跟踪的 key-up 清理返回成功。包含必要清理，不包含输入前置检查；不代表目标应用已处理按键。 |
| `postconditionReadback` | 从注入后内容验证循环开始，到同一空白编辑控件的规范化内容读回与载荷完全一致。包含该循环中的焦点复核、读回尝试和有界等待。 |

每个阶段是 `{startMs, endMs, durationMs}` 或 `null`。只有该阶段完成且可确认时才提供区间：未进入、前置条件不满足、部分注入、释放失败、未取得匹配读回等情形保留 `null`，不能解释为零耗时。已完成的前段不会因后段失败而被改写。原生调度前就被拒绝的请求可能完全没有 `timings`。

`clock` 固定为 `monotonic`，`unit` 固定为 `ms`。阶段区间不覆盖全部原生流程，也不应相加冒充端到端耗时。原回执的 `status`、`completedStage`、`verification` 和内容证据仍决定成功或不确定状态。控制端应单独测量自己的单调总时延与每次工具往返；不得用这里的相对时间减去另一台机器的时钟，或把整个 RTT 填入一个原生阶段。

这些字段只提供实际运行时的测量能力；编译与单测通过不是 Windows 实测数据。
