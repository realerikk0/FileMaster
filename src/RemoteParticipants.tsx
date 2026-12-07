import type { CSSProperties } from "react";
import { Users } from "lucide-react";
import { participantColor } from "./remote";
import type { RemoteParticipant } from "./types";

export function RemoteActivity({
  participants,
}: {
  participants: RemoteParticipant[];
}) {
  const active = participants.filter((participant) => participant.active);
  return (
    <div
      className="remote-activity"
      role="status"
      aria-live="polite"
      aria-atomic="true"
    >
      <span>{active.length ? "正在操作：" : "当前无人操作"}</span>
      {active.map((participant) => (
        <Participant key={participant.id} participant={participant} />
      ))}
    </div>
  );
}

export function RemoteParticipants({
  participants,
}: {
  participants: RemoteParticipant[];
}) {
  return (
    <section className="remote-collaboration" aria-label="远程协作成员">
      <div className="remote-participants">
        <span className="remote-participants-label">
          <Users size={14} /> 在线 {participants.length} 台
        </span>
        {participants.map((participant) => (
          <Participant key={participant.id} participant={participant} />
        ))}
      </div>
      <RemoteActivity participants={participants} />
      <p>所有成员均可操作，共享同一个鼠标与输入焦点。操作提示保留约 3 秒。</p>
    </section>
  );
}

function Participant({ participant }: { participant: RemoteParticipant }) {
  return (
    <span
      className="remote-participant"
      style={
        { "--participant-color": participantColor(participant.id) } as CSSProperties
      }
    >
      <i aria-hidden="true" />
      <span>
        {participant.name} · {participant.address}
      </span>
    </span>
  );
}
