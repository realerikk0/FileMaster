import { ArrowRight, Check, FolderOpen, X } from "lucide-react";
import { formatBytes } from "./format";
import type { ReceiveInbox } from "./receiveInbox";
import type { ReceiveCompleted } from "./types";
import { IconButton } from "./ui";

type Props = {
  inbox: ReceiveInbox;
  busy: Set<string>;
  onDismiss: (id: string) => void;
  onClear: () => void;
  onOpen: (completion: ReceiveCompleted) => void;
  onHistory: () => void;
};

export function ReceiveNotifications({
  inbox,
  busy,
  onDismiss,
  onClear,
  onOpen,
  onHistory,
}: Props) {
  const latest = inbox.announcement;
  return (
    <>
      <p
        className="visually-hidden"
        role="status"
        aria-live="polite"
        aria-atomic="true"
      >
        {latest
          ? `文件接收完成：${latest.peer_name} 发来的 ${latest.name}，${latest.file_count} 个文件，${formatBytes(latest.total_bytes)}。`
          : ""}
      </p>
      {(inbox.items.length > 0 || inbox.earlierCount > 0) && (
        <aside className="receive-notifications" aria-label="接收完成提醒">
          <div className="receive-notifications-heading">
            <span className="receive-complete-mark">
              <Check size={15} />
            </span>
            <h2>文件接收完成</h2>
            <button className="text-button muted" onClick={onClear}>
              全部关闭
            </button>
          </div>
          <div className="receive-notification-list">
            {inbox.items.map((completion) => (
              <article className="receive-notification" key={completion.id}>
                <div className="receive-notification-title">
                  <h3 title={completion.name}>{completion.name}</h3>
                  <IconButton
                    title={`关闭 ${completion.name} 完成提醒`}
                    onClick={() => onDismiss(completion.id)}
                  >
                    <X size={15} />
                  </IconButton>
                </div>
                <p className="receive-notification-source">
                  来自 <strong>{completion.peer_name}</strong>
                </p>
                <div className="receive-notification-footer">
                  <span>
                    {completion.file_count} 个文件 ·{" "}
                    {formatBytes(completion.total_bytes)}
                  </span>
                  <button
                    className="text-button"
                    disabled={busy.has(`receive-open-${completion.id}`)}
                    onClick={() => onOpen(completion)}
                  >
                    <FolderOpen size={14} />
                    打开保存位置
                  </button>
                </div>
              </article>
            ))}
          </div>
          <div className="receive-notifications-history">
            <span>
              {inbox.earlierCount > 0
                ? `另有 ${inbox.earlierCount} 批已完成`
                : "文件已保存，可在历史中查看详情"}
            </span>
            <button className="text-button" onClick={onHistory}>
              查看传输历史
              <ArrowRight size={13} />
            </button>
          </div>
        </aside>
      )}
    </>
  );
}
