//! One source for tools/list schemas and pre-dispatch validation.
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const TOOL_NAMES: [&str; 20] = [
    "filemaster_sessions_list",
    "filemaster_session_state",
    "filemaster_control_acquire",
    "filemaster_control_release",
    "filemaster_screen_capture",
    "filemaster_input_key",
    "filemaster_input_pointer",
    "filemaster_clipboard_read",
    "filemaster_clipboard_write",
    "filemaster_input_paste",
    "filemaster_file_transfer_start",
    "filemaster_file_transfer_status",
    "filemaster_file_transfer_resume",
    "filemaster_file_transfer_cancel",
    "filemaster_operation_get",
    "filemaster_events_poll",
    "filemaster_windows_list",
    "filemaster_window_focus",
    "filemaster_ui_tree",
    "filemaster_ui_action",
];

fn string() -> Value {
    json!({"type":"string","minLength":1,"maxLength":4096})
}
fn request_id() -> Value {
    json!({"type":"string","minLength":1,"maxLength":128,"description":"Stable idempotency key, at most 128 UTF-8 bytes; control characters are forbidden.","pattern":"^[^\\u0000-\\u001f\\u007f-\\u009f]+$"})
}
fn integer(min: i64, max: i64) -> Value {
    json!({"type":"integer","minimum":min,"maximum":max})
}
fn number(min: i64, max: i64) -> Value {
    json!({"type":"number","minimum":min,"maximum":max})
}
fn choices(items: &[&str]) -> Value {
    json!({"type":"string","enum":items})
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn extend(mut base: Value, props: Value, required: &[&str]) -> Value {
    base["properties"]
        .as_object_mut()
        .unwrap()
        .extend(props.as_object().unwrap().clone());
    base["required"]
        .as_array_mut()
        .unwrap()
        .extend(required.iter().map(|s| json!(s)));
    base
}
fn session() -> Value {
    object(
        json!({"sessionId":string(),"sessionGeneration":string(),"timeoutMs":integer(100,30_000)}),
        &["sessionId", "sessionGeneration"],
    )
}
fn mutation() -> Value {
    extend(session(), json!({"requestId":request_id()}), &["requestId"])
}
fn input() -> Value {
    extend(
        mutation(),
        json!({"controlLeaseId":string(),"expectedWindowId":string(),"expectedFocusVersion":integer(0,i64::MAX)}),
        &["controlLeaseId", "expectedWindowId", "expectedFocusVersion"],
    )
}
fn text() -> Value {
    json!({"type":"string","maxLength":65536,"description":"At most 64 KiB UTF-8 before LF normalization; never interpreted as shell or HTML."})
}
fn point() -> Value {
    object(
        json!({"x":number(0,131072),"y":number(0,131072)}),
        &["x", "y"],
    )
}

pub fn is_read_only(name: &str) -> bool {
    matches!(
        name,
        "filemaster_sessions_list"
            | "filemaster_session_state"
            | "filemaster_screen_capture"
            | "filemaster_clipboard_read"
            | "filemaster_file_transfer_status"
            | "filemaster_operation_get"
            | "filemaster_events_poll"
            | "filemaster_windows_list"
            | "filemaster_ui_tree"
    )
}

pub fn input_schema(name: &str) -> Option<Value> {
    Some(match name {
        "filemaster_sessions_list" => object(json!({"deviceId":string()}), &[]),
        "filemaster_session_state" | "filemaster_windows_list" => session(),
        "filemaster_control_acquire" => {
            extend(mutation(), json!({"leaseMs":integer(1000,30_000)}), &[])
        }
        "filemaster_control_release" => extend(
            mutation(),
            json!({"controlLeaseId":string()}),
            &["controlLeaseId"],
        ),
        "filemaster_screen_capture" => extend(
            session(),
            json!({"displayId":string(),"maxWidth":integer(1,16384),"maxHeight":integer(1,16384),
            "region":object(json!({"x":integer(0,131072),"y":integer(0,131072),"width":integer(1,131072),"height":integer(1,131072)}),&["x","y","width","height"])}),
            &["displayId"],
        ),
        "filemaster_input_key" => extend(
            input(),
            json!({"keys":{"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,"items":{
            "type":"string","enum":["Ctrl","Alt","Shift","Win","Enter","Tab","Escape","Backspace","Delete","Space","ArrowLeft","ArrowRight","ArrowUp","ArrowDown","Home","End","PageUp","PageDown","Insert","F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12","A","B","C","D","E","F","G","H","I","J","K","L","M","N","O","P","Q","R","S","T","U","V","W","X","Y","Z","0","1","2","3","4","5","6","7","8","9"]}}}),
            &["keys"],
        ),
        "filemaster_input_pointer" => {
            let base = extend(
                input(),
                json!({"frameId":string(),"layoutVersion":integer(0,i64::MAX),"displayId":string()}),
                &["frameId", "layoutVersion", "displayId"],
            );
            let click = extend(
                base.clone(),
                json!({"action":{"const":"click"},"x":number(0,131072),"y":number(0,131072),"button":choices(&["left","right","middle"]),"clickCount":integer(1,2)}),
                &["action", "x", "y", "button", "clickCount"],
            );
            let drag = extend(
                base.clone(),
                json!({"action":{"const":"drag"},"from":point(),"to":point(),"button":choices(&["left","right","middle"]),"durationMs":integer(50,5000),"path":{"type":"array","maxItems":64,"items":point()}}),
                &["action", "from", "to", "button", "durationMs"],
            );
            let scroll = extend(
                base,
                json!({"action":{"const":"scroll"},"x":number(0,131072),"y":number(0,131072),"axis":choices(&["horizontal","vertical"]),"delta":number(-4000,4000),"unit":choices(&["pixel","wheel_tick"])}),
                &["action", "x", "y", "axis", "delta", "unit"],
            );
            let mut wheel = scroll.clone();
            wheel["properties"]["unit"] = json!({"const":"wheel_tick"});
            wheel["properties"]["delta"] = number(-100, 100);
            let mut pixel = scroll;
            pixel["properties"]["unit"] = json!({"const":"pixel"});
            json!({"type":"object","oneOf":[click,drag,wheel,pixel]})
        }
        "filemaster_clipboard_read" => {
            extend(session(), json!({"maxCharacters":integer(1,65536)}), &[])
        }
        "filemaster_clipboard_write" => extend(
            mutation(),
            json!({"text":text(),"expectedClipboardRevision":string()}),
            &["text"],
        ),
        "filemaster_input_paste" => {
            let b = extend(
                input(),
                json!({"multilinePolicy":choices(&["reject","allow"])}),
                &["multilinePolicy"],
            );
            json!({"type":"object","oneOf":[extend(b.clone(),json!({"text":text()}),&["text"]),extend(b,json!({"clipboardRevision":string()}),&["clipboardRevision"])]})
        }
        "filemaster_file_transfer_start" => extend(
            mutation(),
            json!({"paths":{"type":"array","minItems":1,"maxItems":1000,"items":string()},"targetDirectory":string(),"conflictPolicy":choices(&["error","rename","replace"]),"expectedPreviousHashes":{"type":"object","maxProperties":10000,"additionalProperties":{"type":"string","minLength":64,"maxLength":64}},"strictResume":{"const":true}}),
            &["paths"],
        ),
        "filemaster_file_transfer_status" => extend(
            session(),
            json!({"transferId":string(),"offset":integer(0,1000000),"limit":integer(1,1000)}),
            &["transferId"],
        ),
        "filemaster_file_transfer_resume" => extend(
            mutation(),
            json!({"transferId":string(),"manifestDigest":{"type":"string","minLength":64,"maxLength":64}}),
            &["transferId", "manifestDigest"],
        ),
        "filemaster_file_transfer_cancel" => {
            extend(mutation(), json!({"transferId":string()}), &["transferId"])
        }
        "filemaster_operation_get" => {
            json!({"type":"object","oneOf":[extend(session(),json!({"operationId":string()}),&["operationId"]),extend(session(),json!({"requestId":request_id()}),&["requestId"])]})
        }
        "filemaster_events_poll" => extend(
            session(),
            json!({"afterRevision":integer(0,i64::MAX),"waitMs":integer(0,5000),"limit":integer(1,100)}),
            &["afterRevision"],
        ),
        "filemaster_window_focus" => extend(
            mutation(),
            json!({"controlLeaseId":string(),"windowId":string()}),
            &["controlLeaseId", "windowId"],
        ),
        "filemaster_ui_tree" => extend(
            session(),
            json!({"windowId":string(),"maxDepth":integer(1,16),"maxNodes":integer(1,2000),"maxTextLength":integer(1,65536)}),
            &["windowId"],
        ),
        "filemaster_ui_action" => {
            let b = extend(
                input(),
                json!({"treeRevision":string(),"nodeId":string()}),
                &["treeRevision", "nodeId"],
            );
            json!({"type":"object","oneOf":[extend(b.clone(),json!({"action":{"const":"invoke"}}),&["action"]),extend(b,json!({"action":{"const":"set_value"},"value":text()}),&["action","value"])]})
        }
        _ => return None,
    })
}

pub fn output_schema() -> Value {
    json!({
        "type":"object",
        "required":["operationId","requestId","sessionId","sessionGeneration","status","completedStage","verification","stateRevision","observedAt","result","error","retryPolicy"],
        "properties":{
            "operationId":{"type":["string","null"]},"requestId":{"type":["string","null"]},
            "sessionId":{"type":["string","null"]},"sessionGeneration":{"type":["string","null"]},
            "status":{"enum":["accepted","running","succeeded","failed","unknown","cancelled"]},
            "completedStage":{"enum":["accepted","remote_received","os_applied","postcondition_verified",null]},
            "verification":{"enum":["verified","unverified","unavailable"]},
            "stateRevision":{"type":"integer","minimum":0},
            "observedAt":{"type":"integer","minimum":0,"description":"UTC Unix milliseconds of this observation."},
            "result":{"type":["object","null"]},
            "error":{"oneOf":[{"type":"null"},{"type":"object","required":["code","message"],"properties":{
                "code":{"type":"string"},"message":{"type":"string"},"recovery":{"type":"string"},
                "transportKind":{"enum":["connect_timeout","request_timeout","connect_failed","response_interrupted","transport_failed","http_status","response_too_large","invalid_receipt","receipt_session_mismatch"]},
                "httpStatus":{"type":"integer","minimum":100,"maximum":599}
            }}]},
            "retryPolicy":{"enum":["safe_same_request","query_first","new_observation_required","manual_action"]}
        }
    })
}

pub fn tools() -> Vec<Tool> {
    TOOL_NAMES.iter().map(|name| {
        let description = match *name {
            "filemaster_sessions_list"=>"List only existing FileMaster sessions explicitly authorized for this MCP client; does not pair or connect.",
            "filemaster_input_paste"=>"Receive and verify text, check remote focus, then paste without adding Enter. Multiline text can itself execute in terminals. Never automatically replay unknown results.",
            "filemaster_input_key"=>"Inject an ordered remote key chord, then release in reverse order. Injection is not application verification. Win means the remote Windows key; Ctrl means Control. Cmd/Meta are not accepted aliases.",
            "filemaster_input_pointer"=>"Use pixels in the referenced capture, not local CSS coordinates. Positive scroll is right/down; wheel_tick=120 Windows units, pixel=40 px per tick. Reports injection only.",
            "filemaster_file_transfer_start"=>"Transfer files/directories over FileMaster's existing binary channel. Default conflict policy is error. Completion requires receiver final-file hash verification. Never executes the file.",
            "filemaster_file_transfer_resume"=>"Resume the same transfer with a new requestId and current session generation after source/receiver checkpoint validation. Never retries the original start implicitly.",
            "filemaster_screen_capture"=>"Return a remote-only image and physical coordinate mapping. Images are not retained in adapter logs.",
            "filemaster_ui_action"=>"Invoke or set an actual Windows UIA node, rejecting stale trees, password/readonly writes and ambiguity. Reuses the input lease and operation ledger.",
            _=>"Use the explicitly named, authorized FileMaster session. Query unknown operation results before considering any new action; no implicit connection or elevation.",
        };
        let mut tool=Tool::new(*name,description,input_schema(name).unwrap().as_object().unwrap().clone());
        tool.output_schema=Some(Arc::new(output_schema().as_object().unwrap().clone()));
        tool.annotations=Some(ToolAnnotations::from_raw(None,Some(is_read_only(name)),Some(!is_read_only(name)),Some(true),Some(false)));
        tool
    }).collect()
}

/// Bounded validator for exactly the JSON Schema vocabulary emitted above.
/// The source schema used here is also serialized in tools/list.
pub fn validate(name: &str, args: &Value) -> Result<(), String> {
    let schema = input_schema(name).ok_or_else(|| "unknown_tool".to_string())?;
    check(&schema, args, "$")?;
    if args["requestId"]
        .as_str()
        .is_some_and(|request| request.len() > 128)
    {
        return Err("invalid_argument: requestId exceeds 128 UTF-8 bytes".into());
    }
    fn utf8(v: &Value) -> bool {
        match v {
            Value::String(s) => s.len() <= 65536,
            Value::Array(a) => a.iter().all(utf8),
            Value::Object(m) => m.values().all(utf8),
            _ => true,
        }
    }
    if !utf8(args) {
        return Err("invalid_argument: text exceeds 64 KiB UTF-8".into());
    }
    Ok(())
}
fn check(schema: &Value, v: &Value, path: &str) -> Result<(), String> {
    let fail = || format!("invalid_argument: {path} does not match the tool schema");
    if let Some(one) = schema.get("oneOf").and_then(Value::as_array) {
        if one.iter().filter(|s| check(s, v, path).is_ok()).count() != 1 {
            return Err(fail());
        }
    }
    if let Some(c) = schema.get("const") {
        if v != c {
            return Err(fail());
        }
    }
    if let Some(e) = schema.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            return Err(fail());
        }
    }
    if let Some(t) = schema.get("type").and_then(Value::as_str) {
        let valid = match t {
            "object" => v.is_object(),
            "array" => v.is_array(),
            "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            "number" => v.is_number(),
            "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
            "null" => v.is_null(),
            _ => false,
        };
        if !valid {
            return Err(fail());
        }
    }
    if let Some(n) = v.as_f64() {
        if schema["minimum"].as_f64().is_some_and(|x| n < x)
            || schema["maximum"].as_f64().is_some_and(|x| n > x)
        {
            return Err(fail());
        }
    }
    if let Some(s) = v.as_str() {
        if schema.get("pattern").is_some() && s.chars().any(char::is_control) {
            return Err(fail());
        }
        let n = s.chars().count() as u64;
        if schema["minLength"].as_u64().is_some_and(|x| n < x)
            || schema["maxLength"].as_u64().is_some_and(|x| n > x)
        {
            return Err(fail());
        }
    }
    if let Some(a) = v.as_array() {
        if schema["uniqueItems"] == true
            && a.iter()
                .enumerate()
                .any(|(i, value)| a[..i].contains(value))
        {
            return Err(fail());
        }
        let n = a.len() as u64;
        if schema["minItems"].as_u64().is_some_and(|x| n < x)
            || schema["maxItems"].as_u64().is_some_and(|x| n > x)
        {
            return Err(fail());
        }
        if let Some(item) = schema.get("items") {
            for (i, v) in a.iter().enumerate() {
                check(item, v, &format!("{path}[{i}]"))?
            }
        }
    }
    if let Some(m) = v.as_object() {
        if schema["maxProperties"]
            .as_u64()
            .is_some_and(|x| m.len() as u64 > x)
        {
            return Err(fail());
        }
        if let Some(r) = schema["required"].as_array() {
            for p in r {
                if !m.contains_key(p.as_str().unwrap()) {
                    return Err(fail());
                }
            }
        }
        let empty = Map::new();
        let props = schema["properties"].as_object().unwrap_or(&empty);
        for (k, v) in m {
            if let Some(s) = props.get(k) {
                check(s, v, &format!("{path}.{k}"))?
            } else if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                return Err(fail());
            } else if schema["additionalProperties"].is_object() {
                check(&schema["additionalProperties"], v, &format!("{path}.{k}"))?
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn common() -> Value {
        json!({"sessionId":"s","sessionGeneration":"g","requestId":"r","controlLeaseId":"l","expectedWindowId":"w","expectedFocusVersion":1,"frameId":"f","layoutVersion":1,"displayId":"d"})
    }
    #[test]
    fn pointer_branches_reject_cross_fields_and_bounds() {
        let mut p = common();
        p.as_object_mut().unwrap().extend(
            json!({"action":"click","x":1,"y":2,"button":"left","clickCount":1})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(validate("filemaster_input_pointer", &p).is_ok());
        p["delta"] = json!(1);
        assert!(validate("filemaster_input_pointer", &p).is_err());
        p.as_object_mut().unwrap().remove("delta");
        p["clickCount"] = json!(3);
        assert!(validate("filemaster_input_pointer", &p).is_err());
        p["clickCount"] = json!(1);
        p["x"] = json!(-1);
        assert!(validate("filemaster_input_pointer", &p).is_err());
    }
    #[test]
    fn every_mutation_requires_id_and_every_target_requires_session() {
        assert_eq!(tools().len(), 20);
        for name in TOOL_NAMES {
            if name != "filemaster_sessions_list" {
                assert!(validate(name, &json!({})).is_err())
            }
        }
        assert!(validate("filemaster_sessions_list", &json!({})).is_ok());
        assert!(validate(
            "filemaster_clipboard_write",
            &json!({"sessionId":"s","sessionGeneration":"g","text":"hi"})
        )
        .is_err());
    }
    #[test]
    fn unicode_limit_uses_utf8_and_query_has_single_selector() {
        let mut a = json!({"sessionId":"s","sessionGeneration":"g","requestId":"r","text":"好".repeat(22000)});
        assert!(validate("filemaster_clipboard_write", &a).is_err());
        a["text"] = json!("好".repeat(21000));
        assert!(validate("filemaster_clipboard_write", &a).is_ok());
        assert!(validate(
            "filemaster_operation_get",
            &json!({"sessionId":"s","sessionGeneration":"g","operationId":"o","requestId":"r"})
        )
        .is_err());
    }
}
