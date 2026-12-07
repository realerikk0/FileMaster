//! Guarded operations shared by the desktop UI and the local MCP adapter.
//! Windows owns the native implementation; other platforms fail closed rather
//! than pretending that a local focus check is a remote observation.
use anyhow::{bail, Result};
use serde_json::{json, Value};

#[cfg(any(target_os = "windows", test))]
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MeasuredInterval {
    start_ms: f64,
    end_ms: f64,
    duration_ms: f64,
}

/// Only completed, observable stages are populated. The origin and every
/// boundary use one native monotonic clock; network time is not included.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct PasteTimings {
    origin: std::time::Instant,
    clipboard_mode: &'static str,
    pub clipboard_confirmation: Option<MeasuredInterval>,
    pub os_injection: Option<MeasuredInterval>,
    pub postcondition_readback: Option<MeasuredInterval>,
}

#[cfg(any(target_os = "windows", test))]
impl PasteTimings {
    pub fn new(writes_clipboard: bool) -> Self {
        Self {
            origin: std::time::Instant::now(),
            clipboard_mode: if writes_clipboard {
                "write_and_readback"
            } else {
                "existing_revision_readback"
            },
            clipboard_confirmation: None,
            os_injection: None,
            postcondition_readback: None,
        }
    }
    pub fn completed(&self, start: std::time::Instant) -> MeasuredInterval {
        let end = std::time::Instant::now();
        MeasuredInterval {
            start_ms: start.duration_since(self.origin).as_secs_f64() * 1000.0,
            end_ms: end.duration_since(self.origin).as_secs_f64() * 1000.0,
            duration_ms: end.duration_since(start).as_secs_f64() * 1000.0,
        }
    }
    pub fn value(&self) -> Value {
        json!({"clock":"monotonic","origin":"native_input_paste_start","unit":"ms",
            "clipboardMode":self.clipboard_mode,
            "clipboardConfirmation":self.clipboard_confirmation,
            "osInjection":self.os_injection,
            "postconditionReadback":self.postcondition_readback})
    }
}

#[cfg(target_os = "windows")]
#[path = "operations_windows.rs"]
mod windows;

#[cfg(any(target_os = "windows", test))]
pub(super) const MAX_HELPER_OUTPUT: usize = 2 * 1024 * 1024;
#[cfg(any(target_os = "windows", test))]
const MAX_HELPER_STDERR: usize = 16 * 1024;

/// Keep draining the pipe so diagnostics cannot block the child. Provider error
/// text can contain application data: retain only a saturating byte count.
#[cfg(any(target_os = "windows", test))]
pub(super) fn count_helper_stderr(mut reader: impl std::io::Read) -> std::io::Result<usize> {
    let mut bytes = 0usize;
    let mut buffer = [0u8; 4096];
    loop {
        let read = match reader.read(&mut buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if read == 0 {
            return Ok(bytes);
        }
        bytes = bytes.saturating_add(read).min(MAX_HELPER_STDERR + 1);
    }
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn helper_response(
    output: &[u8],
    exit_code: Option<i32>,
    stderr_bytes: usize,
) -> Result<Value> {
    let diagnostic = format!(
        "exit={}; stdoutBytes={}; stderrBytes={}{}",
        exit_code.map_or_else(|| "unavailable".into(), |code| code.to_string()),
        output.len(),
        stderr_bytes.min(MAX_HELPER_STDERR),
        if stderr_bytes > MAX_HELPER_STDERR {
            "+"
        } else {
            ""
        },
    );
    let invalid =
        |kind: &str| anyhow::anyhow!("result_unknown: UI Automation helper {kind} ({diagnostic})");
    if output.len() > MAX_HELPER_OUTPUT {
        return Err(invalid("output_limit"));
    }
    if output.is_empty() {
        return Err(invalid("empty_output"));
    }
    let response: Value = serde_json::from_slice(output).map_err(|error| {
        // Never include serde's error text or the response body in diagnostics.
        invalid(match error.classify() {
            serde_json::error::Category::Io => "json_io",
            serde_json::error::Category::Syntax => "json_syntax",
            serde_json::error::Category::Data => "json_data",
            serde_json::error::Category::Eof => "json_eof",
        })
    })?;
    match response["status"].as_str() {
        Some("succeeded") => {
            if exit_code != Some(0) {
                return Err(invalid("nonzero_exit"));
            }
            if !response["result"].is_object() {
                return Err(invalid("invalid_response"));
            }
            Ok(response["result"].clone())
        }
        Some("failed") => {
            let code = match response["error"]["code"].as_str() {
                Some(
                    code @ ("invalid_argument" | "focus_changed" | "stale_element"
                    | "ambiguous_element" | "permission_denied" | "result_unknown"
                    | "unsupported"),
                ) => code,
                _ => return Err(invalid("invalid_error_code")),
            };
            let stage = match response["stage"].as_str() {
                Some(stage @ ("bootstrap" | "request" | "automation")) => stage,
                _ => "unknown",
            };
            // Even a well-formed provider error may include document content.
            bail!(
                "{code}: UI Automation helper rejected the operation (stage={stage}; {diagnostic})"
            )
        }
        _ => Err(invalid("invalid_status")),
    }
}

pub fn execute(action: &str, args: &Value) -> Result<Value> {
    if let Err(error) = validate(action, args) {
        return Ok(
            json!({"status":"failed","completedStage":"remote_received","verification":"unavailable",
            "result":{"inputState":"unchanged"},"error":{"code":"invalid_argument","message":error.to_string()},"retryPolicy":"new_observation_required"}),
        );
    }
    #[cfg(target_os = "windows")]
    return windows::execute(action, args);
    #[cfg(not(target_os = "windows"))]
    Ok(
        json!({"status":"failed", "completedStage":"remote_received", "verification":"unavailable",
        "result":{"inputState":"unchanged"},"error":{"code":"unsupported","message":"Guarded window and UIA operations require a Windows peer"},
        "retryPolicy":"manual_action"}),
    )
}

pub fn cancel() {
    #[cfg(target_os = "windows")]
    windows::cancel();
}

pub fn cancellation_status() -> Option<bool> {
    #[cfg(target_os = "windows")]
    return Some(windows::cancellation_status());
    #[cfg(not(target_os = "windows"))]
    None
}

pub fn cancellation_revision() -> Option<u64> {
    #[cfg(target_os = "windows")]
    return Some(windows::cancellation_revision());
    #[cfg(not(target_os = "windows"))]
    None
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn bound_epoch(action: &str, args: &Value, current: u64) -> Result<u64> {
    if matches!(
        action,
        "input_key" | "input_pointer" | "input_paste" | "window_focus" | "ui_action"
    ) {
        let expected = args["_nativeEpoch"].as_u64().ok_or_else(|| {
            anyhow::anyhow!("cancelled: native input is not bound to a control lease")
        })?;
        if expected != current {
            bail!("cancelled: control lease was revoked before native dispatch");
        }
        Ok(expected)
    } else {
        Ok(current)
    }
}

pub fn physical_input_revision() -> Option<u64> {
    #[cfg(target_os = "windows")]
    return windows::physical_input_revision();
    #[cfg(not(target_os = "windows"))]
    None
}
pub fn manual_release_revision() -> u64 {
    #[cfg(target_os = "windows")]
    return windows::manual_release_revision();
    #[cfg(not(target_os = "windows"))]
    0
}
pub fn acknowledge_manual_release(revision: u64) {
    #[cfg(target_os = "windows")]
    windows::acknowledge_manual_release(revision);
    #[cfg(not(target_os = "windows"))]
    let _ = revision;
}
#[cfg(target_os = "windows")]
pub(super) fn legacy_input(
    input: &crate::remote::types::RemoteInput,
    display: &crate::remote::types::RemoteDisplay,
) -> Result<()> {
    windows::legacy_input(input, display)
}
#[cfg(target_os = "windows")]
pub(super) fn legacy_release_all() {
    windows::legacy_release_all();
}

pub(crate) fn normalized_text(text: &str) -> Result<String> {
    if text.len() > 65536 || text.contains('\0') {
        bail!("invalid_argument: text exceeds 64 KiB or contains NUL");
    }
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Windows expands every LF to CRLF. Permit that representation when reading,
/// but enforce the same 64 KiB limit on the canonical protocol text.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn normalized_clipboard_text(text: &str) -> Result<String> {
    if text.len() > 131072 || text.contains('\0') {
        bail!("invalid_argument: clipboard exceeds canonical size or contains NUL");
    }
    normalized_text(&text.replace("\r\n", "\n").replace('\r', "\n"))
}

pub(crate) fn key_code(key: &str) -> Result<u16> {
    let named = match key {
        "Ctrl" | "ControlLeft" => 0xa2,
        "ControlRight" => 0xa3,
        "Shift" | "ShiftLeft" => 0xa0,
        "ShiftRight" => 0xa1,
        "Alt" | "AltLeft" => 0xa4,
        "AltRight" => 0xa5,
        "Win" | "MetaLeft" => 0x5b,
        "MetaRight" => 0x5c,
        "Esc" | "Escape" => 0x1b,
        "Enter" | "NumpadEnter" => 0x0d,
        "Tab" => 0x09,
        "Backspace" => 0x08,
        "Space" => 0x20,
        "Delete" => 0x2e,
        "Insert" => 0x2d,
        "Home" => 0x24,
        "End" => 0x23,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "Minus" => 0xbd,
        "Equal" => 0xbb,
        "BracketLeft" => 0xdb,
        "BracketRight" => 0xdd,
        "Backslash" => 0xdc,
        "Semicolon" => 0xba,
        "Quote" => 0xde,
        "Backquote" => 0xc0,
        "Comma" => 0xbc,
        "Period" => 0xbe,
        "Slash" => 0xbf,
        _ => 0,
    };
    if named != 0 {
        return Ok(named);
    }
    let ascii = if let Some(suffix) = key.strip_prefix("Key") {
        if suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_uppercase() {
            Some(suffix)
        } else {
            None
        }
    } else if let Some(suffix) = key.strip_prefix("Digit") {
        if suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit() {
            Some(suffix)
        } else {
            None
        }
    } else if key.len() == 1
        && (key.as_bytes()[0].is_ascii_uppercase() || key.as_bytes()[0].is_ascii_digit())
    {
        Some(key)
    } else {
        None
    };
    if let Some(ascii) = ascii {
        return Ok(u16::from(ascii.as_bytes()[0]));
    }
    if let Some(n) = key.strip_prefix('F').and_then(|v| v.parse::<u16>().ok()) {
        if (1..=24).contains(&n) && key == format!("F{n}") {
            return Ok(0x70 + n - 1);
        }
    }
    bail!("invalid_argument: unknown remote key {key}")
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("invalid_argument: {key} is required"))
}

pub(crate) fn validate(action: &str, args: &Value) -> Result<()> {
    if !args.is_object() {
        bail!("invalid_argument: arguments must be an object");
    }
    if matches!(
        action,
        "input_key" | "input_pointer" | "input_paste" | "ui_action"
    ) {
        required(args, "expectedWindowId")?;
        if args
            .get("expectedFocusVersion")
            .and_then(Value::as_u64)
            .is_none()
        {
            bail!("invalid_argument: expectedFocusVersion is required");
        }
    }
    match action {
        "window_state" | "windows_list" | "input_release" => (),
        "window_focus" => {
            required(args, "windowId")?;
        }
        "clipboard_read" => {
            if let Some(n) = args.get("maxCharacters") {
                if !n.as_u64().is_some_and(|n| (1..=65536).contains(&n)) {
                    bail!("invalid_argument: maxCharacters must be 1..65536");
                }
            }
        }
        "clipboard_write" => {
            normalized_text(
                args.get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("invalid_argument: text required"))?,
            )?;
        }
        "input_key" => {
            let keys = args
                .get("keys")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow::anyhow!("invalid_argument: keys array required"))?;
            if keys.is_empty() || keys.len() > 8 {
                bail!("invalid_argument: combination must contain 1..8 keys");
            }
            let mut seen = std::collections::BTreeSet::new();
            for k in keys {
                let code = key_code(
                    k.as_str()
                        .ok_or_else(|| anyhow::anyhow!("invalid_argument: key must be string"))?,
                )?;
                if !seen.insert(code) {
                    bail!("invalid_argument: duplicate key");
                }
            }
        }
        "input_paste" => {
            if args.get("text").is_some() == args.get("clipboardRevision").is_some() {
                bail!("invalid_argument: exactly one of text or clipboardRevision is required");
            }
            if let Some(text) = args.get("text") {
                normalized_text(
                    text.as_str()
                        .ok_or_else(|| anyhow::anyhow!("invalid_argument: text must be string"))?,
                )?;
            } else {
                required(args, "clipboardRevision")?;
            }
            if let Some(policy) = args.get("multilinePolicy") {
                if !matches!(policy.as_str(), Some("reject" | "allow")) {
                    bail!("invalid_argument: multilinePolicy must be reject or allow");
                }
            }
        }
        "input_pointer" => {
            let object = args.as_object().unwrap();
            let position = |key: &str| -> Result<()> {
                let p = args.get(key).unwrap_or(args);
                for axis in ["x", "y"] {
                    if !p
                        .get(axis)
                        .and_then(Value::as_i64)
                        .is_some_and(|n| (-1_000_000..=1_000_000).contains(&n))
                    {
                        bail!("invalid_argument: physical coordinates must be bounded integers");
                    }
                }
                Ok(())
            };
            match required(args, "action")? {
                "click" => {
                    position("")?;
                    button(args)?;
                    if args
                        .get("clickCount")
                        .is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=2).contains(&n)))
                    {
                        bail!("invalid_argument: clickCount must be 1..2");
                    }
                    if ["from", "to", "durationMs", "axis", "delta", "unit", "path"]
                        .iter()
                        .any(|k| object.contains_key(*k))
                    {
                        bail!("invalid_argument: mixed pointer fields");
                    }
                }
                "drag" => {
                    position("from")?;
                    position("to")?;
                    if let Some(path) = args.get("path") {
                        let path = path.as_array().ok_or_else(|| {
                            anyhow::anyhow!("invalid_argument: path must be an array")
                        })?;
                        if path.len() > 64 {
                            bail!("invalid_argument: path has more than 64 points");
                        }
                        for point in path {
                            let p = point.as_object().ok_or_else(|| {
                                anyhow::anyhow!("invalid_argument: path point must be object")
                            })?;
                            if p.len() != 2
                                || !p
                                    .get("x")
                                    .and_then(Value::as_i64)
                                    .is_some_and(|n| (-1_000_000..=1_000_000).contains(&n))
                                || !p
                                    .get("y")
                                    .and_then(Value::as_i64)
                                    .is_some_and(|n| (-1_000_000..=1_000_000).contains(&n))
                            {
                                bail!("invalid_argument: invalid path coordinate");
                            }
                        }
                    }
                    button(args)?;
                    if !args
                        .get("durationMs")
                        .and_then(Value::as_u64)
                        .is_some_and(|n| (50..=5000).contains(&n))
                    {
                        bail!("invalid_argument: drag duration must be 50..5000 ms");
                    }
                    if ["x", "y", "clickCount", "axis", "delta", "unit"]
                        .iter()
                        .any(|k| object.contains_key(*k))
                    {
                        bail!("invalid_argument: mixed or unsupported pointer fields");
                    }
                }
                "scroll" => {
                    position("")?;
                    if !matches!(
                        args.get("axis").and_then(Value::as_str),
                        Some("horizontal" | "vertical")
                    ) || !matches!(
                        args.get("unit").and_then(Value::as_str),
                        Some("pixel" | "wheel_tick")
                    ) || !args.get("delta").and_then(Value::as_f64).is_some_and(|n| {
                        n.is_finite()
                            && n != 0.0
                            && n.abs()
                                <= if args["unit"] == "pixel" {
                                    4000.0
                                } else {
                                    100.0
                                }
                    }) {
                        bail!("invalid_argument: invalid scroll axis, unit or delta");
                    }
                    if ["button", "from", "to", "durationMs", "clickCount", "path"]
                        .iter()
                        .any(|k| object.contains_key(*k))
                    {
                        bail!("invalid_argument: mixed pointer fields");
                    }
                }
                _ => bail!("invalid_argument: unknown pointer action"),
            }
        }
        "ui_tree" => {
            required(args, "windowId")?;
            for (key, max) in [
                ("maxDepth", 16),
                ("maxNodes", 2000),
                ("maxTextLength", 65536),
            ] {
                if let Some(n) = args.get(key) {
                    if !n.as_u64().is_some_and(|n| n > 0 && n <= max) {
                        bail!("invalid_argument: {key} out of range");
                    }
                }
            }
        }
        "ui_action" => {
            required(args, "treeRevision")?;
            required(args, "nodeId")?;
            match required(args, "action")? {
                "invoke" => {
                    if args.get("value").is_some() {
                        bail!("invalid_argument: invoke cannot contain value");
                    }
                }
                "set_value" => {
                    normalized_text(
                        args.get("value")
                            .and_then(Value::as_str)
                            .ok_or_else(|| anyhow::anyhow!("invalid_argument: value required"))?,
                    )?;
                }
                _ => bail!("invalid_argument: unsupported UIA action"),
            }
        }
        _ => bail!("unsupported: unknown native operation"),
    }
    Ok(())
}
fn button(args: &Value) -> Result<()> {
    if !matches!(
        args.get("button").and_then(Value::as_str),
        Some("left" | "right" | "middle")
    ) {
        bail!("invalid_argument: button required");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_protocol_preserves_unicode_but_never_echoes_failed_output() {
        let result = json!({"text":"中文🙂\n'\"\\"});
        let output = serde_json::to_vec(&json!({"status":"succeeded","result":result})).unwrap();
        assert_eq!(helper_response(&output, Some(0), 0).unwrap(), result);

        let secret = "PRIVATE_DOCUMENT_中文🙂";
        for output in [
            format!("PowerShell error: {secret}").into_bytes(),
            serde_json::to_vec(&json!({"status":"failed","stage":secret,
                "error":{"code":"unsupported","message":secret}}))
            .unwrap(),
            serde_json::to_vec(&json!({"status":"failed",
                "error":{"code":secret,"message":secret}}))
            .unwrap(),
            serde_json::to_vec(&json!({"status":secret,"result":secret})).unwrap(),
        ] {
            let error = helper_response(&output, Some(1), 17)
                .unwrap_err()
                .to_string();
            assert!(!error.contains(secret), "provider content leaked: {error}");
            assert!(error.contains("exit=1"));
            assert!(error.contains("stderrBytes=17"));
        }
    }

    #[test]
    fn helper_protocol_retains_unknown_write_results_and_rejects_false_success() {
        let failed = json!({"status":"failed","stage":"automation",
            "error":{"code":"result_unknown","message":"untrusted provider text"}});
        let error = helper_response(&serde_json::to_vec(&failed).unwrap(), Some(1), 0)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("result_unknown:"));
        assert!(error.contains("stage=automation"));
        for output in [
            br#"{"status":"succeeded","result":{}}"#.as_slice(),
            br#"{"status":"failed","error":{}}"#.as_slice(),
            br#"{"status":"failed","error":{"code":"other"}}"#.as_slice(),
            br#"{"status":"running"}"#.as_slice(),
        ] {
            assert!(helper_response(output, Some(1), 0)
                .unwrap_err()
                .to_string()
                .starts_with("result_unknown:"));
        }
        let bootstrap =
            br#"{"status":"failed","stage":"bootstrap","error":{"code":"unsupported"}}"#;
        let error = helper_response(bootstrap, Some(1), 0)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("unsupported:"));
        assert!(error.contains("stage=bootstrap"));
    }

    #[test]
    fn helper_protocol_reports_bounded_classifications_for_missing_or_invalid_json() {
        for (output, classification) in [
            (vec![], "empty_output"),
            (b"{\"status\":".to_vec(), "json_eof"),
            (vec![0xff], "json_syntax"),
            (
                br#"{"status":"succeeded","result":{"bounds":{"x":Infinity}}}"#.to_vec(),
                "json_syntax",
            ),
            (vec![b'x'; MAX_HELPER_OUTPUT + 1], "output_limit"),
            (br#"{"status":"succeeded"}"#.to_vec(), "invalid_response"),
        ] {
            let error = helper_response(&output, Some(0), MAX_HELPER_STDERR + 200)
                .unwrap_err()
                .to_string();
            assert!(error.contains(classification), "{error}");
            assert!(error.contains("stderrBytes=16384+"));
        }
    }

    #[test]
    fn helper_stderr_is_drained_beyond_the_diagnostic_limit() {
        let bytes = vec![b'x'; MAX_HELPER_STDERR * 3];
        let mut input = std::io::Cursor::new(&bytes);
        assert_eq!(
            count_helper_stderr(&mut input).unwrap(),
            MAX_HELPER_STDERR + 1
        );
        assert_eq!(input.position(), bytes.len() as u64);
        assert_eq!(count_helper_stderr(std::io::empty()).unwrap(), 0);
    }

    #[test]
    fn paste_timings_do_not_turn_unreached_stages_into_elapsed_durations() {
        let mut timings = PasteTimings::new(true);
        assert!(timings.value()["clipboardConfirmation"].is_null());
        let start = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        timings.clipboard_confirmation = Some(timings.completed(start));
        std::thread::sleep(std::time::Duration::from_millis(2));
        let value = timings.value();
        let span = &value["clipboardConfirmation"];
        let start_ms = span["startMs"].as_f64().unwrap();
        let end_ms = span["endMs"].as_f64().unwrap();
        let duration_ms = span["durationMs"].as_f64().unwrap();
        assert!(start_ms >= 0.0 && end_ms > start_ms && duration_ms > 0.0);
        assert!((end_ms - start_ms - duration_ms).abs() < 0.001);
        assert!(value["osInjection"].is_null());
        assert!(value["postconditionReadback"].is_null());
        assert_eq!(value["clipboardMode"], "write_and_readback");
        assert_eq!(
            PasteTimings::new(false).value()["clipboardMode"],
            "existing_revision_readback"
        );
    }
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn unsupported_platform_does_not_claim_owned_releases_were_accepted() {
        cancel();
        assert_eq!(cancellation_status(), None);
    }
    #[test]
    fn delayed_native_dispatch_cannot_adopt_a_new_cancellation_epoch() {
        for action in [
            "input_key",
            "input_pointer",
            "input_paste",
            "window_focus",
            "ui_action",
        ] {
            let accepted = json!({"_nativeEpoch": 7});
            assert_eq!(bound_epoch(action, &accepted, 7).unwrap(), 7);
            assert!(bound_epoch(action, &accepted, 8).is_err());
            assert!(bound_epoch(action, &json!({}), 8).is_err());
        }
        assert_eq!(bound_epoch("window_state", &json!({}), 8).unwrap(), 8);
        assert_eq!(bound_epoch("clipboard_read", &json!({}), 8).unwrap(), 8);
    }
    #[test]
    fn preserves_unicode_and_normalizes_newlines_only() {
        assert_eq!(normalized_text("中🙂\r\n\r'\\\n").unwrap(), "中🙂\n\n'\\\n");
        assert!(normalized_text("a\0b").is_err());
        assert!(normalized_text(&"x".repeat(65537)).is_err());
    }
    #[test]
    fn key_names_are_explicit_and_bounded() {
        assert_eq!(key_code("Win").unwrap(), 0x5b);
        assert!(key_code("Cmd").is_err());
        for k in ["F0", "F01", "F25", "Keya", "Key0", "DigitA", "bogus"] {
            assert!(key_code(k).is_err());
        }
    }
    #[test]
    fn rejects_mixed_pointer_and_unbound_input() {
        let mut args = json!({"expectedWindowId":"w","expectedFocusVersion":1,"action":"click","x":0,"y":0,"button":"left"});
        assert!(validate("input_pointer", &args).is_ok());
        args["delta"] = json!(2);
        assert!(validate("input_pointer", &args).is_err());
        assert!(validate("input_key", &json!({"keys":["Ctrl","V"]})).is_err());
    }
    #[test]
    fn refuses_duplicate_keys_and_invalid_uia_mutations() {
        assert!(validate(
            "input_key",
            &json!({"expectedWindowId":"w","expectedFocusVersion":1,"keys":["Ctrl","ControlLeft"]})
        )
        .is_err());
        assert!(validate("ui_action",&json!({"expectedWindowId":"w","expectedFocusVersion":1,"treeRevision":"t","nodeId":"n","action":"invoke","value":"unsafe"})).is_err());
    }
    #[test]
    fn clipboard_crlf_expansion_preserves_canonical_limit() {
        assert_eq!(
            normalized_clipboard_text(&"\r\n".repeat(65536))
                .unwrap()
                .len(),
            65536
        );
        assert!(normalized_clipboard_text(&"\r\n".repeat(65537)).is_err());
        assert!(normalized_text(&"\r\n".repeat(65536)).is_err());
    }
    #[test]
    fn scroll_and_click_bounds_are_checked_before_pointer_movement() {
        let mut args = json!({"expectedWindowId":"w","expectedFocusVersion":1,"action":"scroll","x":0,"y":0,"axis":"vertical","delta":101,"unit":"wheel_tick"});
        assert!(validate("input_pointer", &args).is_err());
        args["unit"] = json!("pixel");
        assert!(validate("input_pointer", &args).is_ok());
        args = json!({"expectedWindowId":"w","expectedFocusVersion":1,"action":"click","x":0,"y":0,"button":"left","clickCount":"two"});
        assert!(validate("input_pointer", &args).is_err());
    }
    #[test]
    fn paste_source_is_unambiguous_and_drag_paths_are_bounded() {
        assert!(validate("input_paste",&json!({"expectedWindowId":"w","expectedFocusVersion":1,"text":"x","clipboardRevision":"1"})).is_err());
        let mut args = json!({"expectedWindowId":"w","expectedFocusVersion":1,"action":"drag","from":{"x":0,"y":0},"to":{"x":5,"y":5},"button":"left","durationMs":50,"path":[{"x":1,"y":1}]});
        assert!(validate("input_pointer", &args).is_ok());
        args["path"] = json!(vec![json!({"x":1,"y":1}); 65]);
        assert!(validate("input_pointer", &args).is_err());
    }
    #[test]
    fn embedded_helper_fits_windows_command_line_bound() {
        let utf16 = include_str!("uia-helper.ps1").encode_utf16().count() * 2;
        let encoded = utf16.div_ceil(3) * 4;
        assert!(
            encoded + 1024 < 32767,
            "PowerShell encoded script must fit CreateProcessW command line"
        );
    }
}
