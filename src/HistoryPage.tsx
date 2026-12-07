import { useEffect, useRef, useState } from "react";
import type { MouseEvent } from "react";
import {
  ArrowDownLeft,
  ArrowUpRight,
  ChevronLeft,
  ChevronRight,
  CircleAlert,
  File,
  Folder,
  FolderOpen,
  History,
  List,
  LoaderCircle,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { command, errorMessage } from "./bridge";
import { formatBytes, stateLabels } from "./format";
import {
  DETAIL_PAGE_SIZE,
  HISTORY_PAGE_SIZE,
  formatTime,
  historyTasks,
  isTerminalTask,
  pageItems,
} from "./history";
import type { HistoryDirection, HistoryStatus } from "./history";
import type { TaskDetail, TaskView } from "./types";
import { IconButton, Modal } from "./ui";
import { useContextMenu } from "./ContextMenu";
import type { ContextMenuItem } from "./ContextMenu";

type Props = {
  tasks: TaskView[];
  busy: Set<string>;
  disabled: boolean;
  onRetry: (task: TaskView) => Promise<boolean>;
  onClear: (ids: string[] | null) => Promise<number>;
  onOpen: (path: string) => void;
};

export function HistoryPage({
  tasks,
  busy,
  disabled,
  onRetry,
  onClear,
  onOpen,
}: Props) {
  const { openContextMenu } = useContextMenu();
  const latest = useRef({ tasks, busy, disabled, onRetry, onOpen });
  latest.current = { tasks, busy, disabled, onRetry, onOpen };
  const [query, setQuery] = useState("");
  const [direction, setDirection] = useState<HistoryDirection>("all");
  const [status, setStatus] = useState<HistoryStatus>("all");
  const [page, setPage] = useState(1);
  const [detailId, setDetailId] = useState<string | null>(null);
  const [clearTarget, setClearTarget] = useState<"all" | TaskView | null>(null);
  const [clearError, setClearError] = useState<string | null>(null);
  const requestClear = (target: "all" | TaskView) => {
    setClearError(null);
    setClearTarget(target);
  };
  const terminal = tasks.filter(isTerminalTask);
  const filtered = historyTasks(tasks, query, direction, status);
  const current = pageItems(filtered, page, HISTORY_PAGE_SIZE);
  const isClearing = busy.has("history-clear");
  const resetFilters = () => {
    setQuery("");
    setDirection("all");
    setStatus("all");
    setPage(1);
  };
  const historyMenu = (event: MouseEvent, task: TaskView) => {
    // Keep the menu bound to its record while polling updates the history.
    const currentTask = (mutating = false) => {
      const value = latest.current.tasks.find((item) => item.id === task.id);
      if (!value || !isTerminalTask(value))
        throw new Error("这条历史记录已更新，请重新打开菜单");
      if (
        mutating &&
        (latest.current.disabled ||
          latest.current.busy.has(task.id) ||
          latest.current.busy.has("history-clear"))
      )
        throw new Error("任务正在处理，请稍后重试");
      return value;
    };
    const items: ContextMenuItem[] = [
      {
        id: "details",
        label: "查看传输详情",
        onSelect: () => setDetailId(currentTask().id),
      },
      {
        id: "copy-name",
        label: "复制名称",
        onSelect: () => navigator.clipboard.writeText(task.name),
        separatorBefore: true,
      },
      {
        id: "copy-address",
        label: "复制设备地址",
        disabled: !task.peer_address,
        onSelect: () => navigator.clipboard.writeText(task.peer_address),
      },
    ];
    if (task.state === "completed" && task.target_dir)
      items.push({
        id: "open-location",
        label: "打开保存位置",
        disabled,
        separatorBefore: true,
        onSelect: () => {
          const value = currentTask();
          if (
            latest.current.disabled ||
            value.state !== "completed" ||
            !value.target_dir
          )
            throw new Error("保存位置当前不可用");
          latest.current.onOpen(value.target_dir);
        },
      });
    if (task.state === "failed" && task.direction === "send")
      items.push({
        id: "retry",
        label: "重试传输",
        disabled: disabled || busy.has(task.id) || isClearing,
        separatorBefore: true,
        onSelect: async () => {
          const value = currentTask(true);
          if (value.state !== "failed" || value.direction !== "send")
            throw new Error("任务状态已更新，无须重试");
          await latest.current.onRetry(value);
        },
      });
    if (task.error)
      items.push({
        id: "copy-error",
        label: "复制失败原因",
        onSelect: () => navigator.clipboard.writeText(task.error!),
      });
    items.push({
      id: "clear-record",
      label: "清除此条记录…",
      danger: true,
      separatorBefore: true,
      disabled: disabled || isClearing || busy.has(task.id),
      onSelect: () => requestClear(currentTask(true)),
    });
    openContextMenu(event, { label: "历史记录操作", items });
  };

  return (
    <>
      <div className="page-heading">
        <div>
          <p className="eyebrow">TRANSFER HISTORY</p>
          <h1>传输历史</h1>
          <p className="page-description">
            查看已结束的传输、文件清单与保存位置。
          </p>
        </div>
        <History className="page-symbol" size={34} />
      </div>
      <section className="history-section" aria-label="传输历史记录">
        <div className="history-heading">
          <div className="history-summary">
            <strong>{terminal.length}</strong> 条记录
            <span>清除记录不会删除文件</span>
          </div>
          <button
            className="button secondary"
            disabled={disabled || !terminal.length || isClearing}
            onClick={() => requestClear("all")}
          >
            <Trash2 size={15} />
            清空历史
          </button>
        </div>
        <div className="history-filters">
          <label className="history-search">
            <Search size={17} />
            <input
              aria-label="搜索传输历史"
              placeholder="搜索任务、设备或 IP"
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setPage(1);
              }}
            />
          </label>
          <label className="history-select">
            <span>方向</span>
            <select
              aria-label="历史传输方向"
              value={direction}
              onChange={(event) => {
                setDirection(event.target.value as HistoryDirection);
                setPage(1);
              }}
            >
              <option value="all">全部方向</option>
              <option value="send">发送</option>
              <option value="receive">接收</option>
            </select>
          </label>
          <label className="history-select">
            <span>状态</span>
            <select
              aria-label="历史传输状态"
              value={status}
              onChange={(event) => {
                setStatus(event.target.value as HistoryStatus);
                setPage(1);
              }}
            >
              <option value="all">全部状态</option>
              <option value="completed">已完成</option>
              <option value="failed">失败</option>
              <option value="cancelled">已取消</option>
            </select>
          </label>
        </div>
        {!filtered.length ? (
          <div className="large-empty history-empty">
            <History size={35} strokeWidth={1.3} />
            <h3>{terminal.length ? "没有符合条件的记录" : "还没有传输历史"}</h3>
            <p>
              {terminal.length
                ? "换个关键词或筛选条件再试试。"
                : "完成、失败或取消的任务会显示在这里。"}
            </p>
            {terminal.length > 0 && (
              <button className="button secondary" onClick={resetFilters}>
                重置筛选
              </button>
            )}
          </div>
        ) : (
          <>
            <div className="history-table-heading" aria-hidden="true">
              <span>文件与设备</span>
              <span>结束时间 / 大小</span>
              <span>状态与操作</span>
            </div>
            <div className="history-list">
              {current.items.map((task) => (
                <article
                  className="history-row"
                  key={task.id}
                  tabIndex={0}
                  aria-label={`${task.name}，${stateLabels[task.state]}`}
                  onContextMenu={(event) => historyMenu(event, task)}
                >
                  <div className="history-file">
                    <span className="task-file-icon">
                      {task.file_count > 1 ? (
                        <Folder size={21} />
                      ) : (
                        <File size={21} />
                      )}
                    </span>
                    <div>
                      <button
                        className="history-name"
                        title={task.name}
                        onClick={() => setDetailId(task.id)}
                      >
                        {task.name}
                      </button>
                      <p>
                        {task.direction === "send" ? (
                          <ArrowUpRight size={12} />
                        ) : (
                          <ArrowDownLeft size={12} />
                        )}
                        <span>
                          {task.direction === "send" ? "发送至" : "接收自"}{" "}
                          {task.peer_name}
                        </span>
                      </p>
                      <span className="history-address">
                        {task.peer_address}
                      </span>
                    </div>
                  </div>
                  <div className="history-time">
                    <time>
                      {task.finished_at
                        ? formatTime(task.finished_at)
                        : "结束时间未记录"}
                    </time>
                    <span>
                      {task.file_count} 个文件 · {formatBytes(task.total_bytes)}
                    </span>
                  </div>
                  <div className="history-operations">
                    <span className={`task-state state-${task.state}`}>
                      {stateLabels[task.state]}
                    </span>
                    <div>
                      <IconButton
                        title={`查看 ${task.name} 详情`}
                        onClick={() => setDetailId(task.id)}
                      >
                        <List size={17} />
                      </IconButton>
                      {task.state === "failed" && task.direction === "send" && (
                        <IconButton
                          title={`重试 ${task.name}`}
                          disabled={disabled || busy.has(task.id)}
                          onClick={() => void onRetry(task)}
                        >
                          <RefreshCw size={15} />
                        </IconButton>
                      )}
                      {task.state === "completed" && task.target_dir && (
                        <IconButton
                          title={`打开 ${task.name} 保存位置`}
                          disabled={disabled}
                          onClick={() => onOpen(task.target_dir!)}
                        >
                          <FolderOpen size={17} />
                        </IconButton>
                      )}
                      <IconButton
                        title={`清除 ${task.name} 记录`}
                        disabled={disabled || isClearing || busy.has(task.id)}
                        onClick={() => requestClear(task)}
                      >
                        <Trash2 size={15} />
                      </IconButton>
                    </div>
                  </div>
                </article>
              ))}
            </div>
            <Pagination
              page={current.page}
              pages={current.pages}
              total={filtered.length}
              unit="条记录"
              onChange={setPage}
            />
          </>
        )}
      </section>
      {detailId && (
        <TaskDetailDialog
          key={detailId}
          id={detailId}
          onClose={() => setDetailId(null)}
          onOpen={onOpen}
          disabled={disabled}
        />
      )}
      {clearTarget && (
        <Modal
          title={
            clearTarget === "all" ? "清空全部传输历史？" : "清除这条历史记录？"
          }
          onClose={() => {
            if (!isClearing) setClearTarget(null);
          }}
        >
          <p className="modal-description">
            {clearTarget === "all"
              ? "将清除全部已结束的传输记录，包括当前筛选条件外的记录。"
              : `将清除「${clearTarget.name}」的传输记录。`}
            文件会保留，正在进行的传输不会受影响。
          </p>
          {clearError && (
            <p className="inline-error" role="alert">
              <CircleAlert size={15} />
              {clearError}
            </p>
          )}
          <div className="modal-actions">
            <button
              className="button secondary"
              disabled={isClearing}
              onClick={() => setClearTarget(null)}
            >
              保留记录
            </button>
            <button
              className="button danger"
              disabled={isClearing}
              onClick={async () => {
                setClearError(null);
                try {
                  await onClear(
                    clearTarget === "all" ? null : [clearTarget.id],
                  );
                  setClearTarget(null);
                } catch (error) {
                  setClearError(errorMessage(error));
                }
              }}
            >
              {isClearing && <LoaderCircle size={15} className="spin" />}
              确认清除
            </button>
          </div>
        </Modal>
      )}
    </>
  );
}

function Pagination({
  page,
  pages,
  total,
  unit,
  onChange,
}: {
  page: number;
  pages: number;
  total: number;
  unit: string;
  onChange: (page: number) => void;
}) {
  return (
    <div className="pagination">
      <span>
        共 {total} {unit}
      </span>
      <div>
        <IconButton
          title="上一页"
          disabled={page === 1}
          onClick={() => onChange(page - 1)}
        >
          <ChevronLeft size={17} />
        </IconButton>
        <span>
          {page} / {pages}
        </span>
        <IconButton
          title="下一页"
          disabled={page === pages}
          onClick={() => onChange(page + 1)}
        >
          <ChevronRight size={17} />
        </IconButton>
      </div>
    </div>
  );
}

function TaskDetailDialog({
  id,
  onClose,
  onOpen,
  disabled,
}: {
  id: string;
  onClose: () => void;
  onOpen: (path: string) => void;
  disabled: boolean;
}) {
  const { openContextMenu } = useContextMenu();
  const [detail, setDetail] = useState<TaskDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [page, setPage] = useState(1);
  useEffect(() => {
    let active = true;
    setDetail(null);
    setError(null);
    command<TaskDetail>("get_task_details", { id })
      .then((result) => {
        if (active) setDetail(result);
      })
      .catch((reason) => {
        if (active) setError(errorMessage(reason));
      });
    return () => {
      active = false;
    };
  }, [id, attempt]);
  const entries = pageItems(detail?.entries ?? [], page, DETAIL_PAGE_SIZE);
  return (
    <Modal title="传输详情" onClose={onClose} className="detail-modal">
      {error ? (
        <div className="detail-error" role="alert">
          <CircleAlert size={20} />
          <p>{error}</p>
          <button
            className="button secondary"
            onClick={() => setAttempt(attempt + 1)}
          >
            重新加载
          </button>
        </div>
      ) : !detail ? (
        <div className="detail-loading">
          <LoaderCircle size={23} className="spin" />
          <p>正在读取传输详情…</p>
        </div>
      ) : (
        <>
          <div className="detail-state">
            <span className={`task-state state-${detail.state}`}>
              {stateLabels[detail.state]}
            </span>
            <span>
              {detail.direction === "send" ? "发送" : "接收"} ·{" "}
              {formatBytes(detail.completed_bytes)} /{" "}
              {formatBytes(detail.total_bytes)}
            </span>
          </div>
          <dl className="detail-grid">
            <div>
              <dt>对方设备</dt>
              <dd>{detail.peer_name}</dd>
            </div>
            <div>
              <dt>设备地址</dt>
              <dd>{detail.peer_address}</dd>
            </div>
            <div>
              <dt>开始时间</dt>
              <dd>{formatTime(detail.created_at)}</dd>
            </div>
            <div>
              <dt>结束时间</dt>
              <dd>
                {detail.finished_at ? formatTime(detail.finished_at) : "未记录"}
              </dd>
            </div>
            <div className="detail-wide">
              <dt>任务编号</dt>
              <dd className="monospace">{detail.id}</dd>
            </div>
            {detail.target_dir && (
              <div className="detail-wide">
                <dt>保存位置</dt>
                <dd>{detail.target_dir}</dd>
              </div>
            )}
          </dl>
          {detail.error && (
            <p className="detail-task-error">
              <CircleAlert size={16} />
              {detail.error}
            </p>
          )}
          {detail.state === "failed" && detail.direction === "receive" && (
            <p className="detail-hint">
              接收失败的任务，请在发送设备上发起重试。
            </p>
          )}
          <div className="detail-files-heading">
            <h3>文件清单</h3>
            <span>{detail.entries.length} 个条目</span>
          </div>
          <div className="detail-files">
            {entries.items.map((entry, index) => (
              <div
                className="detail-file"
                key={`${entry.relative_path}-${index}`}
                tabIndex={0}
                aria-label={entry.relative_path}
                onContextMenu={(event) =>
                  openContextMenu(event, {
                    label: "文件清单操作",
                    items: [
                      {
                        id: "copy-relative-path",
                        label: "复制相对路径",
                        onSelect: () =>
                          navigator.clipboard.writeText(entry.relative_path),
                      },
                      {
                        id: "copy-name",
                        label: "复制名称",
                        onSelect: () =>
                          navigator.clipboard.writeText(
                            entry.relative_path.split(/[\\/]/).pop() ||
                              entry.relative_path,
                          ),
                      },
                    ],
                  })
                }
              >
                {entry.kind === "directory" ? (
                  <Folder size={16} />
                ) : (
                  <File size={16} />
                )}
                <span>{entry.relative_path}</span>
                <small>
                  {entry.kind === "directory"
                    ? "文件夹"
                    : formatBytes(entry.size)}
                </small>
              </div>
            ))}
            {!detail.entries.length && (
              <p className="detail-hint">此记录没有可显示的文件清单。</p>
            )}
          </div>
          {detail.entries.length > DETAIL_PAGE_SIZE && (
            <Pagination
              page={entries.page}
              pages={entries.pages}
              total={detail.entries.length}
              unit="个条目"
              onChange={setPage}
            />
          )}
          <div className="modal-actions">
            {detail.state === "completed" && detail.target_dir && (
              <button
                className="button secondary"
                disabled={disabled}
                onClick={() => onOpen(detail.target_dir!)}
              >
                <FolderOpen size={16} />
                打开保存位置
              </button>
            )}
            <button className="button primary" onClick={onClose}>
              关闭详情
            </button>
          </div>
        </>
      )}
    </Modal>
  );
}
