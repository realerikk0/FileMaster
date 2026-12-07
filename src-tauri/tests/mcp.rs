//! Transport/authorization tests use a fake dispatcher; they are not remote-system acceptance.
use filemaster::mcp::{
    ipc::{self, now_ms},
    schema, ClientGrant, Dispatcher, IpcServer,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn envelope(result: Value) -> Value {
    json!({"operationId":"o","requestId":null,"sessionId":null,"sessionGeneration":null,"status":"succeeded","completedStage":"postcondition_verified","verification":"verified","stateRevision":1,"observedAt":now_ms(),"result":result,"error":null,"retryPolicy":"safe_same_request"})
}
fn grant() -> ClientGrant {
    ClientGrant {
        client_id: String::new(),
        label: "Transport test".into(),
        session_ids: vec!["s".into()],
        tool_names: schema::TOOL_NAMES.iter().map(|s| s.to_string()).collect(),
        local_roots: vec![],
        remote_roots: vec![],
        transfer_ids: vec![],
        expires_at_ms: now_ms() + 60000,
    }
}
fn runtime() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = std::fs::canonicalize(dir.path()).unwrap().join("ipc");
    (dir, runtime)
}

#[tokio::test]
async fn grants_are_explicit_scoped_revocable_and_token_checked() {
    let (_tmp, dir) = runtime();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let dispatcher: Dispatcher = Arc::new(move |_, _, grant| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(envelope(json!({"scope":grant.session_ids})))
        })
    });
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    assert!(server.list_grants().await.is_empty());
    let client = server.grant(grant()).await.unwrap();
    let config = ipc::read_config(&client.config_path).unwrap();
    let ok = ipc::call(
        &config,
        "filemaster_session_state",
        json!({"sessionId":"s","sessionGeneration":"g"}),
    )
    .await
    .unwrap();
    assert_eq!(ok["status"], "succeeded");
    let denied = ipc::call(
        &config,
        "filemaster_session_state",
        json!({"sessionId":"other","sessionGeneration":"g"}),
    )
    .await
    .unwrap();
    assert_eq!(denied["error"]["code"], "permission_denied");
    let mut bad = config.clone();
    bad.token = "0".repeat(64);
    assert_eq!(
        ipc::call(&bad, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["error"]["code"],
        "permission_denied"
    );
    assert!(server.revoke(&config.client_id).await);
    assert_eq!(
        ipc::call(&config, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["error"]["code"],
        "permission_denied"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn invalid_dispatch_parameters_never_reach_core() {
    let (_tmp, dir) = runtime();
    let dispatcher: Dispatcher =
        Arc::new(|_, _, _| Box::pin(async { panic!("must not dispatch invalid request") }));
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let client = server.grant(grant()).await.unwrap();
    let config = ipc::read_config(&client.config_path).unwrap();
    let result=ipc::call(&config,"filemaster_input_key",json!({"sessionId":"s","sessionGeneration":"g","requestId":"r","controlLeaseId":"l","expectedWindowId":"w","expectedFocusVersion":0,"keys":["InventedKey"]})).await.unwrap();
    assert_eq!(result["error"]["code"], "invalid_argument");
}

#[tokio::test]
async fn grant_rejects_wildcard_and_unbounded_expiration() {
    let (_tmp, dir) = runtime();
    let dispatcher: Dispatcher = Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({}))) }));
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let mut g = grant();
    g.session_ids = vec!["*".into()];
    assert!(server.grant(g).await.is_err());
    let mut g = grant();
    g.expires_at_ms = u64::MAX;
    assert!(server.grant(g).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn unix_config_and_socket_are_private_and_unsafe_existing_directory_rejected() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (tmp, dir) = runtime();
    let dispatcher: Dispatcher = Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({}))) }));
    let server = IpcServer::start(&dir, dispatcher.clone()).await.unwrap();
    let client = server.grant(grant()).await.unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(server.endpoint())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&client.config_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let link = tmp.path().join("config-link");
    symlink(&client.config_path, &link).unwrap();
    assert!(ipc::read_config(&link).is_err());
    std::fs::set_permissions(&client.config_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(ipc::read_config(&client.config_path).is_err());
    let unsafe_dir = tmp.path().join("public");
    std::fs::create_dir(&unsafe_dir).unwrap();
    std::fs::set_permissions(&unsafe_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(IpcServer::start(unsafe_dir, dispatcher).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn long_unix_runtime_uses_private_short_socket_and_keeps_config_and_authorization() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let (tmp, _) = runtime();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join(format!("application-support-{}", "长".repeat(40)));
    assert!(dir.as_os_str().as_bytes().len() > 108);
    let dispatcher: Dispatcher =
        Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({"transport":"real-unix"}))) }));
    let server = IpcServer::start(&dir, dispatcher.clone()).await.unwrap();
    let other = IpcServer::start(&dir, dispatcher).await.unwrap();
    let socket = PathBuf::from(server.endpoint());
    let socket_dir = socket.parent().unwrap().to_owned();
    assert_ne!(server.endpoint(), other.endpoint());
    assert_ne!(socket_dir, dir);
    assert_eq!(
        socket_dir.parent().unwrap(),
        std::fs::canonicalize("/tmp").unwrap()
    );
    assert_eq!(std::fs::canonicalize(&socket_dir).unwrap(), socket_dir);
    assert!(socket.as_os_str().as_bytes().len() < 104);
    for (path, mode) in [(&dir, 0o700), (&socket_dir, 0o700), (&socket, 0o600)] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    let client = server.grant(grant()).await.unwrap();
    assert_eq!(client.config_path.parent().unwrap(), dir);
    let config = ipc::read_config(&client.config_path).unwrap();
    assert_eq!(config.endpoint, server.endpoint());
    assert_eq!(
        ipc::call(&config, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["status"],
        "succeeded"
    );
    let mut invalid = config.clone();
    invalid.token = "0".repeat(64);
    assert_eq!(
        ipc::call(&invalid, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["error"]["code"],
        "permission_denied"
    );
    server.revoke(&config.client_id).await;
    assert_eq!(
        ipc::call(&config, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["error"]["code"],
        "permission_denied"
    );
    drop(server);
    assert!(!socket.exists());
    assert!(!socket_dir.exists());
    assert!(client.config_path.exists());
    assert!(PathBuf::from(other.endpoint()).exists());
    let other_socket = PathBuf::from(other.endpoint());
    let other_dir = other_socket.parent().unwrap().to_owned();
    drop(other);
    assert!(!other_socket.exists());
    assert!(!other_dir.exists());
    assert!(dir.is_dir());
}

#[cfg(unix)]
#[tokio::test]
async fn unix_drop_preserves_replaced_socket_and_never_recursively_removes_files() {
    use std::os::unix::fs::symlink;
    let (tmp, _) = runtime();
    let dir = std::fs::canonicalize(tmp.path())
        .unwrap()
        .join("long-runtime-".repeat(12));
    let dispatcher: Dispatcher = Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({}))) }));
    let server = IpcServer::start(&dir, dispatcher).await.unwrap();
    let socket = PathBuf::from(server.endpoint());
    let socket_dir = socket.parent().unwrap().to_owned();
    let sentinel = socket_dir.join("unrelated-file");
    std::fs::write(&sentinel, "preserve").unwrap();
    std::fs::remove_file(&socket).unwrap();
    symlink(&sentinel, &socket).unwrap();
    drop(server);
    assert!(std::fs::symlink_metadata(&socket)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "preserve");
    std::fs::remove_file(&socket).unwrap();
    std::fs::remove_file(&sentinel).unwrap();
    std::fs::remove_dir(&socket_dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn long_unix_runtime_rejects_symbolic_link_ancestors_before_fallback() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (tmp, _) = runtime();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let real = root.join("long-runtime-".repeat(12));
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let alias = root.join("long-alias-".repeat(12));
    symlink(&real, &alias).unwrap();
    let dispatcher: Dispatcher = Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({}))) }));
    assert!(IpcServer::start(&alias, dispatcher.clone()).await.is_err());
    assert!(IpcServer::start(alias.join("ipc"), dispatcher)
        .await
        .is_err());
    assert!(!real.join("ipc").exists());
}

#[test]
fn images_are_standard_mcp_content_and_metadata_remains_structured() {
    let result = filemaster::mcp::to_tool_result(envelope(
        json!({"frameId":"f","image":{"data":"aGVsbG8=","mimeType":"image/png"}}),
    ));
    let value = serde_json::to_value(result).unwrap();
    assert!(value["content"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["type"] == "image"));
    assert_eq!(value["structuredContent"]["result"]["frameId"], "f");
    assert!(value["structuredContent"]["result"].get("image").is_none());
    assert_eq!(value["isError"], false);
}

#[tokio::test]
async fn actual_stdio_initializes_lists_tools_and_distinguishes_errors() {
    let (_tmp, dir) = runtime();
    let dispatcher: Dispatcher =
        Arc::new(|tool, _, _| Box::pin(async move { Ok(envelope(json!({"tool":tool}))) }));
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let client = server.grant(grant()).await.unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_filemaster-mcp"))
        .arg("--config")
        .arg(client.config_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    async fn send(input: &mut tokio::process::ChildStdin, v: Value) {
        input.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        input.flush().await.unwrap()
    }
    async fn recv(lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>) -> Value {
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    send(&mut input,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"transport-test","version":"1"}}})).await;
    let init = recv(&mut lines).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    send(
        &mut input,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    send(
        &mut input,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await;
    let tools = recv(&mut lines).await;
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 20);
    assert!(tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["outputSchema"].is_object()));
    send(&mut input,json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"missing","arguments":{}}})).await;
    assert_eq!(recv(&mut lines).await["error"]["code"], -32602);
    send(&mut input,json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"filemaster_input_key","arguments":{}}})).await;
    let bad = recv(&mut lines).await;
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(
        bad["result"]["structuredContent"]["error"]["code"],
        "invalid_argument"
    );
    send(&mut input,json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"filemaster_sessions_list","arguments":{}}})).await;
    let ok = recv(&mut lines).await;
    assert_eq!(ok["result"]["isError"], false);
    assert_eq!(ok["result"]["structuredContent"]["status"], "succeeded");
    drop(input);
    tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn disconnect_does_not_cancel_dispatched_effect_and_revocation_blocks_next_request() {
    let (_tmp, dir) = runtime();
    let started = Arc::new(tokio::sync::Notify::new());
    let finish = Arc::new(tokio::sync::Notify::new());
    let done = Arc::new(tokio::sync::Notify::new());
    let dispatcher: Dispatcher = {
        let started = started.clone();
        let finish = finish.clone();
        let done = done.clone();
        Arc::new(move |_, _, _| {
            let started = started.clone();
            let finish = finish.clone();
            let done = done.clone();
            Box::pin(async move {
                started.notify_one();
                finish.notified().await;
                done.notify_one();
                Ok(envelope(json!({"receipt":"completed-in-core"})))
            })
        })
    };
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let client = server.grant(grant()).await.unwrap();
    let config = ipc::read_config(&client.config_path).unwrap();
    let calling = config.clone();
    let pending =
        tokio::spawn(
            async move { ipc::call(&calling, "filemaster_sessions_list", json!({})).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
        .await
        .unwrap();
    pending.abort();
    assert!(server.revoke(&config.client_id).await);
    // Revocation stops future dispatch; the core's own cancellation/lease checks decide
    // what an already accepted operation can still do. IPC must not erase its receipt.
    finish.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), done.notified())
        .await
        .unwrap();
    assert_eq!(
        ipc::call(&config, "filemaster_sessions_list", json!({}))
            .await
            .unwrap()["error"]["code"],
        "permission_denied"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn oversized_frame_is_closed_before_allocation_or_dispatch() {
    use tokio::io::AsyncReadExt;
    let (_tmp, dir) = runtime();
    let dispatcher: Dispatcher =
        Arc::new(|_, _, _| Box::pin(async { panic!("oversized frame must never dispatch") }));
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let mut stream = tokio::net::UnixStream::connect(server.endpoint())
        .await
        .unwrap();
    stream.write_u32(u32::MAX).await.unwrap();
    let mut one = [0u8; 1];
    let count = tokio::time::timeout(std::time::Duration::from_secs(3), stream.read(&mut one))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn node_client_uses_real_stdio_and_exits_nonzero_after_revocation() {
    let (_tmp, dir) = runtime();
    let dispatcher: Dispatcher =
        Arc::new(|_, _, _| Box::pin(async { Ok(envelope(json!({"sessions":[]}))) }));
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let client = server.grant(grant()).await.unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scripts/mcp-client.mjs");
    let output = tokio::process::Command::new("node")
        .arg(&script)
        .arg("--binary")
        .arg(env!("CARGO_BIN_EXE_filemaster-mcp"))
        .arg("--config")
        .arg(&client.config_path)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["initialize"]["protocolVersion"], "2025-11-25");
    assert_eq!(result["result"]["structuredContent"]["status"], "succeeded");
    server.revoke(&client.grant.client_id).await;
    let denied = tokio::process::Command::new("node")
        .arg(&script)
        .arg("--binary")
        .arg(env!("CARGO_BIN_EXE_filemaster-mcp"))
        .arg("--config")
        .arg(&client.config_path)
        .output()
        .await
        .unwrap();
    assert_eq!(denied.status.code(), Some(2));
    let result: Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(
        result["result"]["structuredContent"]["error"]["code"],
        "permission_denied"
    );
}

#[test]
fn requested_cancellation_is_not_an_execution_error_but_unknown_is() {
    let mut cancelled = envelope(json!({"cancelled":true}));
    cancelled["status"] = json!("cancelled");
    let result = serde_json::to_value(filemaster::mcp::to_tool_result(cancelled)).unwrap();
    assert_eq!(result["isError"], false);
    let mut unknown = envelope(Value::Null);
    unknown["status"] = json!("unknown");
    unknown["error"] = json!({"code":"result_unknown"});
    let result = serde_json::to_value(filemaster::mcp::to_tool_result(unknown)).unwrap();
    assert_eq!(result["isError"], true);
}

#[test]
fn omitted_transfer_scope_deserializes_to_no_inheritance() {
    let mut legacy = serde_json::to_value(grant()).unwrap();
    legacy.as_object_mut().unwrap().remove("transferIds");
    let parsed: ClientGrant = serde_json::from_value(legacy).unwrap();
    assert!(parsed.transfer_ids.is_empty());
    assert_eq!(
        serde_json::to_value(parsed).unwrap()["transferIds"],
        json!([])
    );
}

#[tokio::test]
async fn inherited_transfers_are_bounded_uuid_scopes_and_forwarded_unchanged() {
    let (_tmp, dir) = runtime();
    let transfer_id = uuid::Uuid::new_v4().to_string();
    let expected = transfer_id.clone();
    let dispatcher: Dispatcher = Arc::new(move |_, _, grant| {
        let expected = expected.clone();
        Box::pin(async move {
            assert_eq!(grant.transfer_ids, vec![expected]);
            Ok(envelope(json!({"transferIds":grant.transfer_ids})))
        })
    });
    let server = IpcServer::start(dir, dispatcher).await.unwrap();
    let mut invalid = grant();
    invalid.transfer_ids = vec!["*".into()];
    assert!(server.grant(invalid).await.is_err());
    let mut excessive = grant();
    excessive.transfer_ids = vec![transfer_id.clone(); 1001];
    assert!(server.grant(excessive).await.is_err());
    assert!(server.list_grants().await.is_empty());
    let mut explicit = grant();
    explicit.transfer_ids = vec![transfer_id.clone()];
    let authorized = server.grant(explicit).await.unwrap();
    assert_eq!(authorized.grant.transfer_ids, vec![transfer_id.clone()]);
    let config = ipc::read_config(&authorized.config_path).unwrap();
    let result = ipc::call(&config, "filemaster_sessions_list", json!({}))
        .await
        .unwrap();
    assert_eq!(result["result"]["transferIds"], json!([transfer_id]));
}
