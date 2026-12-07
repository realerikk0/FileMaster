import { describe, expect, it, vi } from "vitest";
import {
  chatTextError,
  createOperationId,
  conversationItems,
  dropInsideConversation,
  mergeById,
  mergeMessages,
  MAX_CHAT_BYTES,
} from "./chat";
import type { ChatMessage, TaskView } from "./types";

describe("conversation boundaries", () => {
  it("counts UTF-8 bytes without altering a multi-line draft", () => {
    expect(chatTextError(" \n\t")).toBe("请输入消息");
    expect(chatTextError("你好\n世界 😀")).toBeNull();
    expect(chatTextError("a".repeat(MAX_CHAT_BYTES))).toBeNull();
    expect(chatTextError("a".repeat(MAX_CHAT_BYTES - 1) + "你")).toContain(
      "64 KiB",
    );
  });
  it("only accepts a native file drop over the selected conversation, including Retina", () => {
    const rect = { left: 260, top: 60, right: 1000, bottom: 840 };
    expect(dropInsideConversation({ x: 600, y: 200 }, rect, 2)).toBe(true);
    expect(dropInsideConversation({ x: 400, y: 200 }, rect, 2)).toBe(false);
    expect(dropInsideConversation({ x: 2100, y: 200 }, rect, 2)).toBe(false);
    expect(dropInsideConversation({ x: 600, y: 200 }, null, 2)).toBe(false);
  });
  it("merges poll updates without duplicating earlier pages or transfer bubbles", () => {
    const message = {
      id: "a",
      sequence: 2,
      created_at: 2,
      state: "sending",
      direction: "send",
      peer_device_id: "peer",
    } as ChatMessage;
    const acknowledged = { ...message, state: "sent" } as ChatMessage;
    const messages = mergeById([message], [acknowledged]);
    expect(messages).toEqual([acknowledged]);
    const task = { id: "a", sequence: 1, created_at: 1 } as TaskView;
    expect(conversationItems(messages, [task]).map((item) => item.id)).toEqual([
      "transfer:a",
      "message:send:a",
    ]);
  });
});

it("generates UUID v4 without requiring crypto.randomUUID on early macOS 12", () => {
  vi.stubGlobal("crypto", {
    getRandomValues: (bytes: Uint8Array) => {
      for (let index = 0; index < bytes.length; index++) bytes[index] = index;
      return bytes;
    },
  });
  try {
    expect(createOperationId()).toBe("00010203-0405-4607-8809-0a0b0c0d0e0f");
  } finally {
    vi.unstubAllGlobals();
  }
});

it("preserves the same UUID in both directions and sorts with backend cursor keys", () => {
  const sent = {
    id: "same",
    sequence: 1,
    peer_device_id: "peer",
    direction: "send",
    text: "outgoing",
    state: "sending",
    created_at: 1,
    error: null,
  } as ChatMessage;
  const received = {
    ...sent,
    sequence: 2,
    direction: "receive",
    text: "incoming",
    state: "received",
  } as ChatMessage;
  const ack = { ...sent, state: "sent" } as ChatMessage;
  const merged = mergeMessages([sent, received], [ack]);
  expect(merged).toHaveLength(2);
  expect(merged.find((message) => message.direction === "receive")?.text).toBe(
    "incoming",
  );
  expect(merged.find((message) => message.direction === "send")?.state).toBe(
    "sent",
  );
  const task = { id: "same", sequence: 3, created_at: 1 } as TaskView;
  expect(conversationItems(merged, [task]).map((item) => item.id)).toEqual([
    "message:send:same",
    "message:receive:same",
    "transfer:same",
  ]);
});

it("keeps insertion order across same-second replies, random UUIDs and clock rollback", () => {
  const message: ChatMessage = {
    id: "f0000000-0000-4000-8000-000000000001",
    sequence: 10,
    peer_device_id: "peer",
    direction: "send",
    text: "question",
    state: "sent",
    created_at: 100,
    error: null,
  };
  const reply: ChatMessage = {
    ...message, id: "a0000000-0000-4000-8000-000000000002",
    sequence: 11, direction: "receive", state: "received", text: "reply",
  };
  const followup = { ...message, id: "00000000-0000-4000-8000-000000000003", sequence: 13, created_at: 99 };
  const file = { id: "file", sequence: 12, created_at: 100 } as TaskView;
  expect(conversationItems([followup, reply, message], [file]).map((item) => item.sequence))
    .toEqual([10, 11, 12, 13]);
});

it("does not restore a historical retry error from a poll started before its ACK", () => {
  const failed: ChatMessage = {
    id: "old", sequence: 1, peer_device_id: "peer", direction: "send",
    text: "retry", state: "failed", created_at: 1, error: "offline",
  };
  const acknowledged: ChatMessage = { ...failed, state: "sent", error: null };
  const updated = mergeMessages([failed], [acknowledged]);
  expect(mergeMessages(updated, [failed])).toEqual([acknowledged]);
});
