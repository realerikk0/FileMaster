export interface Settings {
  device_name: string;
  download_dir: string;
  listen_port: number;
  receive_enabled?: boolean;
  receive_notifications: boolean;
  public_ip_enabled: boolean;
  autostart: boolean;
}
export interface PeerEndpoint {
  address: string;
  device_id: string;
  fingerprint?: string;
  device_name: string;
}
export interface PeerView {
  peer: PeerEndpoint;
  status: "ready" | "offline" | "incompatible" | "pairing_required" | "unknown";
  error: string | null;
  paired: boolean;
  app_version: string;
  remote_supported: boolean;
  remote_authorized: boolean;
  chat_supported: boolean;
}
export interface DeviceView extends PeerView {
  last_seen: number;
  last_activity: number;
  unread_count: number;
  draft: string;
  last_message: string;
}
export interface ChatMessage {
  id: string;
  sequence: number;
  peer_device_id: string;
  direction: "send" | "receive";
  text: string;
  created_at: number;
  state: "sending" | "sent" | "received" | "failed";
  error: string | null;
}
export interface ConversationPage {
  messages: ChatMessage[];
  tasks: TaskView[];
  next_cursor: string | null;
  read_through: number;
}
export interface PairingCode {
  code: string;
  expires_at: number;
  attempts_remaining: number;
}
export interface AttachmentView {
  entry_id: string;
  name: string;
  kind: "image" | "audio" | "video" | "file";
  path: string | null;
  thumbnail_path: string | null;
  available: boolean;
  error: string | null;
}
export interface ScreenshotPreview {
  id: string;
  peer_device_id: string;
  path: string;
  width: number;
  height: number;
}
export type TaskState =
  | "preparing"
  | "queued"
  | "transferring"
  | "paused"
  | "waiting"
  | "verifying"
  | "completed"
  | "failed"
  | "cancelled";
export interface RemoteReceipt {
  transferId: string; manifestDigest: string; targetDirectory: string; totalBytes: number;
  verifiedAt: number; allVerified: boolean;
  files: {fileId:string;relativePath:string;absolutePath:string;bytes:number;sourceSha256:string;destinationSha256:string;hashesMatch:boolean;verifiedAt:number}[];
}
export interface TaskView {
  remote_receipt?: RemoteReceipt | null;
  id: string;
  sequence: number;
  direction: "send" | "receive";
  state: TaskState;
  name: string;
  peer_name: string;
  peer_address: string;
  peer_device_id: string;
  total_bytes: number;
  completed_bytes: number;
  file_count: number;
  created_at: number;
  updated_at: number;
  finished_at: number | null;
  error: string | null;
  target_dir: string | null;
  speed_bps: number;
  eta_seconds: number | null;
}
export interface SelectionView {
  id: string;
  entries: {
    id: string;
    relative_path: string;
    kind: "file" | "directory";
    size: number;
  }[];
  total_bytes: number;
  file_count: number;
}
export interface Snapshot {
  settings: Settings;
  identity: { device_id: string; fingerprint: string };
  interfaces: { name: string; address: string }[];
  public_ip: string | null;
  peer: PeerView | null;
  devices: DeviceView[];
  tasks: TaskView[];
  selection: SelectionView | null;
  timeline_sequence: number;
  preparing: boolean;
  preparation_error: string | null;
  server_error: string | null;
}

export interface TaskDetail {
  remote_receipt?: RemoteReceipt | null;
  id: string;
  direction: "send" | "receive";
  state: TaskState;
  peer_name: string;
  peer_address: string;
  peer_device_id: string;
  created_at: number;
  updated_at: number;
  finished_at: number | null;
  error: string | null;
  target_dir: string | null;
  total_bytes: number;
  completed_bytes: number;
  entries: {
    id: string;
    relative_path: string;
    kind: "file" | "directory";
    size: number;
  }[];
}

export interface ReceiveCompleted {
  id: string;
  name: string;
  peer_name: string;
  file_count: number;
  total_bytes: number;
  target_dir: string;
}

export interface RemoteDisplay {
  id: string;
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scale_factor: number;
  is_primary: boolean;
}

export interface RemoteSession {
  session_generation?: string;
  operation_version?: number;
  id: string;
  role: "host" | "controller";
  peer_name: string;
  peer_address: string;
  displays: RemoteDisplay[];
  peer_device_id?: string;
  display_id: string;
  state: "connecting" | "active";
  started_at: number;
  collaboration?: boolean;
  participants?: RemoteParticipant[];
  notice?: string | null;
}

export interface RemoteParticipant {
  id: string;
  name: string;
  address: string;
  active: boolean;
}

export interface RemoteStatus {
  enabled: boolean;
  configured: boolean;
  available: boolean;
  permissions: {
    supported: boolean;
    screen_recording: boolean;
    accessibility: boolean;
    session_active: boolean;
    error: string | null;
  };
  session: RemoteSession | null;
  sessions?: RemoteSession[];
  max_participants?: number;
  error: string | null;
}

export type RemoteInput =
  | { type: "pointer_move"; x: number; y: number }
  | {
      type: "pointer_button";
      button: "left" | "right" | "middle";
      down: boolean;
    }
  | { type: "scroll"; x: number; y: number }
  | { type: "key"; code: string; down: boolean }
  | { type: "release_all" }
  | { type: "paste" };
