export interface RemoteOperation {
  operationId: string | null;
  requestId: string | null;
  sessionId: string;
  sessionGeneration: string;
  status: "accepted" | "running" | "succeeded" | "failed" | "unknown" | "cancelled";
  completedStage: string;
  verification: "verified" | "unverified" | "unavailable";
  stateRevision: number;
  observedAt: number;
  result: Record<string, unknown> | null;
  error: { code: string; message?: string } | null;
  retryPolicy: string;
}
export interface RemoteWindow {
  windowId: string;
  title: string;
  className: string;
  executable: string;
  focusVersion: number;
  observedAt: number;
}
export interface RemoteObservation {
  foreground?: { foregroundWindow?: RemoteWindow | null } | null;
  foregroundError?: { code: string } | null;
  controller?: string | null;
  inputRoute?: string;
  inputState?: string;
  leaseExpiresAt?: number | null;
}
export function operationLabel(value: RemoteOperation): string {
  if (value.status === "unknown") return "结果未知：先查询或观察，不要重复操作";
  if (value.status === "running" || value.status === "accepted") return "请求已接收，仍在执行；可查询状态";
  if (value.status === "failed") return value.error?.message || value.error?.code || "操作失败";
  if (value.status === "cancelled") return "操作已取消；请检查已完成的阶段";
  if (value.completedStage === "postcondition_verified" && value.verification === "verified") return "结果已验证";
  if (value.completedStage === "os_applied") return "输入已注入，应用效果未确认";
  return "远端已接收，请查看具体回执";
}
// Only a current session and monotonically newer observation may replace the screen state.
export function newerOperation(previous: RemoteOperation | null, next: RemoteOperation, sessionId: string, generation: string): RemoteOperation | null {
  if (next.sessionId !== sessionId || next.sessionGeneration !== generation) return previous;
  if (previous && previous.sessionId === sessionId && previous.sessionGeneration === generation && next.stateRevision <= previous.stateRevision) return previous;
  return next;
}
