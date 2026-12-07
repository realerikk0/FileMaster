import { useState } from "react";
import { Users, Unplug } from "lucide-react";
import { command, errorMessage } from "./bridge";
import { RemoteActivity } from "./RemoteParticipants";
import { remoteParticipants, remoteSessions } from "./remote";
import { useRemoteStatus } from "./useRemoteStatus";

export function RemoteActivityWindow() {
  const { status, error: statusError, refresh } = useRemoteStatus();
  const sessions = remoteSessions(status).filter(
    (session) => session.role === "host",
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <main className="remote-activity-window">
      <header>
        <strong data-tauri-drag-region title="拖动可移动状态窗口">
          <Users size={15} data-tauri-drag-region />
          <span data-tauri-drag-region>
            协同远控 · {sessions.length} 台已连接
          </span>
        </strong>
        <button
          className="button danger"
          disabled={busy || !sessions.length}
          onClick={async () => {
            setBusy(true);
            setError(null);
            try {
              await command("disconnect_remote", { id: null });
              await refresh();
            } catch (failure) {
              setError(errorMessage(failure));
            } finally {
              setBusy(false);
            }
          }}
        >
          <Unplug size={13} /> {busy ? "断开中…" : "全部断开"}
        </button>
      </header>
      <RemoteActivity participants={remoteParticipants(sessions)} />
      <p>所有成员共享本机鼠标与输入焦点 · 操作提示保留约 3 秒</p>
      {(statusError || error) && (
        <p className="remote-inline-error" role="alert">
          {statusError || error}
        </p>
      )}
    </main>
  );
}
