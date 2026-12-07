import { McpSettings } from "./McpSettings";
import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import {
  Settings2,
  FolderOpen,
  CircleAlert,
  LoaderCircle,
  Check,
} from "lucide-react";
import { syncSettingsDraft } from "./settings";
import type { Settings } from "./types";
export type SettingsSaveResult = { settings: Settings; portChanged: boolean };

export function SettingsPage({
  initial,
  disabled,
  busy,
  onSave,
  onPick,
}: {
  initial: Settings;
  disabled: boolean;
  busy: boolean;
  onSave: (
    draft: Settings,
    baseline: Settings,
  ) => Promise<SettingsSaveResult | null>;
  onPick: () => Promise<string | null>;
}) {
  const [form, setForm] = useState({ baseline: initial, draft: initial });
  const { draft: settings, baseline: saved } = form;
  const [savedPortChanged, setSavedPortChanged] = useState(false);
  useEffect(() => {
    setForm((current) => syncSettingsDraft(initial, current));
  }, [initial]);
  const changed = JSON.stringify(settings) !== JSON.stringify(saved);
  const set = <K extends keyof Settings>(key: K, value: Settings[K]) =>
    setForm((current) => ({
      ...current,
      draft: { ...current.draft, [key]: value },
    }));
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const result = await onSave(settings, saved);
    if (result) {
      setSavedPortChanged((previous) => previous || result.portChanged);
      setForm({ baseline: result.settings, draft: result.settings });
    }
  };
  return (
    <>
      <div className="page-heading">
        <div>
          <h2>偏好设置</h2>
          <p className="page-description">管理本机身份、接收位置与连接方式。</p>
        </div>
        <Settings2 className="page-symbol" size={34} />
      </div>
      <form className="settings-form" onSubmit={(event) => void submit(event)}>
        <fieldset disabled={disabled || busy}>
          <section className="settings-section">
            <h2>设备与文件</h2>
            <label className="form-field">
              <span>设备名称</span>
              <input
                value={settings.device_name}
                onChange={(event) => set("device_name", event.target.value)}
                maxLength={80}
                required
              />
              <small>其他设备连接时看到的名称。</small>
            </label>
            <label className="form-field">
              <span>接收位置</span>
              <div className="path-input">
                <input
                  value={settings.download_dir}
                  onChange={(event) => set("download_dir", event.target.value)}
                  required
                  placeholder="下载 / FileMaster"
                />
                <button
                  className="button secondary"
                  type="button"
                  onClick={async () => {
                    const path = await onPick();
                    if (path) set("download_dir", path);
                  }}
                >
                  <FolderOpen size={16} />
                  浏览
                </button>
              </div>
              <small>每批传输保存到独立目录，避免覆盖已有文件。</small>
            </label>
            <Toggle
              label="接收完成提醒"
              description="每批文件接收完成后提醒，可直接打开保存位置。"
              checked={settings.receive_notifications}
              onChange={(value) => set("receive_notifications", value)}
            />
          </section>
          <section className="settings-section">
            <h2>网络与启动</h2>
            <label className="form-field short-field">
              <span>监听端口</span>
              <input
                type="number"
                min={1}
                max={65535}
                required
                value={settings.listen_port}
                onChange={(event) =>
                  set("listen_port", Number(event.target.value))
                }
              />
              <small>修改后重启应用生效。防火墙需允许此 TCP 端口。</small>
            </label>
            <Toggle
              label="显示公网出口 IP"
              description="默认关闭。开启后通过 ipify 查询公网出口地址。"
              checked={settings.public_ip_enabled}
              onChange={(value) => set("public_ip_enabled", value)}
            />
            <Toggle
              label="开机时启动 FileMaster"
              description="登录系统后自动启动，默认关闭。"
              checked={settings.autostart}
              onChange={(value) => set("autostart", value)}
            />
          </section>
          {savedPortChanged && (
            <p className="restart-note">
              <CircleAlert size={15} />
              监听端口已修改，请重启 FileMaster。
            </p>
          )}
          <div className="settings-footer">
            <span>
              {disabled
                ? "设置在桌面端可编辑"
                : changed
                  ? "有尚未保存的修改"
                  : "设置已是最新"}
            </span>
            <button
              type="submit"
              className="button primary"
              disabled={disabled || busy || !changed}
            >
              {busy ? (
                <LoaderCircle className="spin" size={16} />
              ) : (
                <Check size={16} />
              )}
              保存设置
            </button>
          </div>
        </fieldset>
      </form>
      <McpSettings />
    </>
  );
}
function Toggle({
  label,
  description,
  checked,
  onChange,
}: {
  label: string;
  description: string;
  checked: boolean;
  onChange: (value: boolean) => void;
}) {
  return (
    <label className="toggle-row">
      <span>
        <strong>{label}</strong>
        <small>{description}</small>
      </span>
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="toggle-track" aria-hidden="true" />
    </label>
  );
}
