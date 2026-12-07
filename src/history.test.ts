import { describe, expect, it } from "vitest";
import { historyTasks, isTerminalTask, pageItems } from "./history";
import type { TaskState, TaskView } from "./types";

const task = (
  id: string,
  state: TaskState,
  extra: Partial<TaskView> = {},
): TaskView => ({
  id,
  sequence: 1,
  state,
  direction: "send",
  name: "工程资料",
  peer_name: "设计电脑",
  peer_device_id: "test-peer",
  peer_address: "192.0.2.12:39871",
  total_bytes: 300,
  completed_bytes: 300,
  file_count: 2,
  created_at: 100,
  updated_at: 150,
  finished_at: 200,
  error: null,
  target_dir: null,
  speed_bps: 0,
  eta_seconds: null,
  ...extra,
});

describe("finished transfer history", () => {
  it("keeps paused, interrupted and verifying transfers out of clearable history", () => {
    const active: TaskState[] = [
      "preparing",
      "queued",
      "transferring",
      "paused",
      "waiting",
      "verifying",
    ];
    for (const state of active) expect(isTerminalTask({ state })).toBe(false);
    const tasks = [
      ...active.map((state) => task(state, state)),
      task("ok", "completed"),
      task("bad", "failed"),
      task("stop", "cancelled"),
    ];
    expect(new Set(historyTasks(tasks).map((item) => item.id))).toEqual(
      new Set(["ok", "bad", "stop"]),
    );
  });
  it("combines case-insensitive task/device/address search with direction and result", () => {
    const tasks = [
      task("1", "completed", { name: "CAD.zip" }),
      task("2", "failed", { direction: "receive", peer_name: "Windows-PC" }),
      task("3", "failed", { peer_address: "198.51.100.9:39871" }),
    ];
    expect(historyTasks(tasks, " cad ").map((item) => item.id)).toEqual(["1"]);
    expect(
      historyTasks(tasks, "windows", "receive", "failed").map(
        (item) => item.id,
      ),
    ).toEqual(["2"]);
    expect(
      historyTasks(tasks, "198.51.100.9", "send", "failed").map((item) => item.id),
    ).toEqual(["3"]);
    expect(historyTasks(tasks, "Windows", "send")).toEqual([]);
  });
  it("sorts latest completion first while preserving the missing completion time of old records", () => {
    const tasks = [
      task("old", "completed", { finished_at: null, updated_at: 170 }),
      task("new", "cancelled", { finished_at: 500 }),
      task("middle", "failed", { finished_at: 220 }),
    ];
    expect(historyTasks(tasks).map((item) => item.id)).toEqual([
      "new",
      "middle",
      "old",
    ]);
    expect(tasks[0].finished_at).toBeNull();
  });
  it("bounds a large manifest and clamps the page after records are removed", () => {
    const entries = Array.from({ length: 10_001 }, (_, i) => i);
    const current = pageItems(entries, 2, 50);
    expect(current.items).toEqual(entries.slice(50, 100));
    expect(current.pages).toBe(201);
    expect(pageItems(entries.slice(0, 4), 9, 50)).toEqual({
      items: [0, 1, 2, 3],
      page: 1,
      pages: 1,
    });
    expect(pageItems([], 9, 20)).toEqual({ items: [], page: 1, pages: 1 });
  });
});
