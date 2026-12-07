import type {
  RemoteInput,
  RemoteParticipant,
  RemoteSession,
  RemoteStatus,
} from "./types";

export const MAX_CLIPBOARD_BYTES = 64 * 1024;

export function remoteSessions(status: RemoteStatus | null): RemoteSession[] {
  return status?.sessions ?? (status?.session ? [status.session] : []);
}

export function remoteParticipants(
  sessions: RemoteSession[],
): RemoteParticipant[] {
  const members = new Map<string, RemoteParticipant>();
  for (const session of sessions) {
    for (const participant of session.participants ?? []) {
      const previous = members.get(participant.id);
      members.set(participant.id, {
        ...participant,
        active: participant.active || !!previous?.active,
      });
    }
  }
  return [...members.values()];
}

export function participantColor(id: string): string {
  let hash = 0;
  for (const character of id)
    hash = (Math.imul(hash, 31) + character.codePointAt(0)!) | 0;
  return `hsl(${(hash >>> 0) % 360} 64% 42%)`;
}

export interface FrameSize {
  width: number;
  height: number;
}

// React may apply this update after the ImageBitmap has been closed.
export function frameSizeUpdater({ width, height }: FrameSize) {
  return (previous: FrameSize | null): FrameSize =>
    previous?.width === width && previous.height === height
      ? previous
      : { width, height };
}

export function parseRemoteFrame(bytes: ArrayBuffer): {
  revision: number;
  width: number;
  height: number;
  jpeg: Uint8Array<ArrayBuffer>;
} {
  if (bytes.byteLength <= 16 || bytes.byteLength > 8 * 1024 * 1024 + 16)
    throw new Error("远端画面长度无效");
  const header = new DataView(bytes);
  const revision = header.getUint32(0) * 2 ** 32 + header.getUint32(4);
  const width = header.getUint32(8);
  const height = header.getUint32(12);
  if (
    !Number.isSafeInteger(revision) ||
    revision < 1 ||
    width < 1 ||
    height < 1 ||
    width > 1920 ||
    height > 1080
  )
    throw new Error("远端画面版本或尺寸无效");
  return { revision, width, height, jpeg: new Uint8Array(bytes, 16) };
}

export function canEnableRemote(status: RemoteStatus | null): boolean {
  return (
    !!status &&
    status.available &&
    status.permissions.supported &&
    status.permissions.screen_recording &&
    status.permissions.accessibility &&
    status.permissions.session_active
  );
}

// The image element may include letterboxing. Never map its margins to a desktop click.
export function imagePoint(
  clientX: number,
  clientY: number,
  rect: { left: number; top: number; width: number; height: number },
  imageWidth: number,
  imageHeight: number,
): { x: number; y: number } | null {
  if (
    ![
      clientX,
      clientY,
      rect.left,
      rect.top,
      rect.width,
      rect.height,
      imageWidth,
      imageHeight,
    ].every(Number.isFinite) ||
    imageWidth <= 0 ||
    imageHeight <= 0 ||
    rect.width <= 0 ||
    rect.height <= 0
  )
    return null;
  const scale = Math.min(rect.width / imageWidth, rect.height / imageHeight);
  const width = imageWidth * scale;
  const height = imageHeight * scale;
  const x = (clientX - rect.left - (rect.width - width) / 2) / width;
  const y = (clientY - rect.top - (rect.height - height) / 2) / height;
  if (x < 0 || x > 1 || y < 0 || y > 1) return null;
  return { x, y };
}

export function remoteButton(
  button: number,
): "left" | "middle" | "right" | null {
  return button === 0
    ? "left"
    : button === 1
      ? "middle"
      : button === 2
        ? "right"
        : null;
}

export function supportedKey(code: string): boolean {
  return (
    /^(Key[A-Z]|Digit[0-9]|Numpad[0-9]|F(?:[1-9]|1[0-9]|20)|Arrow(?:Up|Down|Left|Right)|Shift(?:Left|Right)|Control(?:Left|Right)|Alt(?:Left|Right)|Meta(?:Left|Right))$/.test(
      code,
    ) ||
    [
      "Backspace",
      "Tab",
      "Enter",
      "Space",
      "Escape",
      "Delete",
      "Insert",
      "Home",
      "End",
      "PageUp",
      "PageDown",
      "CapsLock",
      "NumLock",
      "Minus",
      "Equal",
      "BracketLeft",
      "BracketRight",
      "Backslash",
      "Semicolon",
      "Quote",
      "Backquote",
      "Comma",
      "Period",
      "Slash",
      "IntlBackslash",
      "NumpadEnter",
      "NumpadAdd",
      "NumpadSubtract",
      "NumpadMultiply",
      "NumpadDivide",
      "NumpadDecimal",
    ].includes(code)
  );
}

// Keep input ordering across IPC. Pointer motion is coalesced; keyboard/button edges are not.
// On saturation, release all input rather than dropping an arbitrary key-up event.
export class RemoteInputQueue {
  private queue: { input: RemoteInput; revision?: number }[] = [];
  private running = false;
  private stopped = false;

  constructor(
    private send: (input: RemoteInput, revision?: number) => Promise<unknown>,
    private onError: (error: unknown) => void,
    private capacity = 128,
  ) {}

  push(input: RemoteInput, revision?: number): void {
    if (this.stopped) return;
    if (input.type === "release_all") this.queue = [{ input }];
    else if (
      input.type === "pointer_move" &&
      this.queue[this.queue.length - 1]?.input.type === "pointer_move"
    )
      this.queue[this.queue.length - 1] = { input, revision };
    else if (this.queue.length >= this.capacity) {
      this.queue = [{ input: { type: "release_all" } }];
      this.onError(new Error("输入响应较慢，已释放键鼠；请稍候再操作"));
    } else this.queue.push({ input, revision });
    void this.flush();
  }

  stop(): void {
    this.stopped = true;
    this.queue = [];
  }

  private async flush(): Promise<void> {
    if (this.running) return;
    this.running = true;
    try {
      while (!this.stopped && this.queue.length) {
        const { input, revision } = this.queue.shift()!;
        try {
          await this.send(input, revision);
        } catch (error) {
          this.queue = [];
          if (input.type !== "release_all") {
            try {
              await this.send({ type: "release_all" });
            } catch {
              /* The host also releases input when transport ends. */
            }
          }
          this.onError(error);
          break;
        }
      }
    } finally {
      this.running = false;
    }
  }
}
