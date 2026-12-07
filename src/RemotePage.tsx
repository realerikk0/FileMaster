import { useState } from "react";
import { Check, CircleAlert, Monitor, ShieldCheck, Unplug } from "lucide-react";
import { command, desktop, errorMessage } from "./bridge";
import { canEnableRemote, remoteParticipants, remoteSessions } from "./remote";
import { RemoteActivity } from "./RemoteParticipants";
import type { RemoteStatus } from "./types";

interface RemoteProps {
  status: RemoteStatus | null;
  statusError: string | null;
  refresh: () => Promise<void>;
}

export function RemoteSessionBanner({
  status,
  statusError,
  refresh,
}: RemoteProps) {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const sessions = remoteSessions(status);
  const session = sessions[0];
  if (!session) return null;
  const collaborative = sessions.some((item) => item.collaboration);
  const hosting = session.role === "host";
  return (
    <div className="remote-session-banner" role="status">
      <Monitor size={18} />
      <div>
        <strong>
          {hosting
            ? collaborative
              ? `本机远程协作中 · ${sessions.length}/${status?.max_participants ?? 4} 台已连接`
              : "本机正在被远程控制"
            : "远程控制已连接"}
        </strong>
        {collaborative ? (
          <RemoteActivity participants={remoteParticipants(sessions)} />
        ) : (
          <span>
            {session.peer_name} · {session.peer_address}
          </span>
        )}
        {(statusError || error) && (
          <span className="remote-inline-error">{statusError || error}</span>
        )}
      </div>
      <button
        className="button danger"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          try {
            await command("disconnect_remote", {
              id: hosting ? null : session.id,
            });
            await refresh();
          } catch (failure) {
            setError(errorMessage(failure));
          } finally {
            setBusy(false);
          }
        }}
      >
        <Unplug size={15} />
        {busy ? "正在断开…" : hosting ? "全部断开" : "立即断开"}
      </button>
    </div>
  );
}

export function RemotePage({ status, statusError, refresh }: RemoteProps) {
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<{
    text: string;
    error: boolean;
  } | null>(null);
  const run = async (
    name: string,
    action: () => Promise<unknown>,
    success?: string,
  ) => {
    if (busy) return;
    setBusy(name);
    setMessage(null);
    try {
      await action();
      await refresh();
      if (success) setMessage({ text: success, error: false });
    } catch (error) {
      setMessage({ text: errorMessage(error), error: true });
    } finally {
      setBusy(null);
    }
  };
  const disabled = !desktop || !!busy;
  const permissions = status?.permissions;
  const sessions = remoteSessions(status);
  const hostedSessions = sessions.filter((session) => session.role === "host");

  return (
    <div className="remote-page">
      <div className="page-heading">
        <div>
          <h2>远程控制设置</h2>
          <p className="page-description">
            管理本机的远控权限。控制其他电脑请使用聊天输入框下方的远控按钮。
          </p>
        </div>
        <div className="heading-symbol" aria-hidden="true">
          <Monitor size={28} />
        </div>
      </div>
      {sessions.filter(s=>s.role==="controller").map(s=><button key={s.id} className="button secondary" data-testid="return-remote-viewer" onClick={()=>void command("show_remote_window",{id:s.id}).catch(e=>setMessage({error:true,text:errorMessage(e)}))}>返回 {s.peer_name} 的远控窗口</button>)}
      {!desktop && (
        <p className="remote-notice">
          网页预览仅展示界面；请在 FileMaster 桌面端使用远控。
        </p>
      )}
      {(statusError || status?.error) && (
        <div className="remote-feedback error" role="alert">
          <CircleAlert size={16} />
          <span>{statusError || status?.error}</span>
          <button className="text-button" onClick={() => void refresh()}>
            重试检查
          </button>
        </div>
      )}
      {message && (
        <div
          className={`remote-feedback ${message.error ? "error" : "success"}`}
          role={message.error ? "alert" : "status"}
        >
          {message.error ? <CircleAlert size={16} /> : <Check size={16} />}
          <span>{message.text}</span>
        </div>
      )}

      <section
        className="settings-section remote-section"
        aria-labelledby="remote-host-title"
      >
        <h2 id="remote-host-title">
          <ShieldCheck size={17} />
          允许控制本机
        </h2>
        <p className="remote-notice">
          最多允许 {status?.max_participants ?? 4} 台电脑同时观看与操作。
          所有成员共享本机鼠标、输入焦点与剪贴板，操作时会显示设备名称和地址。
        </p>
        <label className="toggle-row">
          <span>
            <strong>允许远程控制本机</strong>
            <small>
              开启后，已通过验证码配对的电脑可直接控制本机。升级保留的旧设备需先重新验证。
              电脑须保持登录、未锁屏，且 FileMaster 正在运行。
            </small>
          </span>
          <input
            type="checkbox"
            checked={status?.enabled ?? false}
            disabled={
              disabled ||
              !!statusError ||
              (!status?.enabled && !canEnableRemote(status))
            }
            onChange={(event) => {
              const enabled = event.target.checked;
              void run(
                "enable",
                () => command("set_remote_enabled", { enabled }),
                enabled ? "已开启本机远控" : "已关闭本机远控并断开会话",
              );
            }}
          />
          <span className="toggle-track" aria-hidden="true" />
        </label>
        {hostedSessions.length > 0 && (
          <section className="remote-host-members" aria-label="已连接的控制端">
            <div className="remote-host-members-heading">
              <h3>
                已连接 {hostedSessions.length} / {status?.max_participants ?? 4}{" "}
                台
              </h3>
              <button
                className="button danger"
                disabled={disabled}
                onClick={() =>
                  void run(
                    "disconnect-all",
                    () => command("disconnect_remote", { id: null }),
                    "已断开所有远控连接",
                  )
                }
              >
                全部断开
              </button>
            </div>
            <ul>
              {hostedSessions.map((session) => (
                <li key={session.id}>
                  <div>
                    <strong>{session.peer_name}</strong>
                    <span>
                      {session.peer_address} ·{" "}
                      {session.state === "active" ? "已连接" : "连接中"}
                      {session.participants?.some(
                        (participant) =>
                          participant.id === session.peer_device_id &&
                          participant.active,
                      )
                        ? " · 正在操作"
                        : ""}
                    </span>
                  </div>
                  <button
                    className="button quiet"
                    disabled={disabled}
                    aria-label={`断开 ${session.peer_name} · ${session.peer_address}`}
                    onClick={() =>
                      void run(
                        `disconnect-${session.id}`,
                        () => command("disconnect_remote", { id: session.id }),
                        `已断开 ${session.peer_name} · ${session.peer_address}`,
                      )
                    }
                  >
                    断开
                  </button>
                </li>
              ))}
            </ul>
            {hostedSessions.some((session) => session.collaboration) && (
              <RemoteActivity
                participants={remoteParticipants(hostedSessions)}
              />
            )}
          </section>
        )}
        <div className="remote-permissions">
          <Permission label="原生被控支持" ok={permissions?.supported} />
          <Permission label="屏幕录制权限" ok={permissions?.screen_recording} />
          <Permission label="辅助功能权限" ok={permissions?.accessibility} />
          <Permission label="已登录且未锁屏" ok={permissions?.session_active} />
        </div>
        {permissions?.error && (
          <p className="remote-inline-error">{permissions.error}</p>
        )}
        <div className="remote-actions">
          <button
            className="button secondary"
            disabled={disabled}
            onClick={() =>
              void run(
                "permissions",
                () => command("request_remote_permissions"),
                "请在系统设置完成授权，再重新检查。部分系统需要重启 FileMaster。",
              )
            }
          >
            权限与系统设置
          </button>
          <button
            className="button quiet"
            disabled={disabled}
            onClick={() => void refresh()}
          >
            重新检查
          </button>
        </div>
        <p className="field-hint">
          Windows 10 / 11 或 macOS 13+ 可被控制；macOS 12
          可作为控制端。登录后自启可在偏好设置中开启。
        </p>
      </section>
    </div>
  );
}

function Permission({ label, ok }: { label: string; ok?: boolean }) {
  return (
    <div className={ok ? "permission-ready" : "permission-pending"}>
      {ok ? <Check size={14} /> : <CircleAlert size={14} />}
      <span>{label}</span>
      <small>{ok === undefined ? "待检查" : ok ? "就绪" : "未就绪"}</small>
    </div>
  );
}
