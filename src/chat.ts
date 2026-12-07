import type { ChatMessage, DeviceView, TaskView } from "./types";

export const MAX_CHAT_BYTES = 64 * 1024;
export type TimelineItem =
  | {
      kind: "text";
      id: string;
      sequence: number;
      created_at: number;
      message: ChatMessage;
    }
  | {
      kind: "transfer";
      id: string;
      sequence: number;
      created_at: number;
      task: TaskView;
    };

export function chatTextError(text: string): string | null {
  if (!text.trim()) return "请输入消息";
  return new TextEncoder().encode(text).byteLength > MAX_CHAT_BYTES
    ? "每条消息最多 64 KiB，请分开发送"
    : null;
}

export function conversationItems(
  messages: ChatMessage[],
  tasks: TaskView[],
): TimelineItem[] {
  return [
    ...messages.map(
      (message): TimelineItem => ({
        kind: "text",
        id: `message:${message.direction}:${message.id}`,
        sequence: message.sequence,
        created_at: message.created_at,
        message,
      }),
    ),
    ...tasks.map(
      (task): TimelineItem => ({
        kind: "transfer",
        id: `transfer:${task.id}`,
        sequence: task.sequence,
        created_at: task.created_at,
        task,
      }),
    ),
  ].sort((a, b) => a.sequence - b.sequence);
}

export function mergeById<T extends { id: string }>(
  previous: T[],
  incoming: T[],
): T[] {
  const entries = new Map(previous.map((item) => [item.id, item]));
  for (const item of incoming) entries.set(item.id, item);
  return [...entries.values()];
}

export function mergeMessages(
  previous: ChatMessage[],
  incoming: ChatMessage[],
): ChatMessage[] {
  const key = (message: ChatMessage) =>
    `${message.peer_device_id}:${message.direction}:${message.id}`;
  const messages = new Map(previous.map((message) => [key(message), message]));
  for (const message of incoming) {
    const existing = messages.get(key(message));
    // A poll started before an ACK must not restore an older failure state.
    if (existing?.state === "sent" && message.state !== "sent") continue;
    messages.set(key(message), message);
  }
  return [...messages.values()];
}

export function visibleDevices(
  devices: DeviceView[],
  query: string,
): DeviceView[] {
  const search = query.trim().toLocaleLowerCase();
  return devices
    .filter(
      (device) =>
        !search ||
        `${device.peer.device_name}\n${device.peer.address}`
          .toLocaleLowerCase()
          .includes(search),
    )
    .sort(
      (a, b) =>
        b.last_activity - a.last_activity ||
        b.last_seen - a.last_seen ||
        a.peer.device_id.localeCompare(b.peer.device_id),
    );
}

export function deviceStatus(
  device: Pick<DeviceView, "paired" | "status">,
): string {
  if (device.status === "incompatible") return "需要升级";
  if (!device.paired || device.status === "pairing_required") return "需要验证";
  if (device.status === "ready") return "在线";
  if (device.status === "offline") return "离线";
  return "尚未连接";
}

export function dropInsideConversation(
  position: { x: number; y: number },
  rect: { left: number; top: number; right: number; bottom: number } | null,
  scale: number,
): boolean {
  if (!rect || !Number.isFinite(scale) || scale <= 0) return false;
  const x = position.x / scale;
  const y = position.y / scale;
  return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
}

export function shortTime(seconds: number): string {
  if (!seconds) return "";
  const date = new Date(seconds * 1000);
  const today = new Date();
  return date.toDateString() === today.toDateString()
    ? date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
}

// WebKit shipped with early macOS 12 lacks crypto.randomUUID and Array.at.
export function createOperationId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (value) =>
    value.toString(16).padStart(2, "0"),
  ).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
