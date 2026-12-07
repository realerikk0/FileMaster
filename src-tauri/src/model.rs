use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CHUNK_SIZE: u64 = 8 * 1024 * 1024;
pub const PROTOCOL_VERSION: u32 = 2;

#[derive(Debug)]
pub struct MissingTransfer;
impl std::fmt::Display for MissingTransfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "任务不存在")
    }
}
impl std::error::Error for MissingTransfer {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub device_name: String,
    pub download_dir: String,
    pub listen_port: u16,
    // Read old settings, but authorization is now per paired device.
    #[serde(default = "notifications_enabled_by_default")]
    pub receive_enabled: bool,
    #[serde(default = "notifications_enabled_by_default")]
    pub receive_notifications: bool,
    #[serde(default)]
    pub public_ip_enabled: bool,
    pub autostart: bool,
}

fn notifications_enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IdentityInfo {
    pub device_id: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerHello {
    pub product: String,
    pub device_id: String,
    pub device_name: String,
    pub app_version: String,
    pub min_peer_version: String,
    pub protocol_versions: Vec<u32>,
    pub capabilities: Vec<String>,
    pub receive_enabled: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub relative_path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub sha256: Option<String>,
    pub chunk_hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferManifest {
    pub id: String,
    pub entries: Vec<Entry>,
    pub chunk_size: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkRef {
    pub file_id: String,
    pub index: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerEndpoint {
    pub address: String,
    pub device_id: String,
    pub fingerprint: String,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub peer: PeerEndpoint,
    pub app_version: String,
    pub last_seen: i64,
    pub last_activity: i64,
    pub unread_count: u32,
    pub draft: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    #[serde(default)]
    pub sequence: u64,
    pub peer_device_id: String,
    pub direction: Direction,
    pub text: String,
    pub created_at: i64,
    pub state: String,
    pub error: Option<String>,
}

impl ChatMessage {
    pub fn timeline_key(&self) -> String {
        format!(
            "message:{}:{}",
            if self.direction == Direction::Send {
                "send"
            } else {
                "receive"
            },
            self.id
        )
    }
}

pub const MAX_CHAT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Preparing,
    Queued,
    Transferring,
    Paused,
    Waiting,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransferRecord {
    pub id: String,
    pub direction: Direction,
    pub state: TransferState,
    pub manifest: TransferManifest,
    pub peer: PeerEndpoint,
    pub source_paths: BTreeMap<String, String>,
    pub target_dir: Option<String>,
    #[serde(default)]
    pub options: TransferOptions,
    #[serde(default)]
    pub target_paths: BTreeMap<String, String>,
    #[serde(default)]
    pub remote_receipt: Option<RemoteReceipt>,
    #[serde(default)]
    pub remote_partial_directory: Option<String>,
    pub completed_chunks: Vec<ChunkRef>,
    pub published_files: Vec<String>,
    pub completed_bytes: u64,
    pub created_at: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreparedSelection {
    pub manifest: TransferManifest,
    pub source_paths: BTreeMap<String, String>,
}

/// Destination policy is part of the immutable transfer identity. The default
/// retains the per-transfer receiving directory used by human transfers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferOptions {
    pub target_directory: Option<String>,
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,
    #[serde(default)]
    pub expected_previous_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub strict_resume: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Error,
    Rename,
    Replace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileReceipt {
    pub file_id: String,
    pub relative_path: String,
    pub absolute_path: String,
    pub bytes: u64,
    pub source_sha256: String,
    pub destination_sha256: String,
    pub hashes_match: bool,
    pub verified_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteReceipt {
    pub transfer_id: String,
    pub manifest_digest: String,
    pub target_directory: String,
    pub files: Vec<FileReceipt>,
    pub total_bytes: u64,
    pub verified_at: i64,
    pub all_verified: bool,
}

impl TransferManifest {
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(
            serde_json::to_vec(self).expect("manifest serializes"),
        ))
    }
}
