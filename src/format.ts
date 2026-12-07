import type { TaskState, TaskView } from "./types";

export function formatBytes(value: number): string {
  if (!Number.isFinite(value) || value < 0) return "—";
  if (value < 1024) return `${Math.round(value)} B`;
  const exponent = Math.min(Math.floor(Math.log(value) / Math.log(1024)), 4);
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  return `${(value / 1024 ** exponent).toFixed(exponent === 1 ? 0 : 1)} ${units[exponent]}`;
}
export function formatEta(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "计算中";
  if (value < 60) return `${Math.max(1, Math.ceil(value))} 秒`;
  if (value < 3600) return `${Math.ceil(value / 60)} 分钟`;
  return `${Math.floor(value / 3600)} 小时 ${Math.ceil((value % 3600) / 60)} 分钟`;
}
export function progress(
  task: Pick<TaskView, "state" | "total_bytes" | "completed_bytes">,
): number {
  if (task.state === "completed") return 100;
  if (task.total_bytes <= 0) return 0;
  return Math.max(
    0,
    Math.min(100, (task.completed_bytes / task.total_bytes) * 100),
  );
}
export const stateLabels: Record<TaskState, string> = {
  preparing: "准备中",
  queued: "等待传输",
  transferring: "传输中",
  paused: "已暂停",
  waiting: "等待重连",
  verifying: "校验文件",
  completed: "已完成",
  failed: "传输失败",
  cancelled: "已取消",
};
