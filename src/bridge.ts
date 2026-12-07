import { invoke, isTauri } from "@tauri-apps/api/core";
import type { Snapshot } from "./types";

export const desktop = isTauri();
export const previewSnapshot: Snapshot = {
  settings: {
    device_name: "本机",
    download_dir: "",
    listen_port: 39871,
    receive_enabled: true,
    receive_notifications: true,
    public_ip_enabled: false,
    autostart: false,
  },
  identity: { device_id: "", fingerprint: "" },
  interfaces: [],
  public_ip: null,
  peer: null,
  devices: [],
  tasks: [],
  timeline_sequence: 0,
  selection: null,
  preparing: false,
  preparation_error: null,
  server_error: null,
};
export async function command<T = void>(
  name: string,
  args?: Record<string, unknown>,
): Promise<T> {
  if (!desktop) throw new Error("请在 FileMaster 桌面端使用此功能");
  return invoke<T>(name, args);
}
export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "操作失败，请重试";
}
