# 已校验文件传输

本次新增 `verified-transfer-v1` 能力和 `/v2/transfers/verified` 创建入口，继续使用现有双向 TLS 身份、配对授权和 8 MiB 二进制分块。旧端缺少该入口时自动化传输返回 `unsupported`，不会退回不能提供收据的旧协议。原有人工作业仍使用原创建接口。

## 完成边界与查询

- 发送进度到 100% 只表示分块发送完成。
- 接收端检查分块及整文件哈希，以无覆盖重命名发布，再重新打开最终文件读取 SHA256；全部文件通过后才持久化 `Completed` 和 `remote_receipt`。
- 收据包含 transferId、manifestDigest、真实目标目录、逐文件绝对路径、字节数、源／目标 SHA256、比对结果和毫秒时间戳。它是该时间的观测，不保证文件之后不被其他程序修改。
- 文件夹保留目录清单；任一文件发布／校验失败会保留任务、已发布文件 ID、实际路径及失败原因，整个任务不会标为完成。
- `Receiver::status` 不修复、截断、重命名或删除文件，也不改写数据库。显式 `resume` 才验证断点；旧人工作业的修复通过独立 `reconcile` 请求执行。
- `remote_partial_directory` 由接收端观察并返回。没有残留文件时为 `null`；取消后的部分文件或替换备份保留在该目录。控制端不拼接另一种操作系统的路径。
- `Service::automation_transfer_refresh` 读取远端状态并更新本地终态缓存，可恢复接收端已完成但 ACK 丢失的情况，不触发远端修复。

## 路径与冲突

默认写入设置中的接收目录下独立 UUID 目录。指定 `targetDirectory` 必须为存在的绝对目录：在配置接收目录以内，或被接收端本机显式授权给该设备。额外目录授权的本机 API 为：

```rust
receiver.authorize_target_root(peer_id, absolute_path, allow_replace)?;
receiver.target_root_grants(peer_id)?;
receiver.revoke_target_root(peer_id, exact_returned_root_key)?;
```

网络端不能调用这些授权 API。分块、续传及完成时重新检查额外目录授权；打开远端所在目录也检查当前授权。

| conflictPolicy | 行为 |
|---|---|
| `error` | 已有同名文件即停止，不覆盖 |
| `rename` | 持久记录可用的新名称，避开现有文件和本批其他目标，收据返回真实名称；发布时再次用无覆盖原语防止并发冲突 |
| `replace` | 必须有本机显式替换授权，且每个已存在文件提供 `expectedPreviousHashes[relativePath]`；发布前检查旧哈希和文件身份，将旧文件移到独立备份后复核，再无覆盖发布新文件 |

替换备份以 `<fileId>.previous` 保留，便于异常恢复。若并发写入导致不能还原旧名称，错误会给出备份位置，不能把这种情况标为成功。备份不会自动删除。

本机来源由客户端明确授权根限制；链接、目录联接、重解析点、特殊文件及越界路径被拒绝。Unix 写入／创建／发布使用打开的目录句柄和 `openat`／`mkdirat`／无覆盖 `renameat`；Windows 持有不允许删除共享的祖先目录句柄。最终文件按句柄身份复核；父目录被替换时不会将写入重定向到替换目录。Windows 实机行为仍需独立测试机验证。

## 续传与取消

自动化任务强制 `strictResume=true`，遇到断线不会自动跨连接续传。新会话以新的 requestId、原 transferId 和 manifestDigest 发起 resume；调用层再次检查会话、设备身份、客户端授权、来源根与目标根。

续传先读取远端状态。已有完成收据直接返回，不要求原文件仍在本机；未完成任务重新验证源清单和已确认分块。损坏、缺失或超长断点会停止，不静默丢弃检查点或截断文件。取消保留部分文件和备份；已经完成的任务仍返回完成，不伪称取消。

入队前及后台每块读取、发送和完成前检查客户端／会话授权。已发出的请求可能在撤权前已被远端接收，撤权不声称能回滚既有文件或已完成发布。

## Rust 接入

统一 MCP 操作日志在调用层处理 sessionId、sessionGeneration、requestId 和幂等性，传输层提供：

- `automation_transfer_start_checked(device_id, paths, allowed_source_roots, options, authorization_check)`
- `automation_transfer_status(device_id, transfer_id)`：本地缓存快照。
- `automation_transfer_refresh(device_id, transfer_id).await`：远端只读查询并恢复本地收据。
- `automation_transfer_resume_checked(device_id, transfer_id, manifest_digest, allowed_source_roots, authorization_check)`
- `automation_transfer_cancel(device_id, transfer_id).await`

`authorization_check` 应捕获 `Weak<Service>`，避免引用环。收据中的远端路径不传给本机 `open_receive_dir`；远端打开目录使用 `receiver::verified_directory(store, transfer_id, peer_id)` 解析收据，再以单独参数启动平台文件管理器。

清单仍有 8 MiB／100,000 项上限。包含路径、检查点及收据的完整内部响应上限为 64 MiB，接收前保守估算超过范围会要求拆批；MCP 显示的逐文件结果另行分页。上述限制不是实测吞吐或时延承诺。

## 自动验证与待验收

覆盖最终文件重读收据、状态查询无磁盘副作用、坏断点保留、改名／替换冲突、授权撤销、取消残留、源权限、准备期间撤权、旧人工作业恢复，以及父目录替换／FIFO／无覆盖原语。TLS 集成测试运行在同机独立服务实例，不能替代 Windows 11、真实 LAN、72 MiB／超过 1 GiB 实机流程或 P95 基线验收。
