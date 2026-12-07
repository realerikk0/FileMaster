import type { TaskState, TaskView } from "./types";

export type HistoryDirection = "all" | "send" | "receive";
export type HistoryStatus = "all" | "completed" | "failed" | "cancelled";
export const HISTORY_PAGE_SIZE = 20;
export const DETAIL_PAGE_SIZE = 50;

export function isTerminalTask(task: { state: TaskState }): boolean {
  return ["completed", "failed", "cancelled"].includes(task.state);
}

export function historyTasks(
  tasks: TaskView[],
  query = "",
  direction: HistoryDirection = "all",
  status: HistoryStatus = "all",
): TaskView[] {
  const term = query.trim().toLocaleLowerCase();
  return tasks
    .filter(
      (task) =>
        isTerminalTask(task) &&
        (direction === "all" || task.direction === direction) &&
        (status === "all" || task.state === status) &&
        (!term ||
          [task.name, task.peer_name, task.peer_address, task.id].some(
            (value) => value.toLocaleLowerCase().includes(term),
          )),
    )
    .sort(
      (a, b) =>
        (b.finished_at ?? b.updated_at ?? b.created_at) -
          (a.finished_at ?? a.updated_at ?? a.created_at) ||
        b.id.localeCompare(a.id),
    );
}

export function pageItems<T>(items: T[], requestedPage: number, size: number) {
  const pages = Math.max(1, Math.ceil(items.length / size));
  const page = Math.max(1, Math.min(requestedPage, pages));
  return { items: items.slice((page - 1) * size, page * size), page, pages };
}

export function formatTime(seconds: number | null): string {
  if (!seconds) return "—";
  return new Date(seconds * 1000).toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
}
