use filemaster::{
    identity::Identity,
    model::{Entry, EntryKind, TransferManifest, TransferState, CHUNK_SIZE},
    network::Network,
    receiver::Receiver,
    storage::Store,
};
use sha2::{Digest, Sha256};
use std::{
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex},
    time::Duration,
};

struct TestNode {
    _root: tempfile::TempDir,
    identity: Arc<Identity>,
    network: Arc<Network>,
    store: Arc<Store>,
    address: SocketAddr,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}
impl TestNode {
    async fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(root.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(root.path()).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut settings = store.settings().unwrap();
        settings.listen_port = address.port();
        settings.download_dir = root.path().join("downloads").to_string_lossy().into_owned();
        store.save_settings(&settings).unwrap();
        let receiver = Arc::new(Receiver::new(store.clone()));
        let network = Arc::new(Network::new(identity.clone(), store.clone(), receiver));
        let serving = network.clone();
        let task = tokio::spawn(async move { serving.serve(address).await });
        let node = Self {
            _root: root,
            identity,
            network,
            store,
            address,
            task,
        };
        for _ in 0..100 {
            if node
                .client(None)
                .get(format!("https://{address}/v1/hello"))
                .send()
                .await
                .is_ok()
            {
                return node;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("test TLS server did not become ready");
    }
    fn client(&self, pin: Option<String>) -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .use_preconfigured_tls(
                self.identity
                    .client_config(pin, Arc::new(Mutex::new(None)))
                    .unwrap(),
            )
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }
}
impl Drop for TestNode {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn manifest(data: &[u8]) -> TransferManifest {
    TransferManifest {
        id: uuid::Uuid::new_v4().to_string(),
        chunk_size: CHUNK_SIZE,
        total_bytes: data.len() as u64,
        entries: vec![Entry {
            id: "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5".into(),
            relative_path: "中文 文件😀.txt".into(),
            kind: EntryKind::File,
            size: data.len() as u64,
            sha256: Some(hex::encode(Sha256::digest(data))),
            chunk_hashes: if data.is_empty() {
                vec![]
            } else {
                data.chunks(CHUNK_SIZE as usize)
                    .map(|c| hex::encode(Sha256::digest(c)))
                    .collect()
            },
        }],
    }
}
async fn connect(a: &TestNode, b: &TestNode) -> filemaster::model::PeerEndpoint {
    let code = b.network.pairing.generate_code().unwrap();
    let ready = a
        .network
        .pair(&b.address.to_string(), &code.code)
        .await
        .unwrap();
    assert_eq!(ready.status, "ready");
    let sender = b
        .network
        .known_peers()
        .unwrap()
        .into_iter()
        .find(|peer| peer.device_id == a.identity.device_id)
        .unwrap();
    assert_eq!(sender.address, a.address.to_string());
    ready.peer
}

#[tokio::test]
async fn fresh_nodes_automatically_connect_and_transfer_verified_bytes() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let data = b"FileMaster TLS integration: verified bytes";
    let manifest = manifest(data);
    let peer = connect(&a, &b).await;
    let created = a.network.send_create(&peer, &manifest).await.unwrap();
    assert_eq!(created.completed_bytes, 0);
    assert!(a
        .network
        .send_chunk(
            &peer,
            &manifest.id,
            "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5",
            0,
            vec![b'x'; data.len()]
        )
        .await
        .is_err());
    assert_eq!(
        a.network
            .send_status(&peer, &manifest.id)
            .await
            .unwrap()
            .completed_bytes,
        0
    );
    a.network
        .send_chunk(
            &peer,
            &manifest.id,
            "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5",
            0,
            data.to_vec(),
        )
        .await
        .unwrap();
    // Retrying after a lost chunk acknowledgment must not duplicate progress.
    a.network
        .send_chunk(
            &peer,
            &manifest.id,
            "a5a5a5a5-0000-4000-8000-a5a5a5a5a5a5",
            0,
            data.to_vec(),
        )
        .await
        .unwrap();
    let result = a.network.send_complete(&peer, &manifest.id).await.unwrap();
    assert_eq!(result.state, TransferState::Completed);
    assert_eq!(result.completed_bytes, data.len() as u64);
    let path = std::path::Path::new(result.target_dir.as_ref().unwrap()).join("中文 文件😀.txt");
    assert_eq!(std::fs::read(path).unwrap(), data);
    assert_eq!(
        a.network
            .send_complete(&peer, &manifest.id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
}

#[tokio::test]
async fn pinned_client_rejects_changed_device_certificate() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let bad_pin = a.identity.device_id.clone();
    assert!(a
        .client(Some(bad_pin))
        .get(format!("https://{}/v1/hello", b.address))
        .send()
        .await
        .is_err());
}

#[tokio::test]
async fn impersonated_json_identity_is_rejected() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let mut hello = a.network.hello().unwrap();
    hello.device_id = b.identity.device_id.clone();
    let reply = a
        .client(None)
        .post(format!("https://{}/v2/hello", b.address))
        .json(&serde_json::json!({"hello":hello,"listen_port":a.address.port()}))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(b.network.known_peers().unwrap().is_empty());
    let rejected = a.client(None).post(format!("https://{}/v2/transfers", b.address))
        .json(&serde_json::json!({"sender":{"hello":hello,"listen_port":a.address.port()},"manifest":manifest(b"forged sender")}))
        .send().await.unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(b.network.known_peers().unwrap().is_empty());
    assert!(b
        .store
        .list::<filemaster::model::TransferRecord>("task:")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn revoked_peer_never_reports_ready() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    connect(&a, &b).await;
    b.network
        .pairing
        .revoke(&a.identity.device_id)
        .await
        .unwrap();
    let view = a.network.connect(&b.address.to_string()).await.unwrap();
    assert_eq!(view.status, "pairing_required");
    assert!(view.error.unwrap().contains("验证设备"));
    assert!(a
        .network
        .send_create(&view.peer, &manifest(b"disabled"))
        .await
        .is_err());
    assert!(b
        .store
        .list::<filemaster::model::TransferRecord>("task:")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn server_requires_a_client_certificate() {
    let b = TestNode::start().await;
    // This negative test deliberately skips server authentication to isolate
    // the server's requirement for a client certificate. No data is uploaded.
    let anonymous = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    assert!(anonymous
        .get(format!("https://{}/v1/hello", b.address))
        .send()
        .await
        .is_err());
}

#[tokio::test]
async fn changed_certificate_allows_new_connection_but_cannot_resume_old_identity() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let old = filemaster::model::PeerEndpoint {
        address: b.address.to_string(),
        device_id: "0".repeat(64),
        fingerprint: "0".repeat(64),
        device_name: "previous endpoint".into(),
    };
    a.store
        .put(&format!("known:{}", old.device_id), &old)
        .unwrap();
    let view = a.network.connect(&b.address.to_string()).await.unwrap();
    assert_eq!(view.status, "pairing_required");
    let code = b.network.pairing.generate_code().unwrap();
    let view = a
        .network
        .pair(&b.address.to_string(), &code.code)
        .await
        .unwrap();
    assert_eq!(view.peer.device_id, b.identity.device_id);
    assert!(a
        .network
        .send_create(&old, &manifest(b"old identity"))
        .await
        .is_err());
    assert!(a
        .network
        .send_create(&view.peer, &manifest(b"new endpoint"))
        .await
        .is_ok());
}

#[tokio::test]
async fn endpoint_cache_is_not_a_transfer_allowlist() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    a.store
        .remove(&format!("known:{}", b.identity.device_id))
        .unwrap();
    b.store
        .remove(&format!("known:{}", a.identity.device_id))
        .unwrap();
    let data = b"no approval cache required";
    let manifest = manifest(data);
    // Even a new task carries authenticated endpoint metadata itself.
    a.network.send_create(&peer, &manifest).await.unwrap();
    b.store
        .remove(&format!("known:{}", a.identity.device_id))
        .unwrap();
    a.network
        .send_chunk(
            &peer,
            &manifest.id,
            &manifest.entries[0].id,
            0,
            data.to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(
        a.network
            .send_complete(&peer, &manifest.id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
}

#[tokio::test]
async fn other_certificate_cannot_read_change_or_overwrite_a_transfer() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let c = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let other = connect(&c, &b).await;
    let data = b"belongs only to original sender";
    let manifest = manifest(data);
    a.network.send_create(&peer, &manifest).await.unwrap();
    assert!(c.network.send_create(&other, &manifest).await.is_err());
    assert!(c.network.send_status(&other, &manifest.id).await.is_err());
    assert!(c
        .network
        .send_chunk(
            &other,
            &manifest.id,
            &manifest.entries[0].id,
            0,
            data.to_vec()
        )
        .await
        .is_err());
    assert!(c.network.send_complete(&other, &manifest.id).await.is_err());
    assert!(c
        .network
        .send_control(&other, &manifest.id, "cancel")
        .await
        .is_err());
    let unchanged = a.network.send_status(&peer, &manifest.id).await.unwrap();
    assert_eq!(unchanged.completed_bytes, 0);
    assert_eq!(unchanged.state, TransferState::Transferring);
    assert_eq!(unchanged.peer.device_id, a.identity.device_id);
}

#[tokio::test]
async fn revoked_peer_rejects_all_task_routes_on_an_existing_connection() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let data = b"receiver was disabled";
    let manifest = manifest(data);
    a.network.send_create(&peer, &manifest).await.unwrap();
    b.network
        .pairing
        .revoke(&a.identity.device_id)
        .await
        .unwrap();
    assert!(a
        .network
        .send_chunk(
            &peer,
            &manifest.id,
            &manifest.entries[0].id,
            0,
            data.to_vec()
        )
        .await
        .is_err());
    assert!(a.network.send_status(&peer, &manifest.id).await.is_err());
    assert!(a.network.send_complete(&peer, &manifest.id).await.is_err());
    assert!(a
        .network
        .send_control(&peer, &manifest.id, "cancel")
        .await
        .is_err());
    let stored: filemaster::model::TransferRecord = b
        .store
        .get(&format!("task:{}", manifest.id))
        .unwrap()
        .unwrap();
    assert_eq!(stored.completed_bytes, 0);
}

#[tokio::test]
async fn legacy_protocol_is_explicitly_incompatible_and_pair_route_is_gone() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let mut legacy = a.network.hello().unwrap();
    legacy.protocol_versions = vec![1];
    legacy.app_version = "0.1.0".into();
    let rejected = a
        .client(None)
        .post(format!("https://{}/v2/hello", b.address))
        .json(&serde_json::json!({"hello":legacy,"listen_port":a.address.port()}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(rejected.text().await.unwrap().contains("协议不兼容"));
    let discovery: filemaster::model::PeerHello = a
        .client(None)
        .get(format!("https://{}/v1/hello", b.address))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovery.protocol_versions, vec![2]);
    assert_eq!(discovery.min_peer_version, "0.5.0");
    for path in ["/v1/pair", "/v1/transfers"] {
        assert_eq!(
            a.client(None)
                .post(format!("https://{}{path}", b.address))
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::NOT_FOUND
        );
    }
    assert!(b.network.known_peers().unwrap().is_empty());
}

#[tokio::test]
async fn oversized_create_envelope_is_rejected_locally_before_transmission() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let mut oversized = manifest(b"a");
    oversized.entries[0].relative_path = "a".repeat(CHUNK_SIZE as usize);
    let error = a.network.send_create(&peer, &oversized).await.unwrap_err();
    assert!(error.to_string().contains("8 MiB"));
    assert!(error.to_string().contains("拆分"));
    assert!(b
        .store
        .list::<filemaster::model::TransferRecord>("task:")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn direct_tls_transfer_restores_empty_directories_before_completion() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let data = b"directory recovery over real TLS";
    let mut manifest = manifest(data);
    manifest.entries.push(Entry {
        id: uuid::Uuid::new_v4().to_string(),
        relative_path: "空目录😀".into(),
        kind: EntryKind::Directory,
        size: 0,
        sha256: None,
        chunk_hashes: vec![],
    });
    let created = a.network.send_create(&peer, &manifest).await.unwrap();
    let root = std::path::Path::new(created.target_dir.as_ref().unwrap());
    let empty = root.join("空目录😀");
    a.network
        .send_control(&peer, &manifest.id, "pause")
        .await
        .unwrap();
    std::fs::remove_dir(&empty).unwrap();
    a.network
        .send_control(&peer, &manifest.id, "resume")
        .await
        .unwrap();
    assert!(
        empty.is_dir(),
        "resume must restore declared empty directories"
    );
    a.network
        .send_chunk(
            &peer,
            &manifest.id,
            &manifest.entries[0].id,
            0,
            data.to_vec(),
        )
        .await
        .unwrap();
    // Completion must also validate directories that disappeared after resume.
    std::fs::remove_dir(&empty).unwrap();
    let completed = a.network.send_complete(&peer, &manifest.id).await.unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    assert!(empty.is_dir());
    assert_eq!(
        std::fs::read(root.join(&manifest.entries[0].relative_path)).unwrap(),
        data
    );
    // A durable completion receipt does not undo later user edits.
    std::fs::remove_dir(&empty).unwrap();
    assert_eq!(
        a.network.send_complete(&peer, &manifest.id).await.unwrap(),
        completed
    );
    assert!(!empty.exists());
}

#[tokio::test]
async fn direct_tls_cancellation_survives_a_removed_receive_directory() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let manifest = manifest(b"unfinished transfer");
    let created = a.network.send_create(&peer, &manifest).await.unwrap();
    a.network
        .send_control(&peer, &manifest.id, "pause")
        .await
        .unwrap();
    std::fs::remove_dir_all(created.target_dir.as_ref().unwrap()).unwrap();
    let cancelled = a
        .network
        .send_control(&peer, &manifest.id, "cancel")
        .await
        .unwrap();
    assert_eq!(cancelled.state, TransferState::Cancelled);
    assert_eq!(
        a.network.send_status(&peer, &manifest.id).await.unwrap(),
        cancelled
    );
    assert_eq!(
        a.network
            .send_control(&peer, &manifest.id, "cancel")
            .await
            .unwrap(),
        cancelled
    );
    assert_eq!(
        b.store
            .clear_history(Some(std::slice::from_ref(&manifest.id)))
            .unwrap(),
        1
    );
    assert!(b.store.history_meta(&manifest.id).unwrap().hidden);
    assert!(!std::path::Path::new(created.target_dir.as_ref().unwrap()).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incomplete_metadata_bodies_time_out_and_release_all_connection_slots() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    // Establish explicit authorization without retaining an idle HTTP client,
    // so all 128 transport slots belong to the deliberately incomplete bodies.
    for (local, peer) in [(&a, &b), (&b, &a)] {
        local
            .store
            .put(
                &format!("pairing:grant:{}", peer.identity.device_id),
                &filemaster::pairing::Authorization {
                    local_device_id: local.identity.device_id.clone(),
                    peer_device_id: peer.identity.device_id.clone(),
                    pair_id: uuid::Uuid::new_v4().to_string(),
                    source: "test-fixture".into(),
                    authorized: true,
                    updated_at: filemaster::storage::now_seconds(),
                },
            )
            .unwrap();
    }
    let connector = tokio_rustls::TlsConnector::from(Arc::new(
        a.identity
            .client_config(None, Arc::new(Mutex::new(None)))
            .unwrap(),
    ));
    let mut connections = Vec::new();
    for index in 0..128 {
        let socket = tokio::net::TcpStream::connect(b.address).await.unwrap();
        let mut tls = connector
            .connect("filemaster.local".try_into().unwrap(), socket)
            .await
            .unwrap();
        let path = if index % 2 == 0 {
            "/v2/transfers".to_owned()
        } else {
            format!("/v2/transfers/{}/control", uuid::Uuid::new_v4())
        };
        tls.write_all(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{").as_bytes())
            .await
            .unwrap();
        connections.push(tls);
    }
    assert!(a
        .client(None)
        .get(format!("https://{}/v2/hello", b.address))
        .send()
        .await
        .is_err());
    tokio::time::timeout(Duration::from_secs(20), async {
        for mut connection in connections {
            let mut response = Vec::new();
            connection.read_to_end(&mut response).await.unwrap();
            let response = String::from_utf8_lossy(&response);
            assert!(response.starts_with("HTTP/1.1 408"), "{response}");
            assert!(response.to_ascii_lowercase().contains("connection: close"));
        }
    })
    .await
    .expect("incomplete request bodies retained connection slots");
    let result = a.network.connect(&b.address.to_string()).await.unwrap();
    assert_eq!(result.status, "ready");
    assert!(b
        .store
        .list::<filemaster::model::TransferRecord>("task:")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn paired_text_is_durable_bidirectional_idempotent_and_revocable() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let id = uuid::Uuid::new_v4().to_string();
    let text = "中文消息 👋\n第二行";
    a.network.send_text(&peer, &id, text).await.unwrap();
    a.network.send_text(&peer, &id, text).await.unwrap();
    let messages = b
        .store
        .chat_messages(&a.identity.device_id, None, 50)
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, text);
    assert!(a
        .network
        .send_text(&peer, &id, "different content")
        .await
        .is_err());
    let reverse = b
        .network
        .known_peers()
        .unwrap()
        .into_iter()
        .find(|p| p.device_id == a.identity.device_id)
        .unwrap();
    b.network
        .send_text(&reverse, &uuid::Uuid::new_v4().to_string(), "回复")
        .await
        .unwrap();
    assert_eq!(
        a.store
            .chat_messages(&b.identity.device_id, None, 50)
            .unwrap()
            .len(),
        1
    );
    assert!(a
        .network
        .send_text(
            &peer,
            &uuid::Uuid::new_v4().to_string(),
            &"x".repeat(64 * 1024 + 1)
        )
        .await
        .is_err());
    b.network
        .pairing
        .revoke(&a.identity.device_id)
        .await
        .unwrap();
    assert!(a
        .network
        .send_text(&peer, &uuid::Uuid::new_v4().to_string(), "revoked")
        .await
        .is_err());
    assert_eq!(
        b.store
            .chat_messages(&a.identity.device_id, None, 50)
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn authenticated_pending_pair_confirmation_recovers_before_first_finish_delivery() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let view = a.network.connect(&b.address.to_string()).await.unwrap();
    assert!(!view.paired);
    let code = b.network.pairing.generate_code().unwrap();
    let (state, start) = filemaster::pairing::client_start(&code.code).unwrap();
    let challenge: filemaster::pairing::PairChallenge = a
        .client(Some(b.identity.device_id.clone()))
        .post(format!("https://{}/v2/pairing/start", b.address))
        .json(&start)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let proof = filemaster::pairing::client_finish(
        state,
        &code.code,
        &challenge,
        &a.identity.device_id,
        &b.identity.device_id,
    )
    .unwrap();
    a.network
        .pairing
        .save_pending(view.peer.clone(), proof, a.network.pairing.revision())
        .await
        .unwrap();
    // No KE3 was dispatched. Reconnect replays only the authenticated durable pending operation.
    let recovered = a.network.reconnect(&view.peer).await.unwrap();
    assert!(recovered.paired);
    assert_eq!(recovered.status, "ready");
    assert!(b.network.pairing.is_paired(&a.identity.device_id));
    assert!(a
        .network
        .pairing
        .pending(&b.identity.device_id)
        .unwrap()
        .is_none());
    assert!(!b.network.pairing.code_status().unwrap().active);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_http_create_does_not_release_authorization_before_disk_work_finishes() {
    let a = TestNode::start().await;
    let b = TestNode::start().await;
    let peer = connect(&a, &b).await;
    let batch = TransferManifest {
        id: uuid::Uuid::new_v4().to_string(),
        entries: (0..4000)
            .map(|i| Entry {
                id: uuid::Uuid::new_v4().to_string(),
                relative_path: format!("directory-{i:04}"),
                kind: EntryKind::Directory,
                size: 0,
                sha256: None,
                chunk_hashes: vec![],
            })
            .collect(),
        chunk_size: CHUNK_SIZE,
        total_bytes: 0,
    };
    let key = format!("task:{}", batch.id);
    let network = a.network.clone();
    let request_batch = batch.clone();
    let sending = tokio::spawn(async move { network.send_create(&peer, &request_batch).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if b.store
                .get::<filemaster::model::TransferRecord>(&key)
                .unwrap()
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("receiver did not start the disk operation");
    // Dropping the client request must not let the detached blocking worker outlive its lease.
    sending.abort();
    let _ = sending.await;
    tokio::time::timeout(
        Duration::from_secs(30),
        b.network.pairing.revoke(&a.identity.device_id),
    )
    .await
    .unwrap()
    .unwrap();
    let stored: filemaster::model::TransferRecord = b.store.get(&key).unwrap().unwrap();
    assert_eq!(
        stored.state,
        TransferState::Transferring,
        "revoke returned before the create worker finished"
    );
    let directory = std::path::Path::new(stored.target_dir.as_ref().unwrap());
    let count = std::fs::read_dir(directory).unwrap().count();
    assert_eq!(count, 4001); // All manifest directories plus private partials.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), count);
    assert!(!b.network.pairing.is_paired(&a.identity.device_id));
}
