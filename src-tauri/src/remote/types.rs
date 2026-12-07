use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteDisplay {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionStatus {
    pub supported: bool,
    pub screen_recording: bool,
    pub accessibility: bool,
    pub session_active: bool,
    pub error: Option<String>,
}
impl PermissionStatus {
    pub fn ready(&self) -> bool {
        self.supported && self.screen_recording && self.accessibility && self.session_active
    }
}
pub struct CapturedFrame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteInput {
    PointerMove { x: f64, y: f64 },
    PointerButton { button: String, down: bool },
    Scroll { x: i32, y: i32 },
    Key { code: String, down: bool },
    ReleaseAll,
    Paste,
}
impl RemoteInput {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::PointerMove { x, y } => anyhow::ensure!(
                x.is_finite()
                    && y.is_finite()
                    && (0.0..=1.0).contains(x)
                    && (0.0..=1.0).contains(y),
                "指针坐标无效"
            ),
            Self::PointerButton { button, .. } => anyhow::ensure!(
                ["left", "right", "middle"].contains(&button.as_str()),
                "鼠标按键无效"
            ),
            Self::Scroll { x, y } => anyhow::ensure!(
                x.unsigned_abs() <= 100 && y.unsigned_abs() <= 100,
                "滚动距离过大"
            ),
            Self::Key { code, .. } => anyhow::ensure!(supported_key(code), "不支持的键盘代码"),
            _ => {}
        }
        Ok(())
    }
}
// Match the viewer's supported KeyboardEvent.code set before registering
// ownership or entering a native backend. Both native mappings support this set.
fn supported_key(code: &str) -> bool {
    if code
        .strip_prefix("Key")
        .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_uppercase())
        || code
            .strip_prefix("Digit")
            .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
        || code
            .strip_prefix("Numpad")
            .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
    {
        return true;
    }
    if code
        .strip_prefix('F')
        .and_then(|suffix| suffix.parse::<u8>().ok())
        .is_some_and(|number| (1..=20).contains(&number) && code == format!("F{number}"))
    {
        return true;
    }
    matches!(
        code,
        "ArrowUp"
            | "ArrowDown"
            | "ArrowLeft"
            | "ArrowRight"
            | "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "MetaLeft"
            | "MetaRight"
            | "Backspace"
            | "Tab"
            | "Enter"
            | "Space"
            | "Escape"
            | "Delete"
            | "Insert"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "CapsLock"
            | "NumLock"
            | "Minus"
            | "Equal"
            | "BracketLeft"
            | "BracketRight"
            | "Backslash"
            | "Semicolon"
            | "Quote"
            | "Backquote"
            | "Comma"
            | "Period"
            | "Slash"
            | "IntlBackslash"
            | "NumpadEnter"
            | "NumpadAdd"
            | "NumpadSubtract"
            | "NumpadMultiply"
            | "NumpadDivide"
            | "NumpadDecimal"
    )
}
pub trait DesktopBackend: Send + Sync {
    fn operation(&self, _action: &str, _args: &serde_json::Value) -> Result<serde_json::Value> {
        Ok(
            serde_json::json!({"status":"failed","completedStage":"remote_received","verification":"unavailable","result":null,"error":{"code":"unsupported","message":"此平台未提供语义操作"},"retryPolicy":"manual_action"}),
        )
    }
    fn cancel_operations(&self) {}
    fn cancellation_status(&self) -> Option<bool> {
        None
    }
    /// Snapshot under the manager's lease lock; queued input must keep this
    /// revision instead of adopting the revision at native dispatch time.
    fn cancellation_revision(&self) -> Option<u64> {
        None
    }
    fn physical_input_revision(&self) -> Option<u64> {
        None
    }
    fn manual_release_revision(&self) -> u64 {
        0
    }
    fn acknowledge_manual_release(&self, _revision: u64) {}
    fn permissions(&self) -> PermissionStatus;
    fn request_permissions(&self) -> Result<()>;
    fn displays(&self) -> Result<Vec<RemoteDisplay>>;
    fn capture(&self, display: &RemoteDisplay) -> Result<CapturedFrame>;
    fn input(&self, input: &RemoteInput, display: &RemoteDisplay) -> Result<()>;
    fn release_all(&self);
    fn clipboard_get(&self) -> Result<String>;
    fn clipboard_set(&self, text: &str) -> Result<()>;
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteParticipant {
    pub id: String,
    pub name: String,
    pub address: String,
    pub active: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSessionView {
    pub session_generation: String,
    pub operation_version: u32,
    pub id: String,
    pub role: String,
    pub peer_name: String,
    pub peer_device_id: String,
    pub peer_address: String,
    pub displays: Vec<RemoteDisplay>,
    pub display_id: String,
    pub state: String,
    pub started_at: u64,
    pub collaboration: bool,
    pub notice: Option<String>,
    pub participants: Vec<RemoteParticipant>,
}
#[derive(Debug, Clone, Serialize)]
pub struct RemoteStatus {
    pub enabled: bool,
    pub configured: bool,
    pub available: bool,
    pub permissions: PermissionStatus,
    pub session: Option<RemoteSessionView>,
    pub sessions: Vec<RemoteSessionView>,
    pub max_participants: usize,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ControlMessage {
    Heartbeat,
    Pong,
    Input {
        input: RemoteInput,
        revision: u64,
    },
    SelectDisplay {
        id: String,
    },
    Metadata {
        displays: Vec<RemoteDisplay>,
        display_id: String,
        revision: u64,
    },
    ClipboardGet {
        request_id: String,
    },
    ClipboardSet {
        request_id: String,
        text: String,
    },
    ClipboardReply {
        request_id: String,
        text: Option<String>,
        error: Option<String>,
    },
    Notice {
        message: String,
    },
    Collaboration {
        participants: Vec<RemoteParticipant>,
    },
    End,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_or_noncanonical_codes_before_native_input() {
        for code in [
            "Bogus", "KeyAA", "Keya", "F0", "F01", "F21", "Digit10", "Numpad10", "", "Control",
            "KeyV\0",
        ] {
            assert!(
                RemoteInput::Key {
                    code: code.into(),
                    down: true
                }
                .validate()
                .is_err(),
                "{code}"
            );
        }
        for code in [
            "KeyA",
            "KeyZ",
            "Digit0",
            "Numpad9",
            "F1",
            "F20",
            "MetaRight",
            "ShiftLeft",
            "IntlBackslash",
            "NumpadEnter",
        ] {
            assert!(
                RemoteInput::Key {
                    code: code.into(),
                    down: true
                }
                .validate()
                .is_ok(),
                "{code}"
            );
        }
    }
}
