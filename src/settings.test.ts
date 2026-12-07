import { describe, expect, it } from "vitest";
import { mergeSettingsDraft, syncSettingsDraft } from "./settings";
import type { Settings } from "./types";

const baseline: Settings = {
  device_name: "本机",
  download_dir: "/Downloads/FileMaster",
  listen_port: 39871,
  receive_enabled: true,
  receive_notifications: true,
  public_ip_enabled: true,
  autostart: false,
};

describe("settings changes from more than one surface", () => {
  it("saves the completion reminder preference without overwriting a fresh receive toggle", () => {
    const latest = { ...baseline, receive_enabled: false };
    const draft = { ...baseline, receive_notifications: false };
    expect(mergeSettingsDraft(latest, baseline, draft)).toEqual({
      ...latest,
      receive_notifications: false,
    });
    const synced = syncSettingsDraft(
      { ...baseline, receive_notifications: false },
      { baseline, draft: { ...baseline, device_name: "新名称" } },
    );
    expect(synced.draft.receive_notifications).toBe(false);
    expect(synced.draft.device_name).toBe("新名称");
  });

  it("shows a tray receive change and lets the user save the opposite value", () => {
    const opened = { ...baseline, receive_enabled: false };
    const latest = { ...opened, receive_enabled: true };
    const synced = syncSettingsDraft(latest, {
      baseline: opened,
      draft: opened,
    });

    expect(synced.draft.receive_enabled).toBe(true);
    expect(synced.draft).toEqual(synced.baseline);
    const edited = { ...synced.draft, receive_enabled: false };
    expect(edited).not.toEqual(synced.baseline);
    expect(
      mergeSettingsDraft(latest, synced.baseline, edited).receive_enabled,
    ).toBe(false);
    expect(opened.receive_enabled).toBe(false);
  });

  it("keeps an unfinished edit while successive snapshots update untouched fields", () => {
    const edited = { ...baseline, device_name: "正在输入的名称" };
    const first = syncSettingsDraft(
      { ...baseline, receive_enabled: false, device_name: "后台名称" },
      { baseline, draft: edited },
    );
    const second = syncSettingsDraft(
      { ...first.baseline, receive_enabled: true, autostart: true },
      first,
    );

    expect(second.draft.device_name).toBe("正在输入的名称");
    expect(second.draft.receive_enabled).toBe(true);
    expect(second.draft.autostart).toBe(true);
    expect(second.baseline.device_name).toBe("后台名称");
    expect(edited.autostart).toBe(false);
  });

  it("follows external changes again after the user reverts an edit", () => {
    const latest = { ...baseline, device_name: "后台名称" };
    const synced = syncSettingsDraft(latest, {
      baseline,
      draft: { ...baseline, device_name: "未保存名称" },
    });
    const reverted = {
      ...synced,
      draft: { ...synced.draft, device_name: "后台名称" },
    };
    const next = syncSettingsDraft(
      { ...latest, device_name: "新后台名称" },
      reverted,
    );

    expect(next.draft.device_name).toBe("新后台名称");
    expect(next.draft).toEqual(next.baseline);
  });

  it("adopts new tray changes after a successful save establishes a new baseline", () => {
    const saved = {
      ...baseline,
      device_name: "办公电脑",
      receive_enabled: false,
    };
    const next = syncSettingsDraft(
      { ...saved, receive_enabled: true },
      { baseline: saved, draft: saved },
    );

    expect(next.draft.device_name).toBe("办公电脑");
    expect(next.draft.receive_enabled).toBe(true);
    expect(next.draft).toEqual(next.baseline);
  });

  it("preserves a tray receive toggle and OS autostart change when only renaming", () => {
    const latest = { ...baseline, receive_enabled: false, autostart: true };
    const draft = { ...baseline, device_name: "办公电脑" };
    expect(mergeSettingsDraft(latest, baseline, draft)).toEqual({
      ...latest,
      device_name: "办公电脑",
    });
    expect(latest.device_name).toBe("本机");
    expect(draft.receive_enabled).toBe(true);
  });

  it("applies explicitly changed fields while preserving untouched fresh values", () => {
    const latest = { ...baseline, device_name: "系统名称", listen_port: 39872 };
    const draft = {
      ...baseline,
      receive_enabled: false,
      public_ip_enabled: false,
    };
    expect(mergeSettingsDraft(latest, baseline, draft)).toEqual({
      ...latest,
      receive_enabled: false,
      public_ip_enabled: false,
    });
  });

  it("uses the last successful save as the next baseline", () => {
    const saved = mergeSettingsDraft(
      { ...baseline, receive_enabled: false },
      baseline,
      { ...baseline, device_name: "办公电脑" },
    );
    const latest = { ...saved, receive_enabled: true };
    const draft = { ...saved, download_dir: "/Shared/Received" };
    expect(mergeSettingsDraft(latest, saved, draft)).toEqual({
      ...latest,
      download_dir: "/Shared/Received",
    });
  });
});
