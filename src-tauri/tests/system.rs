mod common;
use filemaster::{files, model::*, service::Service};
use std::{collections::BTreeMap, net::TcpListener, path::Path, sync::Arc, time::Duration};

struct Node {
    root: tempfile::TempDir,
    app: Arc<Service>,
    server: tokio::task::JoinHandle<anyhow::Result<()>>,
    address: String,
}
impl Node {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let app = Service::new(root.path()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let mut settings = app.store.settings().unwrap();
        settings.download_dir = root.path().join("received").to_string_lossy().into_owned();
        settings.listen_port = address.port();
        settings.public_ip_enabled = false;
        app.save_settings(settings).unwrap();
        let network = app.network.clone();
        let server = tokio::spawn(async move { network.serve(address).await });
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(address).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self {
            root,
            app,
            server,
            address: address.to_string(),
        }
    }

    async fn stop(mut self) -> tempfile::TempDir {
        let store = Arc::downgrade(&self.app.store);
        self.server.abort();
        let _ = (&mut self.server).await;
        let root = std::mem::replace(&mut self.root, tempfile::tempdir().unwrap());
        drop(self);
        tokio::time::timeout(Duration::from_secs(10), async {
            while store.strong_count() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("old service/network owners must stop before restart");
        root
    }
}
impl Drop for Node {
    fn drop(&mut self) {
        self.server.abort();
    }
}
async fn connect(a: &Node, b: &Node) -> PeerEndpoint {
    common::authorize(&a.app, &b.app);
    let peer = a.app.connect(&b.address).await.unwrap();
    assert_eq!(peer.status, "ready");
    peer.peer
}
async fn finished(app: &Arc<Service>, id: &str) -> TransferRecord {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let t: TransferRecord = app.store.get(&format!("task:{id}")).unwrap().unwrap();
            if t.state == TransferState::Completed {
                return t;
            }
            assert!(
                !matches!(
                    t.state,
                    TransferState::Failed | TransferState::Paused | TransferState::Cancelled
                ),
                "unexpected {:?}: {:?}",
                t.state,
                t.error
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("transfer timed out")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn service_sends_real_directory_and_publishes_only_verified_files() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let input = a.root.path().join("资料😀");
    std::fs::create_dir_all(input.join("空目录")).unwrap();
    std::fs::write(input.join("空文件.txt"), []).unwrap();
    let bytes = vec![0x5a; CHUNK_SIZE as usize + 123];
    std::fs::write(input.join("large.bin"), &bytes).unwrap();
    a.app
        .prepare_paths(vec![input.to_string_lossy().into_owned()])
        .await
        .unwrap();
    let id = a.app.start_transfer().await.unwrap();
    assert!(a.app.snapshot().unwrap().selection.is_none());
    let sent = finished(&a.app, &id).await;
    let received: TransferRecord = b.app.store.get(&format!("task:{id}")).unwrap().unwrap();
    assert_eq!(received.state, TransferState::Completed);
    assert_eq!(sent.completed_bytes, bytes.len() as u64);
    let out = Path::new(received.target_dir.as_ref().unwrap()).join("资料😀");
    assert_eq!(std::fs::read(out.join("large.bin")).unwrap(), bytes);
    assert_eq!(std::fs::metadata(out.join("空文件.txt")).unwrap().len(), 0);
    assert!(out.join("空目录").is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conversation_send_keeps_its_recipient_while_selection_changes() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    connect(&a, &b).await;
    connect(&a, &c).await;
    let source = a.root.path().join("bound.txt");
    std::fs::write(&source, vec![7u8; 128 * 1024]).unwrap();
    let app = a.app.clone();
    let b_id = b.app.identity.device_id.clone();
    let send = tokio::spawn(async move {
        app.send_paths(&b_id, vec![source.to_string_lossy().into_owned()])
            .await
            .unwrap()
    });
    a.app
        .reconnect_device(&c.app.identity.device_id)
        .await
        .unwrap();
    let id = send.await.unwrap();
    let sent = finished(&a.app, &id).await;
    assert_eq!(sent.peer.device_id, b.app.identity.device_id);
    assert!(b
        .app
        .store
        .get::<TransferRecord>(&format!("task:{id}"))
        .unwrap()
        .is_some());
    assert!(c
        .app
        .store
        .get::<TransferRecord>(&format!("task:{id}"))
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn service_chat_ack_is_durable_and_remote_revocation_preserves_draft() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let peer_id = &b.app.identity.device_id;
    a.app.store.save_draft(peer_id, "保留草稿").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    a.app.send_text(peer_id, &id, "你好\n消息").await.unwrap();
    a.app.send_text(peer_id, &id, "你好\n消息").await.unwrap();
    let received = b
        .app
        .store
        .chat_messages(&a.app.identity.device_id, None, 50)
        .unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(
        a.app.conversation(peer_id, None, 50).unwrap().messages[0].state,
        "sent"
    );
    b.app
        .unpair_device(&a.app.identity.device_id)
        .await
        .unwrap();
    assert!(a
        .app
        .send_text(peer_id, &uuid::Uuid::new_v4().to_string(), "不应送达")
        .await
        .is_err());
    assert_eq!(
        b.app
            .store
            .chat_messages(&a.app.identity.device_id, None, 50)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        a.app
            .store
            .get::<DeviceRecord>(&format!("device:{peer_id}"))
            .unwrap()
            .unwrap()
            .draft,
        "保留草稿"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_restart_queries_durable_receiver_blocks_after_lost_ack() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let input = a.root.path().join("resume.bin");
    std::fs::write(&input, vec![0x7b; CHUNK_SIZE as usize + 777]).unwrap();
    let selection = files::prepare(vec![input.to_string_lossy().into_owned()]).unwrap();
    let id = selection.manifest.id.clone();
    a.app
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    let file_id = selection.manifest.entries[0].id.clone();
    let chunk = files::read_chunk(&selection, &file_id, 0).unwrap();
    a.app
        .network
        .send_chunk(&peer, &id, &file_id, 0, chunk)
        .await
        .unwrap();
    // Model a lost ACK: local progress is zero while receiver already fsynced the first block.
    a.app
        .store
        .put_task(&TransferRecord {
            id: id.clone(),
            direction: Direction::Send,
            state: TransferState::Transferring,
            manifest: selection.manifest,
            peer: peer.clone(),
            source_paths: selection.source_paths,
            target_dir: None,
            options: Default::default(),
            target_paths: Default::default(),
            remote_receipt: None,
            remote_partial_directory: None,
            completed_chunks: vec![],
            published_files: vec![],
            completed_bytes: 0,
            created_at: 1,
            error: None,
        })
        .unwrap();
    let root = a.stop().await;
    let restarted = Service::new(root.path()).unwrap();
    let saved: TransferRecord = restarted.store.get(&format!("task:{id}")).unwrap().unwrap();
    assert_eq!(saved.state, TransferState::Paused);
    restarted.control_transfer(&id, "resume").await.unwrap();
    let sent = finished(&restarted, &id).await;
    assert_eq!(sent.completed_chunks.len(), 2);
    assert_eq!(sent.completed_bytes, CHUNK_SIZE + 777);
    assert_eq!(
        restarted
            .network
            .send_status(&peer, &id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_replays_receiver_setup_interrupted_before_directory_creation() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let input = a.root.path().join("interrupted.txt");
    std::fs::write(&input, b"resume interrupted directory initialization").unwrap();
    let selection = files::prepare(vec![input.to_string_lossy().into_owned()]).unwrap();
    let mut remote = a
        .app
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    remote.state = TransferState::Preparing;
    b.app.store.put_task(&remote).unwrap();
    std::fs::remove_dir_all(remote.target_dir.as_ref().unwrap()).unwrap();
    let id = a.app.sender.create(selection, peer).unwrap();
    finished(&a.app, &id).await;
    assert_eq!(
        std::fs::read(Path::new(remote.target_dir.as_ref().unwrap()).join("interrupted.txt"))
            .unwrap(),
        b"resume interrupted directory initialization"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_recovers_received_data_without_requiring_old_source_files() {
    for (publish, remove_source) in [(true, true), (true, false), (false, true)] {
        let a = Node::new().await;
        let b = Node::new().await;
        let peer = connect(&a, &b).await;
        let input = a.root.path().join("delivered.txt");
        let original = b"durable receiver data before a lost completion reply";
        std::fs::write(&input, original).unwrap();
        let selection = files::prepare(vec![input.to_string_lossy().into_owned()]).unwrap();
        let id = selection.manifest.id.clone();
        a.app
            .network
            .send_create(&peer, &selection.manifest)
            .await
            .unwrap();
        let entry = &selection.manifest.entries[0];
        a.app
            .network
            .send_chunk(
                &peer,
                &id,
                &entry.id,
                0,
                files::read_chunk(&selection, &entry.id, 0).unwrap(),
            )
            .await
            .unwrap();
        if publish {
            a.app.network.send_complete(&peer, &id).await.unwrap();
        }
        a.app
            .store
            .put_task(&TransferRecord {
                id: id.clone(),
                direction: Direction::Send,
                state: TransferState::Verifying,
                manifest: selection.manifest,
                peer: peer.clone(),
                source_paths: selection.source_paths,
                target_dir: None,
                options: Default::default(),
                target_paths: Default::default(),
                remote_receipt: None,
                remote_partial_directory: None,
                completed_chunks: vec![],
                published_files: vec![],
                completed_bytes: 0,
                created_at: 1,
                error: None,
            })
            .unwrap();
        if remove_source {
            std::fs::remove_file(&input).unwrap();
        } else {
            std::fs::write(&input, b"user replaced the already delivered source").unwrap();
        }
        let root = a.stop().await;
        let restarted = Service::new(root.path()).unwrap();
        restarted.control_transfer(&id, "resume").await.unwrap();
        let sent = finished(&restarted, &id).await;
        let remote = restarted.network.send_status(&peer, &id).await.unwrap();
        assert_eq!(remote.state, TransferState::Completed);
        assert_eq!(sent.completed_bytes, original.len() as u64);
        assert_eq!(sent.published_files, remote.published_files);
        assert_eq!(
            std::fs::read(Path::new(remote.target_dir.as_ref().unwrap()).join("delivered.txt"))
                .unwrap(),
            original
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resuming_missing_blocks_rejects_modified_already_received_source_content() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let input = a.root.path().join("partial.bin");
    let mut original = vec![0x31; CHUNK_SIZE as usize + 9];
    std::fs::write(&input, &original).unwrap();
    let selection = files::prepare(vec![input.to_string_lossy().into_owned()]).unwrap();
    let id = selection.manifest.id.clone();
    a.app
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    let entry = &selection.manifest.entries[0];
    a.app
        .network
        .send_chunk(
            &peer,
            &id,
            &entry.id,
            0,
            files::read_chunk(&selection, &entry.id, 0).unwrap(),
        )
        .await
        .unwrap();
    a.app
        .store
        .put_task(&TransferRecord {
            id: id.clone(),
            direction: Direction::Send,
            state: TransferState::Paused,
            manifest: selection.manifest,
            peer: peer.clone(),
            source_paths: selection.source_paths,
            target_dir: None,
            options: Default::default(),
            target_paths: Default::default(),
            remote_receipt: None,
            remote_partial_directory: None,
            completed_chunks: vec![],
            published_files: vec![],
            completed_bytes: 0,
            created_at: 1,
            error: None,
        })
        .unwrap();
    // The missing final block is unchanged; full source verification must still
    // reject a changed prefix instead of silently combining two source versions.
    original[0] ^= 0xff;
    std::fs::write(&input, original).unwrap();
    a.app.control_transfer(&id, "resume").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task: TransferRecord = a.app.store.get(&format!("task:{id}")).unwrap().unwrap();
            if task.state == TransferState::Failed {
                assert!(task.error.unwrap().contains("变化"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let remote = a.app.network.send_status(&peer, &id).await.unwrap();
    assert_eq!(remote.completed_chunks.len(), 1);
    assert!(remote.published_files.is_empty());
    assert!(!Path::new(remote.target_dir.as_ref().unwrap())
        .join("partial.bin")
        .exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_source_fails_without_publishing_mixed_data() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let input = a.root.path().join("edit.txt");
    std::fs::write(&input, "old content").unwrap();
    let prepared = files::prepare(vec![input.to_string_lossy().into_owned()]).unwrap();
    std::fs::write(&input, "new content").unwrap();
    let id = a.app.sender.create(prepared, peer).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task: TransferRecord = a.app.store.get(&format!("task:{id}")).unwrap().unwrap();
            if task.state == TransferState::Failed {
                assert!(task.error.unwrap().contains("变化"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(b
        .app
        .store
        .get::<TransferRecord>(&format!("task:{id}"))
        .unwrap()
        .is_none());
}

#[test]
fn receive_records_restore_paused_and_no_source_paths_leave_sender() {
    let root = tempfile::tempdir().unwrap();
    let service = Service::new(root.path()).unwrap();
    let manifest = TransferManifest {
        id: uuid::Uuid::new_v4().to_string(),
        entries: vec![],
        chunk_size: CHUNK_SIZE,
        total_bytes: 0,
    };
    let record = TransferRecord {
        id: manifest.id.clone(),
        direction: Direction::Receive,
        state: TransferState::Transferring,
        manifest,
        peer: PeerEndpoint {
            address: "127.0.0.1:39871".into(),
            device_id: "a".repeat(64),
            fingerprint: "a".repeat(64),
            device_name: "peer".into(),
        },
        source_paths: BTreeMap::new(),
        target_dir: None,
        options: Default::default(),
        target_paths: Default::default(),
        remote_receipt: None,
        remote_partial_directory: None,
        completed_chunks: vec![],
        published_files: vec![],
        completed_bytes: 0,
        created_at: 1,
        error: None,
    };
    service.store.put_task(&record).unwrap();
    drop(service);
    let restarted = Service::new(root.path()).unwrap();
    assert_eq!(
        restarted
            .store
            .get::<TransferRecord>(&format!("task:{}", record.id))
            .unwrap()
            .unwrap()
            .state,
        TransferState::Paused
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automation_transfer_returns_receiver_receipt_and_completed_resume_needs_no_source() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let root = a.root.path().canonicalize().unwrap();
    let source = root.join("明确授权 中文.txt");
    std::fs::write(&source, "safe transfer 😀\n").unwrap();
    let queued = a
        .app
        .automation_transfer_start_checked(
            &peer.device_id,
            vec![source.to_string_lossy().into_owned()],
            vec![root.to_string_lossy().into_owned()],
            TransferOptions::default(),
            Arc::new(|| Ok(())),
        )
        .await
        .unwrap();
    let sent = finished(&a.app, &queued.id).await;
    assert!(sent.options.strict_resume);
    let receipt = sent.remote_receipt.as_ref().unwrap();
    assert!(receipt.all_verified);
    assert_eq!(receipt.files.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&receipt.files[0].absolute_path).unwrap(),
        "safe transfer 😀\n"
    );
    assert!(a
        .app
        .automation_transfer_status("another-device", &queued.id)
        .is_err());
    assert!(
        a.app
            .snapshot()
            .unwrap()
            .tasks
            .iter()
            .find(|task| task.id == queued.id)
            .unwrap()
            .target_dir
            .is_none(),
        "a remote path must not become a local-open destination"
    );
    std::fs::remove_file(&source).unwrap();
    let resumed = a
        .app
        .automation_transfer_resume_checked(
            &peer.device_id,
            &queued.id,
            &sent.manifest.digest(),
            Vec::new(),
            Arc::new(|| Ok(())),
        )
        .await
        .unwrap();
    assert_eq!(resumed, sent);
    assert_eq!(
        a.app
            .automation_transfer_cancel(&peer.device_id, &queued.id)
            .await
            .unwrap(),
        sent
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn source_grant_and_late_revocation_stop_automation_before_enqueue() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let root = a.root.path().canonicalize().unwrap();
    let source = root.join("grant-check.txt");
    std::fs::write(&source, b"must remain local").unwrap();
    let wrong_root = b.root.path().canonicalize().unwrap();
    assert!(a
        .app
        .automation_transfer_start(
            &peer.device_id,
            vec![source.to_string_lossy().into_owned()],
            vec![wrong_root.to_string_lossy().into_owned()],
            TransferOptions::default()
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("permission_denied"));
    let checks = Arc::new(AtomicUsize::new(0));
    let counter = checks.clone();
    let error = a
        .app
        .automation_transfer_start_checked(
            &peer.device_id,
            vec![source.to_string_lossy().into_owned()],
            vec![root.to_string_lossy().into_owned()],
            TransferOptions::default(),
            Arc::new(move || {
                anyhow::ensure!(
                    counter.fetch_add(1, Ordering::SeqCst) == 0,
                    "permission_denied: client was revoked while preparing"
                );
                Ok(())
            }),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("revoked"));
    assert!(checks.load(Ordering::SeqCst) >= 2);
    assert!(a
        .app
        .store
        .list::<TransferRecord>("task:")
        .unwrap()
        .is_empty());
    assert!(b
        .app
        .store
        .list::<TransferRecord>("task:")
        .unwrap()
        .is_empty());
}
