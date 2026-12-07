import { describe, expect, it } from "vitest";
import { emptyReceiveInbox, receiveInboxReducer } from "./receiveInbox";
import type { ReceiveCompleted } from "./types";

const completion = (id: string): ReceiveCompleted => ({
  id,
  name: `工程资料-${id}`,
  peer_name: "设计电脑",
  file_count: 4,
  total_bytes: 1024,
  target_dir: `/Downloads/FileMaster/${id}`,
});

const receive = (state: typeof emptyReceiveInbox, id: string) =>
  receiveInboxReducer(state, { type: "received", completion: completion(id) });

describe("live receive completion inbox", () => {
  it("shows the actual completion payload once and does not re-alert after dismissal", () => {
    const first = receive(emptyReceiveInbox, "batch-1");
    expect(first.items).toEqual([completion("batch-1")]);
    expect(first.announcement).toEqual(completion("batch-1"));
    expect(receive(first, "batch-1")).toBe(first);
    const dismissed = receiveInboxReducer(first, {
      type: "dismissed",
      id: "batch-1",
    });
    expect(dismissed.items).toEqual([]);
    expect(receive(dismissed, "batch-1")).toBe(dismissed);
  });

  it("keeps a burst of 1000 batches within three cards and bounded deduplication memory", () => {
    let state = emptyReceiveInbox;
    for (let i = 0; i < 1000; i++) state = receive(state, String(i));
    expect(state.items.map((item) => item.id)).toEqual(["999", "998", "997"]);
    expect(state.earlierCount).toBe(997);
    expect(state.recentIds.length).toBeLessThanOrEqual(128);
    expect(state.announcement?.id).toBe("999");
    expect(receive(state, "998")).toBe(state);
  });

  it("dismisses all pending reminders without reappearing on duplicate events", () => {
    let state = emptyReceiveInbox;
    for (let i = 0; i < 4; i++) state = receive(state, String(i));
    const cleared = receiveInboxReducer(state, { type: "cleared" });
    expect(cleared.items).toEqual([]);
    expect(cleared.earlierCount).toBe(0);
    expect(cleared.announcement).toBeNull();
    expect(receive(cleared, "3")).toBe(cleared);
    expect(receive(cleared, "new").items.map((item) => item.id)).toEqual([
      "new",
    ]);
  });
});
