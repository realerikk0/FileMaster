//! Real mutual-TLS and WebSocket acceptance with an isolated desktop backend.
//! These tests never capture the user's screen, inject OS input or access a vault.
use anyhow::{Context, Result};
use filemaster::{
    identity::Identity,
    model::{Entry, EntryKind, PeerEndpoint, TransferManifest, TransferState, CHUNK_SIZE},
    remote::{
        auth::{MemorySecretStore, SecretStore},
        types::{CapturedFrame, DesktopBackend, PermissionStatus, RemoteDisplay, RemoteInput},
    },
    service::Service,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    net::{SocketAddr, TcpListener},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const PASSWORD: &str = "FileMaster integration secret 2026!";
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct FakeDesktop {
    captures: AtomicUsize,
    operation_count: AtomicUsize,
    operation_delay: AtomicUsize,
    operation_started: AtomicUsize,
    cancellations: AtomicUsize,
    guarded_input_unsupported: AtomicBool,
    cancel_failed: AtomicBool,
    operation_entry_block:
        Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    physical: AtomicUsize,
    semantic_focus: AtomicUsize,
    semantic_x: AtomicUsize,
    native_unknown: AtomicBool,
    native_args: Mutex<Option<serde_json::Value>>,
    releases: AtomicUsize,
    inputs: Mutex<Vec<(String, RemoteInput)>>,
    held_keys: Mutex<HashSet<String>>,
    held_buttons: Mutex<HashSet<String>>,
    frame_padding: AtomicUsize,
    fail_next_input: AtomicBool,
    busy_next_input: AtomicBool,
    unconfirmed_busy_next_input: AtomicBool,
    unknown_input_layout_change: AtomicBool,
    manual_release_revision: AtomicUsize,
    manual_release_ack: AtomicUsize,
    clipboard: Mutex<String>,
    unavailable: AtomicBool,
    layout: Mutex<Option<Vec<RemoteDisplay>>>,
    capture_block: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    display_block: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    fail_blocked_capture: AtomicBool,
}
impl DesktopBackend for FakeDesktop {
    fn manual_release_revision(&self) -> u64 {
        self.manual_release_revision.load(Ordering::SeqCst) as u64
    }
    fn acknowledge_manual_release(&self, revision: u64) {
        self.manual_release_ack
            .store(revision as usize, Ordering::SeqCst);
    }
    fn physical_input_revision(&self) -> Option<u64> {
        Some(self.physical.load(Ordering::SeqCst) as u64)
    }
    fn cancel_operations(&self) {
        self.cancellations.fetch_add(1, Ordering::SeqCst);
    }
    fn cancellation_status(&self) -> Option<bool> {
        if self.guarded_input_unsupported.load(Ordering::SeqCst) {
            None
        } else {
            Some(!self.cancel_failed.load(Ordering::SeqCst))
        }
    }
    fn cancellation_revision(&self) -> Option<u64> {
        Some(self.cancellations.load(Ordering::SeqCst) as u64)
    }
    fn operation(&self, action: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
        use filemaster::remote::operations::{failure, success};
        use serde_json::json;
        if action == "window_state" {
            return Ok(success(
                json!({"foregroundWindow":{"windowId":"fake-window","title":"Isolated test backend","focusVersion":self.semantic_focus.load(Ordering::SeqCst),"bounds":{"x":self.semantic_x.load(Ordering::SeqCst),"y":0,"width":1000,"height":800}}}),
                "postcondition_verified",
                "verified",
            ));
        }
        if action == "input_release" {
            self.cancel_operations();
            return Ok(success(
                json!({"inputState":"released"}),
                "os_applied",
                "unverified",
            ));
        }
        let blocked = self.operation_entry_block.lock().unwrap().take();
        if let Some((started, resume)) = blocked {
            started.send(()).unwrap();
            resume
                .recv_timeout(Duration::from_secs(5))
                .context("test native dispatch not resumed")?;
        }
        if args["expectedFocusVersion"].as_u64()
            != Some(self.semantic_focus.load(Ordering::SeqCst) as u64)
        {
            let mut v = failure(args, "focus_changed", "test focus changed");
            v["result"] = json!({"inputState":"unchanged"});
            return Ok(v);
        }
        if args
            .get("expectedWindowBounds")
            .is_some_and(|b| b["x"].as_u64() != Some(self.semantic_x.load(Ordering::SeqCst) as u64))
        {
            let mut v = failure(args, "focus_changed", "test window moved");
            v["result"] = json!({"inputState":"unchanged"});
            return Ok(v);
        }
        let cancelled = args["_nativeEpoch"].as_u64().unwrap_or(u64::MAX) as usize;
        self.operation_started.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(
            self.operation_delay.load(Ordering::SeqCst) as u64,
        ));
        if self.cancellations.load(Ordering::SeqCst) != cancelled {
            let mut v = failure(args, "control_busy", "test takeover before injection");
            v["status"] = json!("cancelled");
            v["result"] = json!({"inputState":"unchanged"});
            return Ok(v);
        }
        if self.native_unknown.load(Ordering::SeqCst) {
            anyhow::bail!("test native process stopped");
        }
        *self.native_args.lock().unwrap() = Some(args.clone());
        self.operation_count.fetch_add(1, Ordering::SeqCst);
        Ok(success(
            json!({"inputState":"released"}),
            "os_applied",
            "unverified",
        ))
    }
    fn permissions(&self) -> PermissionStatus {
        PermissionStatus {
            supported: true,
            screen_recording: true,
            accessibility: true,
            session_active: !self.unavailable.load(Ordering::SeqCst),
            error: None,
        }
    }
    fn request_permissions(&self) -> Result<()> {
        Ok(())
    }
    fn displays(&self) -> Result<Vec<RemoteDisplay>> {
        if let Some((started, resume)) = self.display_block.lock().unwrap().take() {
            started.send(()).unwrap();
            resume
                .recv_timeout(Duration::from_secs(5))
                .context("test display enumeration was never resumed")?;
        }
        if let Some(layout) = self.layout.lock().unwrap().clone() {
            return Ok(layout);
        }
        Ok(vec![
            RemoteDisplay {
                id: "primary".into(),
                name: "Primary".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            RemoteDisplay {
                id: "secondary".into(),
                name: "Retina".into(),
                x: -1440,
                y: 0,
                width: 2880,
                height: 1800,
                scale_factor: 2.0,
                is_primary: false,
            },
        ])
    }
    fn capture(&self, display: &RemoteDisplay) -> Result<CapturedFrame> {
        anyhow::ensure!(self.displays()?.contains(display), "显示器布局已改变");
        if let Some((started, resume)) = self.capture_block.lock().unwrap().take() {
            started.send(()).unwrap();
            resume
                .recv_timeout(Duration::from_secs(5))
                .context("test capture was never resumed")?;
            anyhow::ensure!(
                !self.fail_blocked_capture.swap(false, Ordering::SeqCst),
                "test old native capture invalidated by display switch"
            );
        }
        let sequence = self.captures.fetch_add(1, Ordering::SeqCst) + 1;
        // A bounded JPEG SOF fixture exercises the actual wire framing and
        // dimension parser. The trailing sequence makes frame replacement
        // observable without native capture. JPEG encoding is tested separately.
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 0, 2, 0, 3, 1];
        jpeg.resize(12 + self.frame_padding.load(Ordering::SeqCst), 0);
        jpeg.extend_from_slice(&(sequence as u64).to_be_bytes());
        Ok(CapturedFrame {
            jpeg,
            width: 3,
            height: 2,
        })
    }
    fn input(&self, input: &RemoteInput, display: &RemoteDisplay) -> Result<()> {
        if self
            .unknown_input_layout_change
            .swap(false, Ordering::SeqCst)
        {
            let mut changed = display.clone();
            changed.width -= 1;
            *self.layout.lock().unwrap() = Some(vec![changed]);
            anyhow::bail!("input_state_unknown: test input release unconfirmed");
        }
        if self
            .unconfirmed_busy_next_input
            .swap(false, Ordering::SeqCst)
        {
            anyhow::bail!("control_busy: release state unconfirmed");
        }
        if self.busy_next_input.swap(false, Ordering::SeqCst) {
            // Model the Windows watchdog releasing all owned keys/buttons when
            // the foreground changes while an input was held.
            self.held_keys.lock().unwrap().clear();
            self.held_buttons.lock().unwrap().clear();
            self.manual_release_revision.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("control_busy: previous owned input expired or lost focus; press again after observation");
        }
        anyhow::ensure!(
            !self.fail_next_input.swap(false, Ordering::SeqCst),
            "test native input failure"
        );
        match input {
            RemoteInput::Key { code, down } => {
                let mut held = self.held_keys.lock().unwrap();
                if *down {
                    held.insert(code.clone());
                } else {
                    held.remove(code);
                }
            }
            RemoteInput::PointerButton { button, down } => {
                let mut held = self.held_buttons.lock().unwrap();
                if *down {
                    held.insert(button.clone());
                } else {
                    held.remove(button);
                }
            }
            RemoteInput::ReleaseAll => {
                self.held_keys.lock().unwrap().clear();
                self.held_buttons.lock().unwrap().clear();
            }
            _ => {}
        }
        self.inputs
            .lock()
            .unwrap()
            .push((display.id.clone(), input.clone()));
        Ok(())
    }
    fn release_all(&self) {
        self.held_keys.lock().unwrap().clear();
        self.held_buttons.lock().unwrap().clear();
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
    fn clipboard_get(&self) -> Result<String> {
        Ok(self.clipboard.lock().unwrap().clone())
    }
    fn clipboard_set(&self, text: &str) -> Result<()> {
        *self.clipboard.lock().unwrap() = text.into();
        Ok(())
    }
}

struct Node {
    root: tempfile::TempDir,
    app: Arc<Service>,
    desktop: Arc<FakeDesktop>,
    address: SocketAddr,
    server: tokio::task::JoinHandle<Result<()>>,
}
impl Node {
    async fn new() -> Self {
        Self::with_secret_store(Arc::new(MemorySecretStore::default())).await
    }
    async fn with_secret_store(secret_store: Arc<dyn SecretStore>) -> Self {
        Self::with_secret_store_and_preference(secret_store, false).await
    }
    async fn with_secret_store_and_preference(
        secret_store: Arc<dyn SecretStore>,
        enabled: bool,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        if enabled {
            let store = filemaster::storage::Store::new(root.path()).unwrap();
            store.put("remote:enabled", &true).unwrap();
        }
        Self::from_root(root, secret_store).await
    }
    async fn from_root(root: tempfile::TempDir, secret_store: Arc<dyn SecretStore>) -> Self {
        let desktop = Arc::new(FakeDesktop::default());
        let app = Service::with_remote_backend(root.path(), desktop.clone(), secret_store).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut settings = app.store.settings().unwrap();
        settings.listen_port = address.port();
        settings.download_dir = root.path().join("received").to_string_lossy().into();
        settings.public_ip_enabled = false;
        app.save_settings(settings).unwrap();
        let network = app.network.clone();
        let server = tokio::spawn(async move { network.serve(address).await });
        let node = Self {
            root,
            app,
            desktop,
            address,
            server,
        };
        for _ in 0..100 {
            if node
                .client(&node.app.identity)
                .get(format!("https://{address}/v1/hello"))
                .send()
                .await
                .is_ok()
            {
                return node;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("test mutual-TLS listener did not start");
    }
    fn client(&self, identity: &Identity) -> reqwest::Client {
        reqwest::Client::builder()
            .use_preconfigured_tls(
                identity
                    .client_config(
                        Some(self.app.identity.device_id.clone()),
                        Arc::new(Mutex::new(None)),
                    )
                    .unwrap(),
            )
            .no_proxy()
            .https_only(true)
            .http1_only()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap()
    }
    async fn host(&self) {
        self.app.remote.set_enabled(true).await.unwrap();
    }
    async fn peer(&self, host: &Node) -> PeerEndpoint {
        let mut peer = self
            .app
            .network
            .connect(&host.address.to_string())
            .await
            .unwrap();
        if !peer.remote_authorized {
            let code = host.app.network.pairing.generate_code().unwrap();
            peer = self
                .app
                .network
                .pair(&host.address.to_string(), &code.code)
                .await
                .unwrap();
        }
        assert!(peer.remote_supported && peer.paired && peer.remote_authorized);
        peer.peer
    }
}
impl Drop for Node {
    fn drop(&mut self) {
        self.app.remote.shutdown();
        self.server.abort();
    }
}

async fn until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("remote state did not converge within five seconds");
}

fn manifest(data: &[u8]) -> TransferManifest {
    let hash = hex::encode(Sha256::digest(data));
    TransferManifest {
        id: uuid::Uuid::new_v4().to_string(),
        chunk_size: CHUNK_SIZE,
        total_bytes: data.len() as u64,
        entries: vec![Entry {
            id: "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5".into(),
            relative_path: "远控同时传输.txt".into(),
            kind: EntryKind::File,
            size: data.len() as u64,
            sha256: Some(hash.clone()),
            chunk_hashes: vec![hash],
        }],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_session_handles_input_clipboard_displays_and_parallel_file_transfer() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    // An obsolete receive-disabled preference does not override device authorization.
    controller.peer(&host).await;
    let mut settings = host.app.store.settings().unwrap();
    settings.receive_enabled = false;
    host.app.save_settings(settings.clone()).unwrap();
    let view = controller
        .app
        .network
        .connect(&host.address.to_string())
        .await
        .unwrap();
    assert_eq!(view.status, "ready");
    assert!(view.remote_supported);
    let peer = view.peer;
    let id = controller.app.remote.connect(peer.clone()).await.unwrap();
    until(|| {
        controller
            .app
            .remote
            .frame(&id)
            .is_ok_and(|bytes| !bytes.is_empty())
    })
    .await;
    assert_eq!(host.app.remote.status().session.as_ref().unwrap().id, id);
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::Key {
                code: "KeyA".into(),
                down: true,
            },
            Some(1),
        )
        .await
        .unwrap();
    until(|| !host.desktop.inputs.lock().unwrap().is_empty()).await;
    controller
        .app
        .remote
        .clipboard(&id, Some("中文文本 😀\nsecond line".into()))
        .await
        .unwrap();
    assert_eq!(
        controller.app.remote.clipboard(&id, None).await.unwrap(),
        "中文文本 😀\nsecond line"
    );
    controller
        .app
        .remote
        .select_display(&id, "secondary".into())
        .await
        .unwrap();
    until(|| {
        controller
            .app
            .remote
            .status()
            .session
            .is_some_and(|s| s.display_id == "secondary")
    })
    .await;
    controller
        .app
        .remote
        .input(&id, RemoteInput::PointerMove { x: 0.5, y: 0.25 }, Some(2))
        .await
        .unwrap();
    until(|| {
        host.desktop
            .inputs
            .lock()
            .unwrap()
            .iter()
            .any(|(display, input)| {
                display == "secondary" && matches!(input, RemoteInput::PointerMove { .. })
            })
    })
    .await;

    let contender = Node::new().await;
    let second_id = contender
        .app
        .remote
        .connect(contender.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&contender, &second_id).await, 1);
    assert_eq!(host.app.remote.status().sessions.len(), 2);
    assert_eq!(
        contender.app.remote.status().session.unwrap().display_id,
        "primary",
        "another viewer must keep an independent display selection"
    );
    settings.receive_enabled = true;
    host.app.save_settings(settings).unwrap();
    let data = b"verified bytes while desktop frames and input are active";
    let transfer = manifest(data);
    controller
        .app
        .network
        .send_create(&peer, &transfer)
        .await
        .unwrap();
    let (file, input) = tokio::join!(
        controller.app.network.send_chunk(
            &peer,
            &transfer.id,
            "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5",
            0,
            data.to_vec()
        ),
        controller.app.remote.input(
            &id,
            RemoteInput::Key {
                code: "KeyA".into(),
                down: false
            },
            Some(2)
        ),
    );
    file.unwrap();
    input.unwrap();
    let completed = controller
        .app
        .network
        .send_complete(&peer, &transfer.id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let saved =
        std::path::Path::new(completed.target_dir.as_ref().unwrap()).join("远控同时传输.txt");
    assert_eq!(std::fs::read(saved).unwrap(), data);
    assert!(host.app.remote.status().session.is_some());
    controller.app.remote.disconnect(Some(&id)).await;
    until(|| host.app.remote.status().sessions.len() == 1).await;
    assert_eq!(host.app.remote.status().session.unwrap().id, second_id);
    assert_eq!(next_frame_revision(&contender, &second_id).await, 1);
    contender.app.remote.disconnect(Some(&second_id)).await;
    until(|| host.app.remote.status().sessions.is_empty()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_session_requires_host_switch_and_revocation_releases_input() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    let peer = controller.peer(&host).await;
    assert!(controller.app.remote.connect(peer.clone()).await.is_err());
    host.host().await;
    let id = controller.app.remote.connect(peer.clone()).await.unwrap();
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            Some(1),
        )
        .await
        .unwrap();
    until(|| !host.desktop.held_buttons.lock().unwrap().is_empty()).await;
    host.app
        .network
        .pairing
        .revoke(&controller.app.identity.device_id)
        .await
        .unwrap();
    host.app
        .remote
        .revoke_peer(&controller.app.identity.device_id)
        .await;
    until(|| controller.app.remote.status().session.is_none()).await;
    assert!(host.desktop.held_buttons.lock().unwrap().is_empty());
    assert!(controller.app.remote.connect(peer).await.is_err());
}

#[derive(Deserialize)]
struct Grant {
    id: String,
    token: String,
}

async fn raw_auth(controller: &Node, host: &Node) -> Grant {
    controller.peer(host).await;
    host.client(&controller.app.identity)
        .post(format!("https://{}/v2/remote/sessions", host.address))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_token_is_bound_to_tls_certificate_and_never_in_status_or_sqlite() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    let attacker = Node::new().await;
    host.host().await;
    let grant = raw_auth(&controller, &host).await;
    let foreign = host.client(&attacker.app.identity);
    let url = format!("https://{}/v2/remote/sessions/{}", host.address, grant.id);
    let rejected = foreign
        .post(format!("{url}/end"))
        .bearer_auth(&grant.token)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::UNAUTHORIZED);
    for role in ["frames", "control"] {
        let response = foreign
            .get(format!("{url}/{role}"))
            .bearer_auth(&grant.token)
            .header("Connection", "upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
    assert!(host.app.remote.status().session.is_some());
    assert_eq!(host.desktop.captures.load(Ordering::SeqCst), 0);
    assert!(host.desktop.inputs.lock().unwrap().is_empty());
    let status = serde_json::to_string(&host.app.remote.status()).unwrap();
    let snapshot = serde_json::to_string(&host.app.snapshot().unwrap()).unwrap();
    for json in [&status, &snapshot] {
        assert!(!json.contains(&grant.token));
        assert!(!json.contains(PASSWORD));
    }
    for filename in ["filemaster.sqlite3", "filemaster.sqlite3-wal"] {
        if let Ok(bytes) = std::fs::read(host.root.path().join(filename)) {
            assert!(!bytes
                .windows(PASSWORD.len())
                .any(|part| part == PASSWORD.as_bytes()));
            assert!(!bytes
                .windows(grant.token.len())
                .any(|part| part == grant.token.as_bytes()));
        }
    }
    let owner = host.client(&controller.app.identity);
    let response = owner
        .post(format!("{url}/end"))
        .bearer_auth(&grant.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(host.app.remote.status().session.is_none());
    let replay = owner
        .post(format!("{url}/end"))
        .bearer_auth(&grant.token)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpaired_devices_and_legacy_password_routes_cannot_control_desktop() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    let client = host.client(&controller.app.identity);
    let rejected = client
        .post(format!("https://{}/v2/remote/sessions", host.address))
        .send()
        .await
        .unwrap();
    assert!(!rejected.status().is_success());
    for path in ["auth/start", "auth/finish"] {
        let response = client
            .post(format!("https://{}/v2/remote/{path}", host.address))
            .json(&serde_json::json!({"password":PASSWORD}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    }
    assert_eq!(host.desktop.captures.load(Ordering::SeqCst), 0);
    assert!(host.desktop.inputs.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_hello_cache_requires_real_pairing_before_remote_access() {
    let _serial = SERIAL.lock().await;
    for already_migrated in [false, true] {
        let host_root = tempfile::tempdir().unwrap();
        let controller_root = tempfile::tempdir().unwrap();
        let host_identity = Arc::new(Identity::load_or_create(host_root.path()).unwrap());
        let controller_identity =
            Arc::new(Identity::load_or_create(controller_root.path()).unwrap());
        for (root, local, peer) in [
            (&host_root, &host_identity, &controller_identity),
            (&controller_root, &controller_identity, &host_identity),
        ] {
            let store = Arc::new(filemaster::storage::Store::new(root.path()).unwrap());
            // Old versions cached any TLS hello sender without asking for its remote password.
            store
                .put(
                    &format!("known:{}", peer.device_id),
                    &PeerEndpoint {
                        address: "127.0.0.1:39871".into(),
                        device_id: peer.device_id.clone(),
                        fingerprint: peer.device_id.clone(),
                        device_name: "Hello-only legacy peer".into(),
                    },
                )
                .unwrap();
            store.put("remote:enabled", &true).unwrap();
            if already_migrated {
                let pairing = filemaster::pairing::Pairing::new(store, local.clone());
                assert!(pairing.is_paired(&peer.device_id));
            }
        }
        let host = Node::from_root(host_root, Arc::new(UnreadableSecretStore)).await;
        let controller =
            Node::from_root(controller_root, Arc::new(MemorySecretStore::default())).await;
        assert!(host.app.remote.status().enabled);
        let view = controller
            .app
            .network
            .connect(&host.address.to_string())
            .await
            .unwrap();
        assert_eq!(view.status, "ready");
        assert!(view.paired && view.remote_supported);
        assert!(!view.remote_authorized);
        // The migration still preserves ordinary text/file authorization.
        controller
            .app
            .network
            .send_text(&view.peer, &uuid::Uuid::new_v4().to_string(), "Legacy text")
            .await
            .unwrap();
        assert!(controller
            .app
            .remote
            .connect(view.peer.clone())
            .await
            .is_err());
        // Bypassing the client UI and hello cannot bypass host-side admission.
        let rejected = host
            .client(&controller.app.identity)
            .post(format!("https://{}/v2/remote/sessions", host.address))
            .send()
            .await
            .unwrap();
        assert!(!rejected.status().is_success());
        assert!(rejected.text().await.unwrap().contains("重新验证"));
        assert!(host.app.remote.status().sessions.is_empty());
        assert_eq!(host.desktop.captures.load(Ordering::SeqCst), 0);

        // `paired` was already true: this must perform OPAQUE instead of returning early.
        let code = host.app.network.pairing.generate_code().unwrap();
        let verified = controller
            .app
            .network
            .pair(&host.address.to_string(), &code.code)
            .await
            .unwrap();
        assert!(verified.paired && verified.remote_authorized);
        assert!(host
            .app
            .network
            .pairing
            .is_remote_authorized(&controller.app.identity.device_id));
        assert!(host.app.remote.status().enabled);
        let id = controller.app.remote.connect(verified.peer).await.unwrap();
        next_frame_revision(&controller, &id).await;
        controller.app.remote.disconnect(Some(&id)).await;
    }
}

async fn next_frame_revision(node: &Node, id: &str) -> u64 {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let bytes = node.app.remote.frame(id).unwrap();
            if !bytes.is_empty() {
                assert!(bytes.len() > 16, "frame IPC must preserve the wire header");
                assert_eq!(u32::from_be_bytes(bytes[8..12].try_into().unwrap()), 3);
                assert_eq!(u32::from_be_bytes(bytes[12..16].try_into().unwrap()), 2);
                return u64::from_be_bytes(bytes[..8].try_into().unwrap());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unplug_and_geometry_changes_refresh_metadata_release_input_and_reject_old_frames() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&controller, &id).await, 1);
    // Native release_all invalidates a capture already in flight. Its delayed
    // error belongs to revision 1 and must not end the new revision 2 session.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    host.desktop
        .fail_blocked_capture
        .store(true, Ordering::SeqCst);
    *host.desktop.capture_block.lock().unwrap() = Some((started_tx, resume_rx));
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    controller
        .app
        .remote
        .select_display(&id, "secondary".into())
        .await
        .unwrap();
    resume_tx.send(()).unwrap();
    assert_eq!(next_frame_revision(&controller, &id).await, 2);
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::Key {
                code: "ShiftLeft".into(),
                down: true,
            },
            Some(2),
        )
        .await
        .unwrap();
    until(|| !host.desktop.inputs.lock().unwrap().is_empty()).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    let primary = host.desktop.displays().unwrap().remove(0);
    *host.desktop.layout.lock().unwrap() = Some(vec![primary.clone()]);
    until(|| {
        controller
            .app
            .remote
            .status()
            .session
            .is_some_and(|s| s.display_id == "primary" && s.displays.len() == 1)
    })
    .await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert_eq!(host.app.remote.status().session.unwrap().id, id);
    assert_eq!(next_frame_revision(&controller, &id).await, 3);
    let input_count = host.desktop.inputs.lock().unwrap().len();
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            Some(2),
        )
        .await
        .unwrap();
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            None,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        host.desktop.inputs.lock().unwrap().len(),
        input_count,
        "old or missing painted-frame revision must never inject a click"
    );
    assert!(controller
        .app
        .remote
        .input(&id, RemoteInput::Paste, Some(2))
        .await
        .unwrap_err()
        .to_string()
        .contains("重新粘贴"));
    // Hold one old-revision capture while the independent control stream
    // publishes a new layout, then ensure the old frame never reaches IPC.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *host.desktop.capture_block.lock().unwrap() = Some((started_tx, resume_rx));
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    let mut resized = primary;
    resized.width = 1600;
    *host.desktop.layout.lock().unwrap() = Some(vec![resized]);
    // Send immediately: host-side enumeration must reject the old geometry
    // even if the two-second periodic refresh has not run yet.
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            Some(3),
        )
        .await
        .unwrap();
    until(|| {
        controller
            .app
            .remote
            .status()
            .session
            .is_some_and(|s| s.displays[0].width == 1600)
    })
    .await;
    assert_eq!(host.desktop.inputs.lock().unwrap().len(), input_count);
    resume_tx.send(()).unwrap();
    assert_eq!(next_frame_revision(&controller, &id).await, 4);
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            Some(4),
        )
        .await
        .unwrap();
    until(|| host.desktop.inputs.lock().unwrap().len() > input_count).await;
    controller
        .app
        .remote
        .input(&id, RemoteInput::ReleaseAll, None)
        .await
        .unwrap();
    until(|| host.desktop.held_buttons.lock().unwrap().is_empty()).await;
    // Permission/lock failure must retain a meaningful reason at the controller.
    host.desktop.unavailable.store(true, Ordering::SeqCst);
    until(|| controller.app.remote.status().session.is_none()).await;
    let error = controller.app.remote.status().error.unwrap();
    assert!(
        error.contains("权限") || error.contains("锁定"),
        "missing host terminal reason: {error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asynchronous_shutdown_blocks_late_connections_and_preserves_enabled_preference() {
    let _serial = SERIAL.lock().await;
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    let peer = controller.peer(&host).await;
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *host.desktop.display_block.lock().unwrap() = Some((started_tx, resume_rx));
    let remote = controller.app.remote.clone();
    let connect = tokio::spawn(async move { remote.connect(peer).await });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    let remote = controller.app.remote.clone();
    let stopping = tokio::spawn(async move { remote.shutdown_async().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !stopping.is_finished(),
        "shutdown must drain the held outgoing handshake"
    );
    resume_tx.send(()).unwrap();
    stopping.await.unwrap();
    assert!(connect.await.unwrap().is_err());
    assert!(controller.app.remote.status().session.is_none());
    until(|| host.app.remote.status().session.is_none()).await;
    host.app.remote.shutdown_async().await;
    assert_eq!(
        host.app.store.get::<bool>("remote:enabled").unwrap(),
        Some(true)
    );
    assert!(!host.app.remote.status().enabled);
    assert!(host.app.remote.set_enabled(true).await.is_err());
    let fresh = Node::new().await;
    assert!(fresh
        .app
        .remote
        .connect(fresh.peer(&host).await)
        .await
        .is_err());
    assert!(host.app.remote.status().session.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabling_revokes_live_sessions_and_pending_proofs_even_if_sqlite_write_fails() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    controller
        .app
        .remote
        .input(
            &id,
            RemoteInput::Key {
                code: "ShiftLeft".into(),
                down: true,
            },
            Some(1),
        )
        .await
        .unwrap();
    until(|| !host.desktop.inputs.lock().unwrap().is_empty()).await;
    let releases = host.desktop.releases.load(Ordering::SeqCst);
    let database = rusqlite::Connection::open(host.root.path().join("filemaster.sqlite3")).unwrap();
    database.execute_batch("CREATE TRIGGER fail_remote_preference BEFORE UPDATE OF value ON kv WHEN NEW.key='remote:enabled' BEGIN SELECT RAISE(ABORT, 'injected preference write failure'); END;").unwrap();
    let error = host.app.remote.set_enabled(false).await.unwrap_err();
    assert!(error.to_string().contains("本机远控已关闭，但无法保存"));
    assert!(!host.app.remote.status().enabled);
    assert!(host.app.remote.status().session.is_none());
    assert!(host.desktop.releases.load(Ordering::SeqCst) > releases);
    until(|| controller.app.remote.status().session.is_none()).await;
    assert_eq!(
        host.app.store.get::<bool>("remote:enabled").unwrap(),
        Some(true),
        "the injected database failure must leave the persisted preference unchanged"
    );
    database
        .execute_batch("DROP TRIGGER fail_remote_preference;")
        .unwrap();
    host.app.remote.set_enabled(true).await.unwrap();
}

struct UnreadableSecretStore;
impl SecretStore for UnreadableSecretStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        anyhow::bail!("private fixture credential-store error")
    }
    fn save(&self, _: &[u8]) -> Result<()> {
        anyhow::bail!("private fixture credential-store error")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_preserves_remote_preference_without_requiring_legacy_credentials() {
    let _serial = SERIAL.lock().await;
    let host = Node::with_secret_store_and_preference(Arc::new(UnreadableSecretStore), true).await;
    let controller = Node::new().await;
    assert!(host.app.remote.status().enabled && host.app.remote.status().available);
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    controller.app.remote.end(Some(&id), None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_frames_replace_unconsumed_ipc_frames_instead_of_accumulating_a_backlog() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    next_frame_revision(&controller, &id).await;
    let baseline = host.desktop.captures.load(Ordering::SeqCst);
    // Leave IPC completely unpolled while at least eight more frames arrive.
    until(|| host.desktop.captures.load(Ordering::SeqCst) >= baseline + 8).await;
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *host.desktop.capture_block.lock().unwrap() = Some((started_tx, resume_rx));
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    let produced = host.desktop.captures.load(Ordering::SeqCst) as u64;
    // The producer is now paused; allow the local TLS reader to drain the wire.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let frame = controller.app.remote.frame(&id).unwrap();
    assert_eq!(frame.len(), 16 + 12 + 8);
    let delivered = u64::from_be_bytes(frame[frame.len() - 8..].try_into().unwrap());
    assert_eq!(
        delivered, produced,
        "the first IPC poll must return the newest frame, not the oldest queued one"
    );
    assert_eq!(
        controller.app.remote.frame(&id).unwrap(),
        frame,
        "independent consumers must observe the same latest immutable snapshot"
    );
    resume_tx.send(()).unwrap();
    assert!(host.app.remote.status().session.is_some());
}

async fn input_barrier(controller: &Node, id: &str, input: RemoteInput, revision: u64) {
    controller
        .app
        .remote
        .input(id, input, Some(revision))
        .await
        .unwrap();
    // Both requests use the same ordered control stream. The clipboard reply
    // confirms the preceding input has been processed at the host.
    controller.app.remote.clipboard(id, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_controllers_share_frames_activity_and_capacity_without_mixing_displays() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    host.host().await;
    let mut controllers = Vec::new();
    for _ in 0..4 {
        let controller = Node::new().await;
        let id = controller
            .app
            .remote
            .connect(controller.peer(&host).await)
            .await
            .unwrap();
        assert_eq!(next_frame_revision(&controller, &id).await, 1);
        controllers.push((controller, id));
    }
    let expected: HashSet<_> = controllers
        .iter()
        .map(|(node, _)| node.app.identity.device_id.clone())
        .collect();
    assert_eq!(host.app.remote.status().max_participants, 4);
    assert_eq!(host.app.remote.status().sessions.len(), 4);
    for (controller, _) in &controllers {
        until(|| {
            controller
                .app
                .remote
                .status()
                .session
                .is_some_and(|session| session.collaboration && session.participants.len() == 4)
        })
        .await;
        let session = controller.app.remote.status().session.unwrap();
        assert_eq!(
            session
                .participants
                .iter()
                .map(|p| p.id.clone())
                .collect::<HashSet<_>>(),
            expected
        );
        assert!(session
            .participants
            .iter()
            .all(|p| !p.name.is_empty() && !p.address.is_empty()));
    }
    let sampled_at = std::time::Instant::now();
    let captures = host.desktop.captures.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let capture_delta = host.desktop.captures.load(Ordering::SeqCst) - captures;
    let allowance = sampled_at.elapsed().as_millis().div_ceil(67) as usize + 2;
    assert!(
        capture_delta > 0 && capture_delta <= allowance,
        "four viewers must share capture work: {capture_delta} captures, allowance {allowance}"
    );
    let fifth = Node::new().await;
    let rejected = fifth
        .app
        .remote
        .connect(fifth.peer(&host).await)
        .await
        .unwrap_err();
    assert!(
        rejected.to_string().contains('4'),
        "capacity rejection: {rejected}"
    );
    assert_eq!(host.app.remote.status().sessions.len(), 4);

    for (index, (controller, id)) in controllers.iter().enumerate() {
        input_barrier(
            controller,
            id,
            RemoteInput::PointerMove {
                x: 0.1 + index as f64 / 10.0,
                y: 0.5,
            },
            1,
        )
        .await;
    }
    for (controller, _) in &controllers {
        until(|| {
            controller.app.remote.status().session.is_some_and(|s| {
                s.participants.len() == 4 && s.participants.iter().all(|p| p.active)
            })
        })
        .await;
    }
    // Input activity expires independently of the regular two-second heartbeat.
    for (controller, _) in &controllers {
        until(|| {
            controller.app.remote.status().session.is_some_and(|s| {
                s.participants.len() == 4 && s.participants.iter().all(|p| !p.active)
            })
        })
        .await;
    }
    let (first, first_id) = &controllers[0];
    first
        .app
        .remote
        .select_display(first_id, "secondary".into())
        .await
        .unwrap();
    assert_eq!(next_frame_revision(first, first_id).await, 2);
    for (controller, id) in &controllers[1..] {
        assert_eq!(
            controller.app.remote.status().session.unwrap().display_id,
            "primary"
        );
        assert_eq!(next_frame_revision(controller, id).await, 1);
    }
    first.app.remote.disconnect(Some(first_id)).await;
    for (controller, id) in &controllers[1..] {
        until(|| {
            controller
                .app
                .remote
                .status()
                .session
                .is_some_and(|s| s.participants.len() == 3)
        })
        .await;
        assert_eq!(next_frame_revision(controller, id).await, 1);
    }
    assert_eq!(host.app.remote.status().sessions.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_ownership_survives_another_viewers_release_switch_and_disconnect() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let first = Node::new().await;
    let second = Node::new().await;
    host.host().await;
    let first_id = first
        .app
        .remote
        .connect(first.peer(&host).await)
        .await
        .unwrap();
    let second_id = second
        .app
        .remote
        .connect(second.peer(&host).await)
        .await
        .unwrap();
    next_frame_revision(&first, &first_id).await;
    next_frame_revision(&second, &second_id).await;
    let key = |down| RemoteInput::Key {
        code: "ShiftLeft".into(),
        down,
    };
    let button = |down| RemoteInput::PointerButton {
        button: "left".into(),
        down,
    };

    input_barrier(&first, &first_id, key(true), 1).await;
    input_barrier(&first, &first_id, button(true), 1).await;
    input_barrier(&second, &second_id, RemoteInput::Paste, 1).await;
    until(|| {
        second.app.remote.status().session.is_some_and(|session| {
            session
                .notice
                .is_some_and(|notice| notice.contains("其他协作者"))
        })
    })
    .await;
    assert_eq!(host.app.remote.status().sessions.len(), 2);
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    assert!(
        !host
            .desktop
            .inputs
            .lock()
            .unwrap()
            .iter()
            .any(|(_, input)| { matches!(input, RemoteInput::Key { code, .. } if code == "KeyV") }),
        "a rejected paste must not inject a partial shortcut"
    );
    // An observer cannot fabricate an up-event for someone else's held input.
    input_barrier(&second, &second_id, key(false), 1).await;
    input_barrier(&second, &second_id, button(false), 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    input_barrier(&second, &second_id, RemoteInput::ReleaseAll, 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));

    input_barrier(&second, &second_id, key(true), 1).await;
    input_barrier(&second, &second_id, button(true), 1).await;
    assert_eq!(
        host.desktop
            .inputs
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, input)| {
                matches!(input, RemoteInput::Key { code, down: true } if code == "ShiftLeft")
            })
            .count(),
        1,
        "shared hold must produce one physical key-down"
    );
    input_barrier(&first, &first_id, RemoteInput::ReleaseAll, 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    input_barrier(&first, &first_id, key(true), 1).await;
    input_barrier(&first, &first_id, button(true), 1).await;
    first
        .app
        .remote
        .select_display(&first_id, "secondary".into())
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&first, &first_id).await, 2);
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    input_barrier(&first, &first_id, key(true), 2).await;
    input_barrier(&first, &first_id, button(true), 2).await;
    first.app.remote.shutdown();
    until(|| host.app.remote.status().sessions.len() == 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    assert_eq!(next_frame_revision(&second, &second_id).await, 1);
    input_barrier(&second, &second_id, key(false), 1).await;
    input_barrier(&second, &second_id, button(false), 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert!(host.desktop.held_buttons.lock().unwrap().is_empty());
    input_barrier(&second, &second_id, RemoteInput::Paste, 1).await;
    assert!(
        host.desktop
            .inputs
            .lock()
            .unwrap()
            .iter()
            .any(|(_, input)| {
                matches!(input, RemoteInput::Key { code, down: true } if code == "KeyV")
            }),
        "paste must succeed after the conflicting holder releases"
    );
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert!(host.desktop.held_buttons.lock().unwrap().is_empty());
    assert!(second.app.remote.status().session.unwrap().notice.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_tls_identity_cannot_join_twice_and_hosting_cannot_start_an_outbound_session() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    let another_host = Node::new().await;
    host.host().await;
    another_host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    // Bypass the controller's own single-outbound guard: the actual TLS host
    // must independently reject a second session from the authenticated device.
    let rejected = host
        .client(&controller.app.identity)
        .post(format!("https://{}/v2/remote/sessions", host.address))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(rejected.text().await.unwrap().contains("设备"));
    assert_eq!(host.app.remote.status().sessions.len(), 1);
    assert!(host
        .app
        .remote
        .connect(host.peer(&another_host).await)
        .await
        .is_err());
    assert!(controller
        .app
        .remote
        .connect(controller.peer(&another_host).await)
        .await
        .is_err());
    assert_eq!(next_frame_revision(&controller, &id).await, 1);
    assert!(another_host.app.remote.status().sessions.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabling_and_shutdown_revoke_every_participant() {
    let _serial = SERIAL.lock().await;
    for operation in ["disable", "shutdown"] {
        let host = Node::new().await;
        let first = Node::new().await;
        let second = Node::new().await;
        host.host().await;
        let first_id = first
            .app
            .remote
            .connect(first.peer(&host).await)
            .await
            .unwrap();
        let second_id = second
            .app
            .remote
            .connect(second.peer(&host).await)
            .await
            .unwrap();
        input_barrier(
            &first,
            &first_id,
            RemoteInput::Key {
                code: "KeyA".into(),
                down: true,
            },
            1,
        )
        .await;
        input_barrier(
            &second,
            &second_id,
            RemoteInput::PointerButton {
                button: "left".into(),
                down: true,
            },
            1,
        )
        .await;
        match operation {
            "disable" => host.app.remote.set_enabled(false).await.unwrap(),
            _ => host.app.remote.shutdown_async().await,
        }
        until(|| {
            first.app.remote.status().sessions.is_empty()
                && second.app.remote.status().sessions.is_empty()
        })
        .await;
        assert!(host.app.remote.status().sessions.is_empty(), "{operation}");
        assert!(
            host.desktop.held_keys.lock().unwrap().is_empty(),
            "{operation}"
        );
        assert!(
            host.desktop.held_buttons.lock().unwrap().is_empty(),
            "{operation}"
        );
    }
}

type RawSocket =
    tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

async fn raw_socket(controller: &Node, host: &Node, grant: &Grant, role: &str) -> RawSocket {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let stream = tokio::net::TcpStream::connect(host.address).await.unwrap();
    let config = controller
        .app
        .identity
        .client_config(
            Some(host.app.identity.device_id.clone()),
            Arc::new(Mutex::new(None)),
        )
        .unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(
            rustls::pki_types::ServerName::IpAddress(host.address.ip().into()),
            stream,
        )
        .await
        .unwrap();
    let mut request = format!(
        "wss://{}/v2/remote/sessions/{}/{role}",
        host.address, grant.id
    )
    .into_client_request()
    .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", grant.token).parse().unwrap(),
    );
    // Intentionally omit x-filemaster-collaboration, as a 0.3.0 controller does.
    tokio_tungstenite::client_async(request, tls)
        .await
        .unwrap()
        .0
}

async fn raw_json(socket: &mut RawSocket) -> serde_json::Value {
    let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_controller_gets_only_v1_messages_while_new_controllers_collaborate() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let legacy = Node::new().await;
    let modern = Node::new().await;
    host.host().await;
    let grant = raw_auth(&legacy, &host).await;
    let mut control = raw_socket(&legacy, &host, &grant, "control").await;
    assert_eq!(raw_json(&mut control).await["type"], "metadata");
    let mut frames = raw_socket(&legacy, &host, &grant, "frames").await;
    let id = modern
        .app
        .remote
        .connect(modern.peer(&host).await)
        .await
        .unwrap();
    until(|| {
        modern
            .app
            .remote
            .status()
            .session
            .is_some_and(|s| s.collaboration && s.participants.len() == 2)
    })
    .await;
    input_barrier(&modern, &id, RemoteInput::PointerMove { x: 0.5, y: 0.5 }, 1).await;
    let message = serde_json::json!({"type":"input", "input":{"type":"key", "code":"KeyA", "down":true}, "revision":1});
    control
        .send(tokio_tungstenite::tungstenite::Message::Text(
            message.to_string().into(),
        ))
        .await
        .unwrap();
    control
        .send(tokio_tungstenite::tungstenite::Message::Text(
            "{\"type\":\"heartbeat\"}".into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        raw_json(&mut control).await["type"],
        "pong",
        "legacy decoder must never receive collaboration messages"
    );
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    let frame = tokio::time::timeout(Duration::from_secs(5), frames.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(frame.is_binary());
    assert_eq!(next_frame_revision(&modern, &id).await, 1);
    input_barrier(
        &modern,
        &id,
        RemoteInput::Key {
            code: "ShiftLeft".into(),
            down: true,
        },
        1,
    )
    .await;
    input_barrier(
        &modern,
        &id,
        RemoteInput::PointerButton {
            button: "left".into(),
            down: true,
        },
        1,
    )
    .await;
    assert!(modern
        .app
        .remote
        .input(
            &id,
            RemoteInput::Key {
                code: "Bogus".into(),
                down: true
            },
            Some(1)
        )
        .await
        .is_err());
    // The host must validate again for a raw/older controller and release only
    // the offending session, even while another participant holds a drag.
    let invalid = serde_json::json!({"type":"input", "input":{"type":"key", "code":"Bogus", "down":true}, "revision":1});
    control
        .send(tokio_tungstenite::tungstenite::Message::Text(
            invalid.to_string().into(),
        ))
        .await
        .unwrap();
    assert_eq!(raw_json(&mut control).await["type"], "error");
    until(|| host.app.remote.status().sessions.len() == 1).await;
    assert!(!host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    assert_eq!(next_frame_revision(&modern, &id).await, 1);
    input_barrier(&modern, &id, RemoteInput::ReleaseAll, 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert!(host.desktop.held_buttons.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_frame_socket_does_not_block_another_viewers_frames_or_control() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let stalled = Node::new().await;
    let healthy = Node::new().await;
    host.host().await;
    // Large bounded frames fill the stalled TCP receive window quickly, while
    // preserving the valid JPEG header used by the ordinary client parser.
    host.desktop
        .frame_padding
        .store(1024 * 1024, Ordering::SeqCst);
    let grant = raw_auth(&stalled, &host).await;
    let mut control = raw_socket(&stalled, &host, &grant, "control").await;
    assert_eq!(raw_json(&mut control).await["type"], "metadata");
    let _unread_frames = raw_socket(&stalled, &host, &grant, "frames").await;
    let id = healthy
        .app
        .remote
        .connect(healthy.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&healthy, &id).await, 1);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let baseline = host.desktop.captures.load(Ordering::SeqCst);
    input_barrier(
        &healthy,
        &id,
        RemoteInput::PointerMove { x: 0.3, y: 0.4 },
        1,
    )
    .await;
    assert_eq!(next_frame_revision(&healthy, &id).await, 1);
    until(|| host.desktop.captures.load(Ordering::SeqCst) >= baseline + 10).await;
    assert_eq!(next_frame_revision(&healthy, &id).await, 1);
    assert!(healthy.app.remote.status().session.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsupported_guarded_input_does_not_lock_manual_controls() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    host.host().await;
    host.desktop
        .guarded_input_unsupported
        .store(true, Ordering::SeqCst);
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    let revision = next_frame_revision(&controller, &id).await;
    let generation = controller
        .app
        .remote
        .status()
        .session
        .unwrap()
        .session_generation;
    let response = controller
        .app
        .remote
        .automation(
            "control_acquire",
            serde_json::json!({
                "sessionId": id,
                "sessionGeneration": generation,
                "requestId": uuid::Uuid::new_v4().to_string()
            }),
            "desktop-ui",
        )
        .await
        .unwrap();
    assert_eq!(response["status"], "failed");
    assert_eq!(response["error"]["code"], "unsupported");
    assert!(response["result"]["controlLeaseId"].is_null());
    input_barrier(
        &controller,
        &id,
        RemoteInput::Key {
            code: "KeyA".into(),
            down: true,
        },
        revision,
    )
    .await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    assert!(!host
        .app
        .store
        .get::<bool>("operation:input_uncertain")
        .unwrap()
        .unwrap_or(false));
    input_barrier(&controller, &id, RemoteInput::ReleaseAll, revision).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watchdog_control_busy_preserves_session_and_resynchronizes_held_inputs() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&controller, &id).await, 1);
    let key = |down| RemoteInput::Key {
        code: "KeyA".into(),
        down,
    };
    input_barrier(&controller, &id, key(true), 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));

    host.desktop.busy_next_input.store(true, Ordering::SeqCst);
    // A new input encounters the automatic release while going through the
    // real TLS control socket. The following clipboard reply is an ordering
    // barrier proving the host processed it without tearing down the session.
    input_barrier(
        &controller,
        &id,
        RemoteInput::PointerMove { x: 0.5, y: 0.5 },
        1,
    )
    .await;
    assert!(controller.app.remote.status().session.is_some());
    assert!(host.app.remote.status().session.is_some());
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert_eq!(host.desktop.manual_release_ack.load(Ordering::SeqCst), 1);

    // Queued events based on the old painted frame cannot revive an input
    // after the watchdog has released it.
    input_barrier(&controller, &id, key(true), 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    until(|| {
        controller.app.remote.frame(&id).is_ok_and(|bytes| {
            bytes.len() > 16 && u64::from_be_bytes(bytes[..8].try_into().unwrap()) == 2
        })
    })
    .await;

    // The same key can be pressed again after a fresh frame, rather than being
    // suppressed by a stale logical owner, and is then explicitly released.
    input_barrier(&controller, &id, key(true), 2).await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    input_barrier(&controller, &id, key(false), 2).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert_eq!(next_frame_revision(&controller, &id).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watchdog_release_before_next_input_invalidates_all_participants_frames() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let first = Node::new().await;
    let second = Node::new().await;
    host.host().await;
    let first_id = first
        .app
        .remote
        .connect(first.peer(&host).await)
        .await
        .unwrap();
    let second_id = second
        .app
        .remote
        .connect(second.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&first, &first_id).await, 1);
    assert_eq!(next_frame_revision(&second, &second_id).await, 1);
    let key = |code: &str, down| RemoteInput::Key {
        code: code.into(),
        down,
    };
    input_barrier(&first, &first_id, key("KeyA", true), 1).await;
    input_barrier(&second, &second_id, key("KeyB", true), 1).await;
    // Simulate an independent native watchdog tick before host_control starts.
    host.desktop.held_keys.lock().unwrap().clear();
    host.desktop
        .manual_release_revision
        .fetch_add(1, Ordering::SeqCst);
    input_barrier(&first, &first_id, key("KeyA", true), 1).await;
    input_barrier(&second, &second_id, key("KeyB", true), 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    for (controller, id) in [(&first, &first_id), (&second, &second_id)] {
        until(|| {
            controller.app.remote.frame(id).is_ok_and(|bytes| {
                bytes.len() > 16 && u64::from_be_bytes(bytes[..8].try_into().unwrap()) == 2
            })
        })
        .await;
    }
    input_barrier(&first, &first_id, key("KeyA", true), 2).await;
    input_barrier(&second, &second_id, key("KeyB", true), 2).await;
    assert_eq!(host.desktop.held_keys.lock().unwrap().len(), 2);
    input_barrier(&first, &first_id, key("KeyA", false), 2).await;
    input_barrier(&second, &second_id, key("KeyB", false), 2).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_input_state_disconnects_all_even_if_display_layout_changed() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    let other = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    let other_id = other
        .app
        .remote
        .connect(other.peer(&host).await)
        .await
        .unwrap();
    assert_eq!(next_frame_revision(&controller, &id).await, 1);
    assert_eq!(next_frame_revision(&other, &other_id).await, 1);
    input_barrier(
        &controller,
        &id,
        RemoteInput::Key {
            code: "KeyA".into(),
            down: true,
        },
        1,
    )
    .await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    host.desktop
        .unknown_input_layout_change
        .store(true, Ordering::SeqCst);
    controller
        .app
        .remote
        .input(&id, RemoteInput::PointerMove { x: 0.5, y: 0.5 }, Some(1))
        .await
        .unwrap();
    until(|| {
        controller.app.remote.status().session.is_none()
            && other.app.remote.status().session.is_none()
    })
    .await;
    until(|| host.app.remote.status().sessions.is_empty()).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert_eq!(
        host.app
            .store
            .get::<bool>("operation:manual_input_uncertain")
            .unwrap(),
        Some(true)
    );
    host.app.remote.confirm_input_recovery().unwrap();
    assert_eq!(
        host.app
            .store
            .get::<bool>("operation:manual_input_uncertain")
            .unwrap(),
        Some(false)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_busy_does_not_continue_with_held_input() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let controller = Node::new().await;
    host.host().await;
    let id = controller
        .app
        .remote
        .connect(controller.peer(&host).await)
        .await
        .unwrap();
    input_barrier(
        &controller,
        &id,
        RemoteInput::Key {
            code: "KeyA".into(),
            down: true,
        },
        1,
    )
    .await;
    assert!(host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    host.desktop
        .unconfirmed_busy_next_input
        .store(true, Ordering::SeqCst);
    controller
        .app
        .remote
        .input(&id, RemoteInput::PointerMove { x: 0.5, y: 0.5 }, Some(1))
        .await
        .unwrap();
    until(|| controller.app.remote.status().session.is_none()).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_native_input_failure_only_releases_the_failed_participants_inputs() {
    let _serial = SERIAL.lock().await;
    let host = Node::new().await;
    let failing = Node::new().await;
    let healthy = Node::new().await;
    host.host().await;
    let failed_id = failing
        .app
        .remote
        .connect(failing.peer(&host).await)
        .await
        .unwrap();
    let healthy_id = healthy
        .app
        .remote
        .connect(healthy.peer(&host).await)
        .await
        .unwrap();
    input_barrier(
        &failing,
        &failed_id,
        RemoteInput::Key {
            code: "KeyA".into(),
            down: true,
        },
        1,
    )
    .await;
    input_barrier(
        &healthy,
        &healthy_id,
        RemoteInput::Key {
            code: "ShiftLeft".into(),
            down: true,
        },
        1,
    )
    .await;
    input_barrier(
        &healthy,
        &healthy_id,
        RemoteInput::PointerButton {
            button: "left".into(),
            down: true,
        },
        1,
    )
    .await;
    host.desktop.fail_next_input.store(true, Ordering::SeqCst);
    failing
        .app
        .remote
        .input(
            &failed_id,
            RemoteInput::Key {
                code: "KeyZ".into(),
                down: true,
            },
            Some(1),
        )
        .await
        .unwrap();
    until(|| {
        failing.app.remote.status().session.is_none()
            && host.app.remote.status().sessions.len() == 1
    })
    .await;
    assert!(!host.desktop.held_keys.lock().unwrap().contains("KeyA"));
    assert!(!host.desktop.held_keys.lock().unwrap().contains("KeyZ"));
    assert!(host.desktop.held_keys.lock().unwrap().contains("ShiftLeft"));
    assert!(host.desktop.held_buttons.lock().unwrap().contains("left"));
    assert_eq!(next_frame_revision(&healthy, &healthy_id).await, 1);
    input_barrier(&healthy, &healthy_id, RemoteInput::ReleaseAll, 1).await;
    assert!(host.desktop.held_keys.lock().unwrap().is_empty());
    assert!(host.desktop.held_buttons.lock().unwrap().is_empty());
}

async fn operation_session() -> (Node, Node, serde_json::Value) {
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    let peer = controller.peer(&host).await;
    let id = controller.app.remote.connect(peer).await.unwrap();
    let session = controller
        .app
        .remote
        .status()
        .sessions
        .into_iter()
        .find(|s| s.id == id)
        .unwrap();
    let args = serde_json::json!({"sessionId":id,"sessionGeneration":session.session_generation});
    (controller, host, args)
}

// Byte-transparent fault injection around real mutual TLS. Only the first
// connection (session creation / pooled operations) can lose response bytes;
// the separately established frame/control WebSockets continue normally.
struct OperationRelay {
    address: SocketAddr,
    accepted: Arc<AtomicUsize>,
    deny_new: Arc<AtomicBool>,
    discard_http_responses: Arc<AtomicBool>,
    server: tokio::task::JoinHandle<()>,
}
impl OperationRelay {
    async fn new(target: SocketAddr) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let deny_new = Arc::new(AtomicBool::new(false));
        let discard_http_responses = Arc::new(AtomicBool::new(false));
        let count = accepted.clone();
        let deny = deny_new.clone();
        let discard = discard_http_responses.clone();
        let server = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let (client, _) = result.unwrap();
                        let index = count.fetch_add(1, Ordering::SeqCst);
                        if deny.load(Ordering::SeqCst) { continue; }
                        let discard = discard.clone();
                        connections.spawn(async move {
                            let target = tokio::net::TcpStream::connect(target).await.unwrap();
                            let (mut client_read, mut client_write) = client.into_split();
                            let (mut target_read, mut target_write) = target.into_split();
                            tokio::select! {
                                _ = tokio::io::copy(&mut client_read, &mut target_write) => {},
                                _ = async {
                                    let mut bytes = [0; 16384];
                                    loop {
                                        let n = target_read.read(&mut bytes).await?;
                                        if n == 0 { break; }
                                        if index != 0 || !discard.load(Ordering::SeqCst) {
                                            client_write.write_all(&bytes[..n]).await?;
                                        }
                                    }
                                    std::io::Result::Ok(())
                                } => {},
                            }
                        });
                    },
                    _ = connections.join_next(), if !connections.is_empty() => {},
                }
            }
        });
        Self {
            address,
            accepted,
            deny_new,
            discard_http_responses,
            server,
        }
    }
}
impl Drop for OperationRelay {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn relayed_operation_session() -> (Node, Node, OperationRelay, serde_json::Value) {
    let controller = Node::new().await;
    let host = Node::new().await;
    host.host().await;
    let mut peer = controller.peer(&host).await;
    let relay = OperationRelay::new(host.address).await;
    peer.address = relay.address.to_string();
    let id = controller.app.remote.connect(peer).await.unwrap();
    let session = controller
        .app
        .remote
        .status()
        .sessions
        .into_iter()
        .find(|session| session.id == id)
        .unwrap();
    let args = serde_json::json!({"sessionId":id,"sessionGeneration":session.session_generation});
    assert_eq!(
        relay.accepted.load(Ordering::SeqCst),
        3,
        "one HTTP and two WebSocket connections"
    );
    (controller, host, relay, args)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_http_pool_reuses_creation_connection_and_rechecks_authorization() {
    let _serial = SERIAL.lock().await;
    let (controller, host, relay, common) = relayed_operation_session().await;
    relay.deny_new.store(true, Ordering::SeqCst);
    // UI and MCP principals use the same session-owned pool; neither call may
    // create a fresh TCP connection, including the very first operation.
    for principal in ["desktop", "test-client"] {
        let result = controller
            .app
            .remote
            .automation("session_state", common.clone(), principal)
            .await
            .unwrap();
        assert_eq!(result["status"], "succeeded", "{result}");
    }
    let mut stale = common.clone();
    stale["sessionGeneration"] = serde_json::json!("previous-generation");
    let result = controller
        .app
        .remote
        .automation("session_state", stale, "test-client")
        .await
        .unwrap();
    assert_eq!(result["error"]["code"], "generation_mismatch");
    controller
        .app
        .network
        .pairing
        .revoke(&host.app.identity.device_id)
        .await
        .unwrap();
    let result = controller
        .app
        .remote
        .automation("session_state", common, "test-client")
        .await
        .unwrap();
    assert!(
        matches!(
            result["error"]["code"].as_str(),
            Some("permission_denied" | "session_not_found")
        ),
        "{result}"
    );
    assert_eq!(relay.accepted.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_pool_expiry_returns_read_failure_without_a_fictitious_query_id() {
    let _serial = SERIAL.lock().await;
    let (controller, _host, relay, common) = relayed_operation_session().await;
    relay.deny_new.store(true, Ordering::SeqCst);
    // The server's 10s HTTP header timeout also retires idle keepalive sockets.
    // Caching must not be advertised as guaranteeing later cold connectivity.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let result = controller
        .app
        .remote
        .automation("session_state", common, "test-client")
        .await
        .unwrap();
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["error"]["code"], "transport_failed");
    assert_eq!(result["error"]["transportKind"], "connect_failed");
    assert_eq!(result["retryPolicy"], "new_observation_required");
    assert!(result["operationId"].is_null() && result["requestId"].is_null());
    assert!(relay.accepted.load(Ordering::SeqCst) > 3);
    assert!(!result.to_string().contains(&relay.address.to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_http_operation_response_is_unknown_and_never_replays_the_action() {
    let _serial = SERIAL.lock().await;
    let (controller, host, relay, common) = relayed_operation_session().await;
    let lease = acquire(&controller, &common, "acquire-pool-loss").await;
    let mut args = key_args(&common, &lease, "key-pool-loss");
    args["timeoutMs"] = serde_json::json!(100);
    relay.discard_http_responses.store(true, Ordering::SeqCst);
    let result = controller
        .app
        .remote
        .automation("input_key", args.clone(), "test-client")
        .await
        .unwrap();
    assert_eq!(result["status"], "unknown", "{result}");
    assert_eq!(result["error"]["code"], "result_unknown");
    assert_eq!(result["error"]["transportKind"], "request_timeout");
    assert_eq!(result["retryPolicy"], "query_first");
    assert_eq!(result["requestId"], args["requestId"]);
    assert!(result["operationId"].is_string());
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
    assert_eq!(relay.accepted.load(Ordering::SeqCst), 3);
    assert!(!result.to_string().contains(&relay.address.to_string()));
    // A new read-only query is allowed after restoring responses. It retrieves
    // the original completed receipt instead of submitting the input again.
    relay.discard_http_responses.store(false, Ordering::SeqCst);
    let mut query = common;
    query["requestId"] = args["requestId"].clone();
    let receipt = controller
        .app
        .remote
        .automation("operation_get", query, "test-client")
        .await
        .unwrap();
    assert_eq!(receipt["operationId"], result["operationId"]);
    assert_eq!(receipt["status"], "succeeded", "{receipt}");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
}
async fn acquire(controller: &Node, common: &serde_json::Value, request: &str) -> String {
    let mut args = common.clone();
    args["requestId"] = serde_json::json!(request);
    args["leaseMs"] = serde_json::json!(15000);
    let value = controller
        .app
        .remote
        .automation("control_acquire", args, "test-client")
        .await
        .unwrap();
    assert_eq!(value["status"], "succeeded", "{value}");
    value["result"]["controlLeaseId"].as_str().unwrap().into()
}
fn key_args(common: &serde_json::Value, lease: &str, request: &str) -> serde_json::Value {
    let mut args = common.clone();
    args["requestId"] = serde_json::json!(request);
    args["controlLeaseId"] = serde_json::json!(lease);
    args["keys"] = serde_json::json!(["Ctrl", "V"]);
    args["expectedWindowId"] = serde_json::json!("fake-window");
    args["expectedFocusVersion"] = serde_json::json!(0);
    args
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn operations_over_real_tls_deduplicate_and_preserve_unknown_input_state() {
    let _serial = SERIAL.lock().await;
    let (controller, host, common) = operation_session().await;
    let lease = acquire(&controller, &common, "acquire-a").await;
    let args = key_args(&common, &lease, "key-a");
    let (a, b) = tokio::join!(
        controller
            .app
            .remote
            .automation("input_key", args.clone(), "test-client"),
        controller
            .app
            .remote
            .automation("input_key", args.clone(), "test-client")
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a["operationId"], b["operationId"]);
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
    let mut get = common.clone();
    get["requestId"] = serde_json::json!("key-a");
    let complete = controller
        .app
        .remote
        .automation("operation_get", get, "test-client")
        .await
        .unwrap();
    assert_eq!(complete["completedStage"], "os_applied");
    assert_eq!(complete["verification"], "unverified");
    let mut conflict = args.clone();
    conflict["keys"] = serde_json::json!(["Enter"]);
    assert_eq!(
        controller
            .app
            .remote
            .automation("input_key", conflict, "test-client")
            .await
            .unwrap()["error"]["code"],
        "request_conflict"
    );
    let mut stale = args.clone();
    stale["sessionGeneration"] = serde_json::json!("old");
    assert_eq!(
        controller
            .app
            .remote
            .automation("input_key", stale, "test-client")
            .await
            .unwrap()["error"]["code"],
        "generation_mismatch"
    );
    host.desktop.semantic_focus.store(1, Ordering::SeqCst);
    let rejected = controller
        .app
        .remote
        .automation(
            "input_key",
            key_args(&common, &lease, "key-focus"),
            "test-client",
        )
        .await
        .unwrap();
    assert_eq!(rejected["error"]["code"], "focus_changed");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
    assert!(!host
        .app
        .store
        .get::<bool>("operation:input_uncertain")
        .unwrap()
        .unwrap());
    host.desktop.semantic_focus.store(0, Ordering::SeqCst);
    host.desktop.native_unknown.store(true, Ordering::SeqCst);
    let unknown = controller
        .app
        .remote
        .automation(
            "input_key",
            key_args(&common, &lease, "key-unknown"),
            "test-client",
        )
        .await
        .unwrap();
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(
        controller
            .app
            .remote
            .automation(
                "input_key",
                key_args(&common, &lease, "key-later"),
                "test-client"
            )
            .await
            .unwrap()["error"]["code"],
        "input_state_unknown"
    );
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn operation_timeout_is_queryable_and_human_takeover_stops_pending_injection() {
    let _serial = SERIAL.lock().await;
    let (controller, host, common) = operation_session().await;
    let lease = acquire(&controller, &common, "acquire-b").await;
    host.desktop.operation_delay.store(500, Ordering::SeqCst);
    let mut args = key_args(&common, &lease, "slow-key");
    args["timeoutMs"] = serde_json::json!(100);
    let accepted = controller
        .app
        .remote
        .automation("input_key", args.clone(), "test-client")
        .await
        .unwrap();
    assert_eq!(accepted["status"], "running");
    assert!(accepted["operationId"].is_string());
    host.desktop.physical.fetch_add(1, Ordering::SeqCst);
    until(|| host.desktop.cancellations.load(Ordering::SeqCst) > 0).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut query = common.clone();
    query["operationId"] = accepted["operationId"].clone();
    let completed = controller
        .app
        .remote
        .automation("operation_get", query, "test-client")
        .await
        .unwrap();
    assert_eq!(completed["status"], "cancelled");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 0);
    let repeated = controller
        .app
        .remote
        .automation("input_key", args, "test-client")
        .await
        .unwrap();
    assert_eq!(repeated["operationId"], accepted["operationId"]);
    assert_eq!(repeated["status"], "cancelled");
    let mut poll = common.clone();
    poll["afterRevision"] = serde_json::json!(0);
    let events = controller
        .app
        .remote
        .automation("events_poll", poll, "test-client")
        .await
        .unwrap();
    assert!(events.to_string().contains("human_takeover"));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_before_native_dispatch_rejects_the_old_lease_epoch() {
    let _serial = SERIAL.lock().await;
    let (controller, host, common) = operation_session().await;
    let lease = acquire(&controller, &common, "epoch-acquire").await;
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *host.desktop.operation_entry_block.lock().unwrap() = Some((started_tx, resume_rx));
    let manager = controller.app.remote.clone();
    let input = key_args(&common, &lease, "epoch-pending");
    let pending = tokio::spawn(async move {
        manager
            .automation("input_key", input, "test-client")
            .await
            .unwrap()
    });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    let mut release = common.clone();
    release["requestId"] = serde_json::json!("epoch-release");
    release["controlLeaseId"] = serde_json::json!(lease);
    let released = controller
        .app
        .remote
        .automation("control_release", release, "test-client")
        .await
        .unwrap();
    assert_eq!(released["result"]["inputState"], "released", "{released}");
    resume_tx.send(()).unwrap();
    let rejected = pending.await.unwrap();
    assert_eq!(rejected["status"], "cancelled", "{rejected}");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 0);
    assert_eq!(
        host.app
            .store
            .get::<bool>("operation:input_uncertain")
            .unwrap(),
        Some(false)
    );
    let next = acquire(&controller, &common, "epoch-next-acquire").await;
    let completed = controller
        .app
        .remote
        .automation(
            "input_key",
            key_args(&common, &next, "epoch-next-input"),
            "test-client",
        )
        .await
        .unwrap();
    assert_eq!(completed["status"], "succeeded", "{completed}");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_failure_is_not_cleared_by_an_old_operation_receipt() {
    let _serial = SERIAL.lock().await;
    let (controller, host, common) = operation_session().await;
    let lease = acquire(&controller, &common, "failed-cancel-acquire").await;
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *host.desktop.operation_entry_block.lock().unwrap() = Some((started_tx, resume_rx));
    let manager = controller.app.remote.clone();
    let input = key_args(&common, &lease, "failed-cancel-pending");
    let pending = tokio::spawn(async move {
        manager
            .automation("input_key", input, "test-client")
            .await
            .unwrap()
    });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    host.desktop.cancel_failed.store(true, Ordering::SeqCst);
    let mut release = common.clone();
    release["requestId"] = serde_json::json!("failed-cancel-release");
    release["controlLeaseId"] = serde_json::json!(lease);
    let released = controller
        .app
        .remote
        .automation("control_release", release, "test-client")
        .await
        .unwrap();
    assert_eq!(released["status"], "unknown", "{released}");
    assert_eq!(released["error"]["code"], "input_state_unknown");
    resume_tx.send(()).unwrap();
    assert_eq!(pending.await.unwrap()["result"]["inputState"], "unchanged");
    assert_eq!(
        host.app
            .store
            .get::<bool>("operation:input_uncertain")
            .unwrap(),
        Some(true)
    );
    host.desktop.cancel_failed.store(false, Ordering::SeqCst);
    let mut next = common.clone();
    next["requestId"] = serde_json::json!("failed-cancel-next");
    next["leaseMs"] = serde_json::json!(15000);
    let blocked = controller
        .app
        .remote
        .automation("control_acquire", next, "test-client")
        .await
        .unwrap();
    assert_eq!(blocked["error"]["code"], "input_state_unknown");
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 0);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn screenshot_mapping_binds_monitor_window_geometry_and_layout() {
    let _serial = SERIAL.lock().await;
    let (controller, host, common) = operation_session().await;
    let lease = acquire(&controller, &common, "acquire-c").await;
    let mut capture = common.clone();
    capture["displayId"] = serde_json::json!("secondary");
    let image = controller
        .app
        .remote
        .automation("screen_capture", capture, "test-client")
        .await
        .unwrap();
    assert_eq!(image["status"], "succeeded", "{image}");
    assert_eq!(image["result"]["screenOrigin"]["x"], -1440);
    let mut click = key_args(&common, &lease, "pointer-a");
    click.as_object_mut().unwrap().remove("keys");
    for (key, value) in [
        ("action", serde_json::json!("click")),
        ("x", serde_json::json!(0)),
        ("y", serde_json::json!(1)),
        ("button", serde_json::json!("left")),
        ("clickCount", serde_json::json!(1)),
        ("displayId", serde_json::json!("secondary")),
        ("layoutVersion", image["result"]["layoutVersion"].clone()),
        ("frameId", image["result"]["frameId"].clone()),
    ] {
        click[key] = value;
    }
    let clicked = controller
        .app
        .remote
        .automation("input_pointer", click.clone(), "test-client")
        .await
        .unwrap();
    assert_eq!(clicked["status"], "succeeded", "{clicked}");
    let native = host.desktop.native_args.lock().unwrap().clone().unwrap();
    assert_eq!(native["x"], -960);
    assert_eq!(native["y"], 1350);
    assert!(native["expectedWindowBounds"].is_object());
    host.desktop.semantic_x.store(200, Ordering::SeqCst);
    click["requestId"] = serde_json::json!("pointer-moved");
    assert_eq!(
        controller
            .app
            .remote
            .automation("input_pointer", click.clone(), "test-client")
            .await
            .unwrap()["error"]["code"],
        "focus_changed"
    );
    click["requestId"] = serde_json::json!("pointer-layout");
    click["layoutVersion"] = serde_json::json!(999);
    assert_eq!(
        controller
            .app
            .remote
            .automation("input_pointer", click, "test-client")
            .await
            .unwrap()["error"]["code"],
        "stale_frame"
    );
    assert_eq!(host.desktop.operation_count.load(Ordering::SeqCst), 1);
}
