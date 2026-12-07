import { operationLabel, type RemoteOperation } from "./remoteOperations";
import { useEffect, useRef, useState } from "react";
import type { MouseEvent, ReactNode } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import {
  Check,
  ChevronDown,
  File,
  Folder,
  FolderOpen,
  LoaderCircle,
  Monitor,
  Pause,
  Play,
  RotateCcw,
  X,
} from "lucide-react";
import { command, errorMessage } from "./bridge";
import { conversationItems } from "./chat";
import { useContextMenu } from "./ContextMenu";
import type { ContextMenuItem } from "./ContextMenu";
import { formatBytes, formatEta, progress, stateLabels } from "./format";
import { formatTime } from "./history";
import { IconButton, Modal } from "./ui";
import type { ChatMessage, TaskDetail, TaskView } from "./types";

interface AttachmentView {
  entry_id: string;
  name: string;
  kind: "image" | "audio" | "video" | "file";
  path: string | null;
  thumbnail_path: string | null;
  available: boolean;
  error: string | null;
}

interface Props {
  deviceId: string;
  messages: ChatMessage[];
  tasks: TaskView[];
  busy: Set<string>;
  loading: boolean;
  hasEarlier: boolean;
  onEarlier: () => void;
  onControl: (task: TaskView, action: string) => void;
  onCancel: (task: TaskView) => void;
  onRetryText: (message: ChatMessage) => void;
  onError: (message: string) => void;
}

export function ChatTimeline({
  deviceId,
  messages,
  tasks,
  busy,
  loading,
  hasEarlier,
  onEarlier,
  onControl,
  onCancel,
  onRetryText,
  onError,
}: Props) {
  const { openContextMenu, closeContextMenu } = useContextMenu();
  const latest = useRef({ deviceId, messages, busy, onRetryText });
  latest.current = { deviceId, messages, busy, onRetryText };
  const ref = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const previous = useRef({ deviceId, lastId: "", count: 0 });
  const [hasNew, setHasNew] = useState(false);
  const items = conversationItems(messages, tasks);
  const lastId = items[items.length - 1]?.id ?? "";
  useEffect(() => () => closeContextMenu(), [deviceId, closeContextMenu]);
  const textMenu = (event: MouseEvent, message: ChatMessage) => {
    const menuItems: ContextMenuItem[] = [
      {
        id: "copy-message",
        label: "复制文字",
        onSelect: () => navigator.clipboard.writeText(message.text),
      },
    ];
    if (message.direction === "send" && message.state === "failed") {
      menuItems.push({
        id: "retry-message",
        label: "重新发送",
        disabled: busy.has(`text:${message.id}`),
        onSelect: () => {
          const current = latest.current;
          const target = current.messages.find(
            (item) =>
              item.id === message.id &&
              item.direction === message.direction &&
              item.peer_device_id === message.peer_device_id,
          );
          if (
            current.deviceId !== message.peer_device_id ||
            !target ||
            target.state !== "failed" ||
            current.busy.has(`text:${message.id}`)
          )
            return;
          current.onRetryText(target);
        },
      });
    }
    if (message.error)
      menuItems.push({
        id: "copy-message-error",
        label: "复制失败原因",
        onSelect: () => navigator.clipboard.writeText(message.error!),
      });
    openContextMenu(event, { label: "文字消息操作", items: menuItems });
  };
  useEffect(() => {
    const changed = previous.current.deviceId !== deviceId;
    const appended = previous.current.lastId !== lastId;
    if (changed || (stick.current && appended)) {
      ref.current?.scrollTo({
        top: ref.current.scrollHeight,
        behavior: changed ? "auto" : "smooth",
      });
      setHasNew(false);
      stick.current = true;
    } else if (appended && previous.current.lastId) setHasNew(true);
    previous.current = { deviceId, lastId, count: items.length };
  }, [deviceId, lastId, items.length]);
  return (
    <div className="chat-scroll-wrapper">
      <div
        ref={ref}
        className="chat-timeline"
        role="log"
        aria-label="聊天记录"
        aria-live="polite"
        onScroll={() => {
          const element = ref.current;
          if (!element) return;
          stick.current =
            element.scrollHeight - element.scrollTop - element.clientHeight <
            100;
          if (stick.current) setHasNew(false);
        }}
      >
        {hasEarlier && (
          <button
            className="earlier-messages"
            disabled={loading}
            onClick={() => {
              stick.current = false;
              onEarlier();
            }}
          >
            {loading ? "正在加载…" : "查看更早的消息"}
          </button>
        )}
        {!items.length && !loading && (
          <div className="conversation-empty">
            <Monitor size={30} strokeWidth={1.3} />
            <p>还没有聊天记录</p>
            <span>发送一条消息，或将文件拖到这里</span>
          </div>
        )}
        {loading && !items.length && (
          <div className="conversation-empty">
            <LoaderCircle className="spin" size={22} />
            <span>正在加载聊天记录…</span>
          </div>
        )}
        {items.map((item, index) => {
          const direction =
            item.kind === "text" ? item.message.direction : item.task.direction;
          const showTime =
            index === 0 || item.created_at - items[index - 1].created_at > 300;
          return (
            <div key={item.id} className="timeline-group">
              {showTime && (
                <div className="chat-timestamp">
                  {formatTime(item.created_at)}
                </div>
              )}
              <article
                className={`message-row ${direction === "send" ? "outgoing" : "incoming"}`}
              >
                <span
                  className="message-avatar"
                  aria-label={direction === "send" ? "本机发送" : "对方发送"}
                >
                  <Monitor size={19} />
                </span>
                <div className="message-content">
                  {item.kind === "text" ? (
                    <>
                      <div
                        className="text-bubble"
                        tabIndex={0}
                        aria-haspopup="menu"
                        onContextMenu={(event) => textMenu(event, item.message)}
                      >
                        {item.message.text}
                      </div>
                      <div
                        className={`message-delivery ${item.message.state === "failed" ? "delivery-failed" : ""}`}
                      >
                        {item.message.state === "sending" ? (
                          <>
                            <LoaderCircle size={11} className="spin" />
                            发送中
                          </>
                        ) : item.message.state === "sent" ? (
                          <>
                            <Check size={11} />
                            已送达
                          </>
                        ) : item.message.state === "failed" ? (
                          <>
                            <span>{item.message.error || "发送失败"}</span>
                            <button
                              disabled={busy.has(`text:${item.message.id}`)}
                              onClick={() => onRetryText(item.message)}
                            >
                              <RotateCcw size={12} />
                              重试
                            </button>
                          </>
                        ) : null}
                      </div>
                    </>
                  ) : (
                    <TransferBubble
                      task={item.task}
                      busy={busy.has(item.task.id)}
                      onControl={(action) => onControl(item.task, action)}
                      onCancel={() => onCancel(item.task)}
                      onError={onError}
                    />
                  )}
                </div>
              </article>
            </div>
          );
        })}
      </div>
      {hasNew && (
        <button
          className="new-messages-button"
          onClick={() => {
            ref.current?.scrollTo({
              top: ref.current.scrollHeight,
              behavior: "smooth",
            });
            stick.current = true;
            setHasNew(false);
          }}
        >
          <ChevronDown size={14} />
          新消息
        </button>
      )}
    </div>
  );
}

function TransferBubble({
  task,
  busy,
  onControl,
  onCancel,
  onError,
}: {
  task: TaskView;
  busy: boolean;
  onControl: (action: string) => void;
  onCancel: () => void;
  onError: (message: string) => void;
}) {
  const { openContextMenu } = useContextMenu();
  const latest = useRef({ task, busy, onControl, onCancel });
  latest.current = { task, busy, onControl, onCancel };
  const [detail, setDetail] = useState<TaskDetail | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [entryLimit, setEntryLimit] = useState(20);
  const [reload, setReload] = useState(0);
  const [visible, setVisible] = useState(false);
  const element = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!element.current) return;
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry.isIntersecting) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "200px" },
    );
    observer.observe(element.current);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    if (!visible || (!expanded && task.file_count !== 1)) return;
    let disposed = false;
    setDetailError(null);
    void command<TaskDetail>("get_task_details", { id: task.id })
      .then((value) => {
        if (!disposed) setDetail(value);
      })
      .catch((error) => {
        if (!disposed) setDetailError(errorMessage(error));
      });
    return () => {
      disposed = true;
    };
  }, [task.id, task.state, task.file_count, expanded, visible, reload]);
  const terminal = ["completed", "cancelled", "failed"].includes(task.state);
  const singleFile = detail?.entries.filter((entry) => entry.kind === "file");
  const taskMenu = (event: MouseEvent) => {
    const act = (action: "pause" | "resume" | "cancel") => {
      const current = latest.current;
      if (
        !element.current?.isConnected ||
        current.task.id !== task.id ||
        current.busy
      )
        return;
      const states =
        action === "pause"
          ? ["transferring", "queued", "waiting", "preparing"]
          : action === "resume"
            ? ["paused", "failed", "waiting"]
            : [];
      if (action === "cancel") {
        if (!["completed", "cancelled"].includes(current.task.state))
          current.onCancel();
      } else if (states.includes(current.task.state)) current.onControl(action);
    };
    const menuItems: ContextMenuItem[] = [
      {
        id: "copy-transfer-name",
        label: "复制名称",
        onSelect: () => navigator.clipboard.writeText(task.name),
      },
      {
        id: "toggle-file-list",
        label: expanded ? "收起文件清单" : "展开文件清单",
        onSelect: () => setExpanded((value) => !value),
      },
    ];
    if (["transferring", "queued", "waiting", "preparing"].includes(task.state))
      menuItems.push({
        id: "pause-transfer",
        label: "暂停传输",
        disabled: busy,
        separatorBefore: true,
        onSelect: () => act("pause"),
      });
    if (["paused", "failed", "waiting"].includes(task.state))
      menuItems.push({
        id: "resume-transfer",
        label: task.state === "failed" ? "重试传输" : "继续传输",
        disabled: busy,
        separatorBefore: task.state !== "waiting",
        onSelect: () => act("resume"),
      });
    if (!["completed", "cancelled"].includes(task.state))
      menuItems.push({
        id: "cancel-transfer",
        label: "取消传输…",
        danger: true,
        disabled: busy,
        onSelect: () => act("cancel"),
      });
    if (task.target_dir && task.state === "completed")
      menuItems.push({
        id: "open-transfer-folder",
        label: "打开保存位置",
        separatorBefore: true,
        onSelect: async () => {
          const current = latest.current.task;
          if (
            !element.current?.isConnected ||
            current.id !== task.id ||
            current.state !== "completed" ||
            !current.target_dir
          )
            return;
          await command("open_receive_dir", { path: current.target_dir });
        },
      });
    if (task.error)
      menuItems.push({
        id: "copy-transfer-error",
        label: "复制失败原因",
        separatorBefore: true,
        onSelect: () => navigator.clipboard.writeText(task.error!),
      });
    openContextMenu(event, { label: "传输任务操作", items: menuItems });
  };
  return (
    <div
      className={`transfer-bubble ${task.state === "failed" ? "transfer-failed" : ""}`}
      ref={element}
      tabIndex={0}
      aria-haspopup="menu"
      aria-label={`${task.name} 传输任务`}
      onContextMenu={taskMenu}
    >
      <div className="attachment-heading">
        <span className="attachment-icon">
          {task.file_count > 1 ? <Folder size={25} /> : <File size={25} />}
        </span>
        <div>
          <strong title={task.name}>{task.name}</strong>
          <span>
            {task.file_count} 个文件 · {formatBytes(task.total_bytes)}
          </span>
        </div>
      </div>
      {singleFile?.length === 1 && (
        <Attachment
          taskId={task.id}
          entryId={singleFile[0].id}
          name={singleFile[0].relative_path}
          state={task.state}
          onError={onError}
        />
      )}
      {!terminal && (
        <div
          className="chat-progress"
          role="progressbar"
          aria-label={`${task.name} 传输进度`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(progress(task))}
        >
          <span style={{ width: `${progress(task)}%` }} />
        </div>
      )}
      <div className="transfer-status">
        <span className={`state-${task.state}`}>
          {task.state === "completed" && <Check size={12} />}
          {task.state === "completed" && task.remote_receipt?.allVerified ? "完成且已校验" : stateLabels[task.state]}
        </span>
        {task.state === "transferring" && (
          <small>
            {formatBytes(task.speed_bps)}/s · 剩余 {formatEta(task.eta_seconds)}
          </small>
        )}
        {!terminal && <small>{Math.round(progress(task))}%</small>}
      </div>
      {task.error && <p className="chat-inline-error">{task.error}</p>}
      {task.remote_receipt && <section className="transfer-receipt" aria-label="接收端校验收据" data-testid="transfer-remote-receipt">
        <p>目标：{task.direction==="send"?task.peer_name:"本机"} · {formatBytes(task.remote_receipt.totalBytes)}</p>
        <code>{task.remote_receipt.targetDirectory}</code>
        <div><button className="text-button" onClick={()=>void navigator.clipboard.writeText(task.remote_receipt!.targetDirectory).catch(e=>onError(errorMessage(e)))}>复制{task.direction==="send"?"远端":"本机"}路径</button>
        {task.direction==="send"&&<button className="text-button" onClick={async()=>{try{const value=await command<RemoteOperation>("open_remote_transfer_folder",{transferId:task.id});if(value.status!=="succeeded")onError(operationLabel(value));}catch(e){onError(errorMessage(e));}}}>打开远端所在文件夹</button>}</div>
        <details><summary>逐文件 SHA256（{task.remote_receipt.files.length}）</summary>{task.remote_receipt.files.slice(0,entryLimit).map(file=><div key={file.fileId}><strong>{file.relativePath}</strong><p>{file.absolutePath} · {file.bytes} 字节 · {file.hashesMatch?"两端一致":"校验不一致"}</p><code>{file.destinationSha256}</code></div>)}{task.remote_receipt.files.length>entryLimit&&<button className="text-button" onClick={()=>setEntryLimit(v=>v+100)}>显示更多校验结果</button>}</details>
      </section>}

      <div className="transfer-actions">
        <button
          className="text-button muted"
          onClick={() => setExpanded(!expanded)}
          aria-expanded={expanded}
        >
          <ChevronDown size={13} className={expanded ? "rotate-up" : ""} />
          文件清单
        </button>
        <span />
        {["transferring", "queued", "waiting", "preparing"].includes(
          task.state,
        ) && (
          <IconButton
            title={`暂停 ${task.name}`}
            disabled={busy}
            onClick={() => onControl("pause")}
          >
            <Pause size={15} />
          </IconButton>
        )}
        {["paused", "failed", "waiting"].includes(task.state) && (
          <IconButton
            title={`继续 ${task.name}`}
            disabled={busy}
            onClick={() => onControl("resume")}
          >
            <Play size={15} />
          </IconButton>
        )}
        {!["completed", "cancelled"].includes(task.state) && (
          <IconButton
            title={`取消 ${task.name}`}
            disabled={busy}
            onClick={onCancel}
          >
            <X size={15} />
          </IconButton>
        )}
        {task.target_dir && task.state === "completed" && (
          <IconButton
            title="打开保存位置"
            onClick={() =>
              void command("open_receive_dir", { path: task.target_dir }).catch(
                (error) => onError(errorMessage(error)),
              )
            }
          >
            <FolderOpen size={16} />
          </IconButton>
        )}
      </div>
      {expanded && (
        <div className="transfer-entry-list">
          {detail ? (
            <>
              {detail.entries.slice(0, entryLimit).map((entry) => {
                const summary = (
                  <div>
                    <span>
                      {entry.kind === "directory" ? (
                        <Folder size={13} />
                      ) : (
                        <File size={13} />
                      )}
                      {entry.relative_path}
                    </span>
                    <small>
                      {entry.kind === "file"
                        ? formatBytes(entry.size)
                        : "文件夹"}
                    </small>
                  </div>
                );
                return entry.kind === "file" ? (
                  <Attachment
                    key={entry.id}
                    taskId={task.id}
                    entryId={entry.id}
                    name={entry.relative_path}
                    state={task.state}
                    onError={onError}
                    className="transfer-entry"
                    summaryOnly={singleFile?.length === 1}
                  >
                    {summary}
                  </Attachment>
                ) : (
                  <div
                    key={entry.id}
                    className="transfer-entry"
                    tabIndex={0}
                    aria-haspopup="menu"
                    onContextMenu={(event) =>
                      openContextMenu(event, {
                        label: "文件夹条目操作",
                        items: [
                          {
                            id: "copy-directory-name",
                            label: "复制文件夹名称",
                            onSelect: () =>
                              navigator.clipboard.writeText(
                                entry.relative_path,
                              ),
                          },
                        ],
                      })
                    }
                  >
                    {summary}
                  </div>
                );
              })}
              {detail.entries.length > entryLimit && (
                <button
                  className="text-button"
                  onClick={() => setEntryLimit(entryLimit + 20)}
                >
                  显示更多（还有 {detail.entries.length - entryLimit} 项）
                </button>
              )}
            </>
          ) : detailError ? (
            <p className="chat-inline-error">
              {detailError}{" "}
              <button
                className="text-button"
                onClick={() => setReload(reload + 1)}
              >
                重试
              </button>
            </p>
          ) : (
            <span className="attachment-loading">正在读取清单…</span>
          )}
        </div>
      )}
    </div>
  );
}

function Attachment({
  taskId,
  entryId,
  name,
  state,
  onError,
  children,
  className,
  summaryOnly = false,
}: {
  taskId: string;
  entryId: string;
  name: string;
  state: string;
  onError: (message: string) => void;
  children?: ReactNode;
  className?: string;
  summaryOnly?: boolean;
}) {
  const { openContextMenu } = useContextMenu();
  const [attachment, setAttachment] = useState<AttachmentView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [unsupported, setUnsupported] = useState(false);
  const [zoom, setZoom] = useState(false);
  const element = useRef<HTMLDivElement>(null);
  const media = useRef<HTMLMediaElement | null>(null);
  const latest = useRef({ taskId, entryId, attachment, unsupported });
  latest.current = { taskId, entryId, attachment, unsupported };
  useEffect(() => {
    let disposed = false;
    setLoadError(null);
    setUnsupported(false);
    void command<AttachmentView>("get_attachment", { taskId, entryId })
      .then((value) => {
        if (!disposed) setAttachment(value);
      })
      .catch((error) => {
        if (!disposed) setLoadError(errorMessage(error));
      });
    return () => {
      disposed = true;
    };
  }, [taskId, entryId, state]);
  const src = attachment?.path ? convertFileSrc(attachment.path) : null;
  const preview = attachment?.thumbnail_path
    ? convertFileSrc(attachment.thumbnail_path)
    : src;
  const open = (reveal: boolean) =>
    void command("open_attachment", { taskId, entryId, reveal }).catch(
      (error) => onError(errorMessage(error)),
    );
  const attachmentMenu = (event: MouseEvent) => {
    const available = !!attachment?.available;
    const currentAttachment = () => {
      const current = latest.current;
      return element.current?.isConnected &&
        current.taskId === taskId &&
        current.entryId === entryId &&
        current.attachment?.available
        ? current
        : null;
    };
    const menuItems: ContextMenuItem[] = [
      {
        id: "copy-file-name",
        label: "复制文件名",
        onSelect: () => navigator.clipboard.writeText(name),
      },
      {
        id: "open-attachment",
        label: "用系统应用打开",
        disabled: !available,
        separatorBefore: true,
        onSelect: async () => {
          if (currentAttachment())
            await command("open_attachment", {
              taskId,
              entryId,
              reveal: false,
            });
        },
      },
      {
        id: "reveal-attachment",
        label: "在文件夹中显示",
        disabled: !available,
        onSelect: async () => {
          if (currentAttachment())
            await command("open_attachment", { taskId, entryId, reveal: true });
        },
      },
    ];
    if (attachment?.kind === "image")
      menuItems.push({
        id: "preview-image",
        label: "放大图片",
        disabled: !available || unsupported,
        separatorBefore: true,
        onSelect: async () => {
          if (!currentAttachment()) return;
          const checked = await command<AttachmentView>("get_attachment", {
            taskId,
            entryId,
          });
          if (!currentAttachment()) return;
          if (!checked.available || !checked.path)
            throw new Error(checked.error || "本地文件不可用");
          setAttachment(checked);
          setZoom(true);
        },
      });
    if (attachment?.kind === "audio" || attachment?.kind === "video") {
      const paused = media.current?.paused ?? true;
      const muted = media.current?.muted ?? false;
      menuItems.push(
        {
          id: "toggle-media",
          label: paused ? "播放" : "暂停",
          disabled: !available || unsupported || !media.current,
          separatorBefore: true,
          onSelect: async () => {
            const current = currentAttachment();
            if (!current || current.unsupported || !media.current) return;
            if (paused) await media.current.play();
            else media.current.pause();
          },
        },
        {
          id: "toggle-mute",
          label: muted ? "取消静音" : "静音",
          disabled: !available || unsupported || !media.current,
          onSelect: () => {
            const current = currentAttachment();
            if (current && !current.unsupported && media.current)
              media.current.muted = !muted;
          },
        },
      );
    }
    const failure = loadError || attachment?.error;
    if (failure)
      menuItems.push({
        id: "copy-attachment-error",
        label: "复制不可用原因",
        separatorBefore: true,
        onSelect: () => navigator.clipboard.writeText(failure),
      });
    openContextMenu(event, { label: "附件操作", items: menuItems });
  };
  if (!attachment && !loadError && !children) return null;
  return (
    <div
      className={className ? `${className} chat-attachment` : "chat-attachment"}
      ref={element}
      tabIndex={0}
      aria-label={`${name} 附件`}
      aria-haspopup="menu"
      onContextMenu={attachmentMenu}
    >
      {children}
      {!summaryOnly && attachment?.available && src && !unsupported && (
        <>
          {attachment.kind === "image" && preview && (
            <button
              className="image-preview"
              aria-label={`放大 ${name}`}
              onClick={() => setZoom(true)}
            >
              <img
                src={preview}
                alt={name}
                loading="lazy"
                onError={() => setUnsupported(true)}
              />
            </button>
          )}
          {attachment.kind === "video" && (
            <video
              ref={(node) => {
                media.current = node;
              }}
              src={src}
              controls
              preload="metadata"
              onError={() => setUnsupported(true)}
              aria-label={name}
            />
          )}
          {attachment.kind === "audio" && (
            <audio
              ref={(node) => {
                media.current = node;
              }}
              src={src}
              controls
              preload="metadata"
              onError={() => setUnsupported(true)}
              aria-label={name}
            />
          )}
        </>
      )}
      {!summaryOnly &&
        (loadError ||
          attachment?.error ||
          (attachment !== null && !attachment.available) ||
          unsupported) && (
          <p className="attachment-unavailable">
            {unsupported
              ? "此格式无法在聊天中预览，可用系统应用打开"
              : loadError || attachment?.error || "本地文件不可用"}
          </p>
        )}
      {!summaryOnly && attachment?.available && (
        <div className="attachment-open">
          <button onClick={() => open(false)}>用系统应用打开</button>
          <button
            onClick={() => open(true)}
            title="显示所在文件夹"
            aria-label={`显示 ${name} 所在文件夹`}
          >
            <FolderOpen size={14} />
          </button>
        </div>
      )}
      {zoom && src && (
        <Modal
          title={name}
          className="image-lightbox"
          onClose={() => setZoom(false)}
        >
          <img src={src} alt={name} />
          <div className="modal-actions">
            <button className="button secondary" onClick={() => open(false)}>
              用系统应用打开
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}
