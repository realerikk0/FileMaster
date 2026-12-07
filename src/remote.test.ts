import { describe, expect, it } from "vitest";
import {
  canEnableRemote,
  frameSizeUpdater,
  imagePoint,
  parseRemoteFrame,
  RemoteInputQueue,
  supportedKey,
} from "./remote";
import type { RemoteInput, RemoteStatus } from "./types";

describe("remote connection requirements", () => {
  it("requires an available native backend and every host permission without a password", () => {
    const status: RemoteStatus = {
      enabled: false,
      configured: true,
      available: true,
      error: null,
      session: null,
      permissions: {
        supported: true,
        screen_recording: true,
        accessibility: true,
        session_active: true,
        error: null,
      },
    };
    expect(canEnableRemote(status)).toBe(true);
    expect(canEnableRemote(null)).toBe(false);
    expect(canEnableRemote({ ...status, configured: false })).toBe(true);
    expect(canEnableRemote({ ...status, available: false })).toBe(false);
    for (const permission of [
      "supported",
      "screen_recording",
      "accessibility",
      "session_active",
    ] as const)
      expect(
        canEnableRemote({
          ...status,
          permissions: { ...status.permissions, [permission]: false },
        }),
      ).toBe(false);
  });
});

describe("screen coordinates", () => {
  it("keeps frame dimensions when React applies the update after bitmap disposal", () => {
    const bitmap = {
      width: 1920,
      height: 1080,
      close() {
        this.width = 0;
        this.height = 0;
      },
    };
    const update = frameSizeUpdater(bitmap);
    bitmap.close();
    expect(update(null)).toEqual({ width: 1920, height: 1080 });
    const previous = { width: 1920, height: 1080 };
    expect(update(previous)).toBe(previous);
    expect(update({ width: 1080, height: 1920 })).toEqual(previous);
  });

  it("decodes bounded binary frame headers and keeps the displayed revision", () => {
    const bytes = new ArrayBuffer(19);
    const header = new DataView(bytes);
    header.setUint32(4, 27);
    header.setUint32(8, 1920);
    header.setUint32(12, 1080);
    new Uint8Array(bytes, 16).set([0xff, 0xd8, 0xff]);
    const frame = parseRemoteFrame(bytes);
    expect(frame).toMatchObject({ revision: 27, width: 1920, height: 1080 });
    expect(Array.from(frame.jpeg)).toEqual([0xff, 0xd8, 0xff]);
    expect(() => parseRemoteFrame(new ArrayBuffer(16))).toThrow();
    header.setUint32(8, 1921);
    expect(() => parseRemoteFrame(bytes)).toThrow();
    header.setUint32(8, 1920);
    header.setUint32(4, 0);
    expect(() => parseRemoteFrame(bytes)).toThrow();
    header.setUint32(0, 0xffffffff);
    expect(() => parseRemoteFrame(bytes)).toThrow();
  });
  it("excludes horizontal letterboxing for portrait and negative-offset windows", () => {
    const rect = { left: -500, top: 20, width: 800, height: 600 };
    expect(imagePoint(-490, 320, rect, 600, 1200)).toBeNull();
    expect(imagePoint(-100, 320, rect, 600, 1200)).toEqual({ x: 0.5, y: 0.5 });
    expect(imagePoint(-250, 20, rect, 600, 1200)).toEqual({ x: 0, y: 0 });
    expect(imagePoint(50, 620, rect, 600, 1200)).toEqual({ x: 1, y: 1 });
  });
  it("excludes top/bottom margins and maps resized HiDPI screen centers", () => {
    const rect = { left: 100, top: 50, width: 960, height: 700 };
    expect(imagePoint(580, 60, rect, 1920, 1080)).toBeNull();
    expect(imagePoint(580, 400, rect, 1920, 1080)).toEqual({ x: 0.5, y: 0.5 });
    expect(imagePoint(90, 400, rect, 1920, 1080)).toBeNull();
    expect(imagePoint(580, 400, rect, 0, 0)).toBeNull();
    expect(imagePoint(NaN, 400, rect, 1920, 1080)).toBeNull();
  });
  it("recognizes physical shortcut keys and rejects IME/unknown codes", () => {
    for (const key of [
      "KeyC",
      "MetaLeft",
      "ControlRight",
      "ShiftLeft",
      "AltRight",
      "F20",
      "NumpadEnter",
      "ArrowLeft",
    ])
      expect(supportedKey(key)).toBe(true);
    for (const key of [
      "Unidentified",
      "Process",
      "中文",
      "Keyc",
      "F21",
      "F24",
      "F25",
      "ScrollLock",
      "Pause",
      "PrintScreen",
      "ContextMenu",
      "NumpadEqual",
      "",
    ])
      expect(supportedKey(key)).toBe(false);
  });
});

describe("bounded and ordered remote input", () => {
  const drain = () => new Promise((resolve) => setTimeout(resolve, 0));
  it("binds every queued input to the revision visible when the event occurred", async () => {
    const sent: { input: RemoteInput; revision?: number }[] = [];
    let unblock!: () => void;
    const pending = new Promise<void>((resolve) => {
      unblock = resolve;
    });
    const queue = new RemoteInputQueue(
      async (input, revision) => {
        sent.push({ input, revision });
        if (sent.length === 1) await pending;
      },
      () => {},
    );
    let paintedRevision = 1;
    queue.push(
      { type: "key", code: "ControlLeft", down: true },
      paintedRevision,
    );
    queue.push({ type: "key", code: "KeyA", down: true }, paintedRevision);
    paintedRevision = 2;
    queue.push({ type: "key", code: "KeyA", down: false }, paintedRevision);
    unblock();
    await drain();
    expect(sent.map((event) => event.revision)).toEqual([1, 1, 2]);
    queue.push({ type: "release_all" });
    await drain();
    expect(sent[sent.length - 1]).toEqual({
      input: { type: "release_all" },
      revision: undefined,
    });
  });
  it("keeps button edges ordered while coalescing queued pointer movement", async () => {
    const sent: RemoteInput[] = [];
    let unblock!: () => void;
    const pending = new Promise<void>((resolve) => {
      unblock = resolve;
    });
    const queue = new RemoteInputQueue(
      async (input) => {
        sent.push(input);
        if (sent.length === 1) await pending;
      },
      () => {},
    );
    queue.push({ type: "key", code: "ControlLeft", down: true });
    queue.push({ type: "pointer_move", x: 0.1, y: 0.1 });
    queue.push({ type: "pointer_move", x: 0.7, y: 0.7 });
    queue.push({ type: "pointer_button", button: "left", down: true });
    queue.push({ type: "pointer_button", button: "left", down: false });
    queue.push({ type: "key", code: "ControlLeft", down: false });
    unblock();
    await drain();
    expect(sent).toEqual([
      { type: "key", code: "ControlLeft", down: true },
      { type: "pointer_move", x: 0.7, y: 0.7 },
      { type: "pointer_button", button: "left", down: true },
      { type: "pointer_button", button: "left", down: false },
      { type: "key", code: "ControlLeft", down: false },
    ]);
  });
  it("releases held keys when the queue overflows or focus is lost", async () => {
    const sent: RemoteInput[] = [];
    const errors: unknown[] = [];
    let unblock!: () => void;
    const pending = new Promise<void>((resolve) => {
      unblock = resolve;
    });
    const queue = new RemoteInputQueue(
      async (input) => {
        sent.push(input);
        if (sent.length === 1) await pending;
      },
      (error) => errors.push(error),
      2,
    );
    queue.push({ type: "key", code: "ShiftLeft", down: true });
    queue.push({ type: "key", code: "KeyA", down: true });
    queue.push({ type: "key", code: "KeyB", down: true });
    queue.push({ type: "key", code: "KeyC", down: true });
    unblock();
    await drain();
    expect(errors).toHaveLength(1);
    expect(sent).toEqual([
      { type: "key", code: "ShiftLeft", down: true },
      { type: "release_all" },
    ]);
    queue.push({ type: "release_all" });
    await drain();
    expect(sent.at(-1)).toEqual({ type: "release_all" });
  });
  it("attempts release after an input failure and discards pending edges", async () => {
    const sent: RemoteInput[] = [];
    const errors: unknown[] = [];
    const queue = new RemoteInputQueue(
      async (input) => {
        sent.push(input);
        if (input.type === "key") throw new Error("input unavailable");
      },
      (error) => errors.push(error),
    );
    queue.push({ type: "key", code: "AltLeft", down: true });
    queue.push({ type: "key", code: "KeyA", down: true });
    await drain();
    expect(sent).toEqual([
      { type: "key", code: "AltLeft", down: true },
      { type: "release_all" },
    ]);
    expect(errors).toHaveLength(1);
    queue.stop();
    queue.push({ type: "paste" });
    await drain();
    expect(sent).toHaveLength(2);
  });
});
