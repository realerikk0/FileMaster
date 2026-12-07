import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { RemoteActivityWindow } from "./RemoteActivity";
import { RemotePage, RemoteSessionBanner } from "./RemotePage";
import { RemoteActivity, RemoteParticipants } from "./RemoteParticipants";
import { RemoteViewer } from "./RemoteViewer";
import { participantColor, remoteParticipants, remoteSessions } from "./remote";
import type { RemoteParticipant, RemoteSession, RemoteStatus } from "./types";

const current = vi.hoisted(() => ({ status: null as RemoteStatus | null }));
vi.mock("./bridge", () => ({ desktop: true, command: vi.fn(), errorMessage: String }));
vi.mock("./useRemoteStatus", () => ({
  useRemoteStatus: () => ({ status: current.status, error: null, refresh: async () => {} }),
}));

const participants: RemoteParticipant[] = [
  { id: "device-a", name: "同事的电脑", address: "192.0.2.11", active: true },
  { id: "device-b", name: "同事的电脑", address: "192.0.2.12", active: true },
  { id: "device-c", name: "观察者", address: "192.0.2.13", active: false },
];

function session(id: string, index = 0): RemoteSession {
  const participant = participants[index];
  return {
    id,
    role: "host",
    peer_device_id: participant.id,
    peer_name: participant.name,
    peer_address: participant.address,
    displays: [],
    display_id: "main",
    state: "active",
    started_at: 0,
    collaboration: true,
    participants,
  };
}

function status(sessions: RemoteSession[]): RemoteStatus {
  return {
    enabled: true,
    configured: true,
    available: true,
    permissions: { supported: true, screen_recording: true, accessibility: true, session_active: true, error: null },
    session: null,
    sessions,
    max_participants: 4,
    error: null,
  };
}

describe("remote collaboration status", () => {
  it("prefers the full session list, including an empty list, and supports legacy status", () => {
    const first = session("first");
    const second = session("second", 1);
    expect(remoteSessions({ ...status([first, second]), session: first })).toEqual([first, second]);
    expect(remoteSessions({ ...status([]), session: first })).toEqual([]);
    const legacy = status([]);
    delete legacy.sessions;
    legacy.session = first;
    expect(remoteSessions(legacy)).toEqual([first]);
    expect(remoteSessions(null)).toEqual([]);
  });

  it("deduplicates a shared roster by authenticated device ID, keeping simultaneous operators", () => {
    const roster = remoteParticipants([session("first"), session("second", 1)]);
    expect(roster).toEqual(participants);
    const markup = renderToStaticMarkup(createElement(RemoteActivity, { participants: roster }));
    expect(markup).toContain("正在操作：");
    expect(markup).toContain("192.0.2.11");
    expect(markup).toContain("192.0.2.12");
    expect(markup).not.toContain("192.0.2.13");
    expect(participantColor("device-a")).toBe(participantColor([...participants].reverse()[2].id));
    expect(participantColor("device-a")).not.toBe(participantColor("device-b"));
  });

  it("shows idle viewers in the roster and escapes remote device names", () => {
    const idle = participants.map((participant) => ({ ...participant, active: false }));
    idle[0].name = "<script>untrusted</script>";
    const markup = renderToStaticMarkup(createElement(RemoteParticipants, { participants: idle }));
    expect(markup).toContain("在线 3 台");
    expect(markup).toContain("当前无人操作");
    expect(markup).toContain("192.0.2.13");
    expect(markup).toContain("&lt;script&gt;untrusted&lt;/script&gt;");
    expect(markup).not.toContain("<script>");
  });

  it("lists every incoming connection with individual disconnect controls and a global exit", () => {
    const remoteStatus = status([session("first"), session("second", 1)]);
    const props = { status: remoteStatus, statusError: null, refresh: async () => {} };
    const banner = renderToStaticMarkup(createElement(RemoteSessionBanner, props));
    expect(banner).toContain("本机远程协作中 · 2/4 台已连接");
    expect(banner).toContain("全部断开");
    const page = renderToStaticMarkup(createElement(RemotePage, props));
    expect(page).toContain('aria-label="断开 同事的电脑 · 192.0.2.11"');
    expect(page).toContain('aria-label="断开 同事的电脑 · 192.0.2.12"');
    expect(page).toContain("正在操作");
  });

  it("selects the requested viewer session from the full list and displays nonfatal notices", () => {
    const target = { ...session("viewer", 1), role: "controller" as const, peer_name: "目标电脑", notice: "其他成员正在拖动，请稍后粘贴" };
    current.status = status([session("first"), target]);
    const markup = renderToStaticMarkup(createElement(RemoteViewer, { id: "viewer" }));
    expect(markup).toContain("目标电脑");
    expect(markup).toContain("远程协作成员");
    expect(markup).toContain("其他成员正在拖动，请稍后粘贴");
    expect(markup).not.toContain("远程控制已结束");
    expect(markup).toContain("已连接");
  });

  it("keeps legacy viewers in ordinary single-session mode", () => {
    const legacy = session("legacy");
    delete legacy.collaboration;
    delete legacy.participants;
    current.status = { ...status([]), sessions: undefined, session: { ...legacy, role: "controller" } };
    const markup = renderToStaticMarkup(createElement(RemoteViewer, { id: "legacy" }));
    expect(markup).toContain("已连接");
    expect(markup).not.toContain("远程协作成员");
  });

  it("keeps the host activity window scoped to incoming connections", () => {
    current.status = status([session("first"), session("second", 1)]);
    const markup = renderToStaticMarkup(createElement(RemoteActivityWindow));
    expect(markup).toContain("协同远控 · 2 台已连接");
    expect(markup).toContain("192.0.2.11");
    expect(markup).toContain("192.0.2.12");
    current.status = status([{ ...session("outgoing"), role: "controller" }]);
    const outgoing = renderToStaticMarkup(createElement(RemoteActivityWindow));
    expect(outgoing).toContain("协同远控 · 0 台已连接");
    expect(outgoing).not.toContain("192.0.2.11");
  });
});
