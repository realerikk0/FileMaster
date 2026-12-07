mod common;
use filemaster::{files, model::*, network::RemoteFailure, service::Service};
use std::{net::TcpListener, path::Path, sync::Arc, time::Duration};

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
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if tokio::net::TcpStream::connect(address).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("TLS test listener did not start");
        Self {
            root,
            app,
            server,
            address: address.to_string(),
        }
    }

    fn selection(&self, name: &str) -> PreparedSelection {
        let path = self.root.path().join(name);
        std::fs::write(&path, b"FileMaster real TLS control regression").unwrap();
        files::prepare(vec![path.to_string_lossy().into_owned()]).unwrap()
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
    let connected = a.app.connect(&b.address).await.unwrap();
    assert_eq!(connected.status, "ready");
    connected.peer
}

fn outgoing(
    selection: &PreparedSelection,
    peer: PeerEndpoint,
    state: TransferState,
) -> TransferRecord {
    TransferRecord {
        id: selection.manifest.id.clone(),
        direction: Direction::Send,
        state,
        manifest: selection.manifest.clone(),
        peer,
        source_paths: selection.source_paths.clone(),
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
    }
}

fn task(app: &Service, id: &str) -> TransferRecord {
    app.store.get(&format!("task:{id}")).unwrap().unwrap()
}

fn outbox(app: &Service, id: &str) -> Option<serde_json::Value> {
    app.store.get(&format!("cancel:{id}")).unwrap()
}

async fn wait_for(app: &Service, id: &str, state: TransferState) -> TransferRecord {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let record = task(app, id);
            if record.state == state {
                return record;
            }
            assert!(
                !matches!(
                    record.state,
                    TransferState::Failed | TransferState::Cancelled
                ),
                "unexpected {:?}: {:?}",
                record.state,
                record.error
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "task {id} never reached {state:?}; current={:?}",
            task(app, id)
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_outbox_survives_restart_then_clears_after_remote_ack() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("restart-cancel.txt");
    let id = &selection.manifest.id;
    a.app
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    let cancelled = outgoing(&selection, peer.clone(), TransferState::Cancelled);
    a.app.store.cancel_task(&cancelled).unwrap();
    let pending = outbox(&a.app, id).expect("atomic cancel must also persist its outbox");
    assert_eq!(pending["id"], *id);
    assert_eq!(pending["peer"]["device_id"], peer.device_id);
    let root = a.stop().await;
    let restarted = Service::new(root.path()).unwrap();
    assert_eq!(task(&restarted, id).state, TransferState::Cancelled);
    assert!(outbox(&restarted, id).is_some());
    assert_eq!(task(&b.app, id).state, TransferState::Transferring);
    restarted.sender.retry_cancellations().await;
    assert!(outbox(&restarted, id).is_none());
    assert_eq!(task(&b.app, id).state, TransferState::Cancelled);
    assert!(task(&restarted, id).error.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_receiver_wins_over_stale_local_cancel() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("completed.txt");
    let id = &selection.manifest.id;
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
            id,
            &entry.id,
            0,
            files::read_chunk(&selection, &entry.id, 0).unwrap(),
        )
        .await
        .unwrap();
    let remote = a.app.network.send_complete(&peer, id).await.unwrap();
    assert_eq!(remote.state, TransferState::Completed);
    a.app
        .store
        .put_task(&outgoing(&selection, peer, TransferState::Transferring))
        .unwrap();
    a.app.sender.control(id, "cancel").await.unwrap();
    let local = task(&a.app, id);
    assert_eq!(local.state, TransferState::Completed);
    assert_eq!(local.completed_bytes, selection.manifest.total_bytes);
    assert_eq!(local.published_files, remote.published_files);
    assert!(local.error.is_none());
    assert!(outbox(&a.app, id).is_none());
    assert!(Path::new(remote.target_dir.as_ref().unwrap())
        .join(&entry.relative_path)
        .is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_of_unknown_remote_task_uses_typed_404_and_clears_outbox() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("never-created.txt");
    let id = &selection.manifest.id;
    let error = a.app.network.send_status(&peer, id).await.unwrap_err();
    let remote = error
        .downcast_ref::<RemoteFailure>()
        .expect("missing task must preserve its typed network error");
    assert_eq!(remote.status, 404);
    assert_eq!(remote.code.as_deref(), Some("task_not_found"));
    a.app
        .store
        .put_task(&outgoing(&selection, peer, TransferState::Transferring))
        .unwrap();
    a.app.sender.control(id, "cancel").await.unwrap();
    assert_eq!(task(&a.app, id).state, TransferState::Cancelled);
    assert!(task(&a.app, id).error.is_none());
    assert!(outbox(&a.app, id).is_none());
    a.app.sender.retry_cancellations().await;
    assert!(outbox(&a.app, id).is_none());
    assert!(b
        .app
        .store
        .get::<TransferRecord>(&format!("task:{id}"))
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiver_pause_waits_and_receiver_resume_alone_finishes_sender() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("receiver-paused.txt");
    let id = selection.manifest.id.clone();
    a.app
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    b.app.control_transfer(&id, "pause").await.unwrap();
    a.app.sender.create(selection, peer).unwrap();
    let waiting = wait_for(&a.app, &id, TransferState::Waiting).await;
    assert!(waiting.error.as_deref().is_some_and(|e| e.contains("暂停")));
    assert_eq!(task(&b.app, &id).state, TransferState::Paused);
    assert!(a
        .app
        .store
        .get::<bool>(&format!("resume:{id}"))
        .unwrap()
        .is_none());
    // No sender-side resume command: the existing sender worker must poll again.
    b.app.control_transfer(&id, "resume").await.unwrap();
    let sent = wait_for(&a.app, &id, TransferState::Completed).await;
    assert_eq!(sent.completed_bytes, sent.manifest.total_bytes);
    assert_eq!(task(&b.app, &id).state, TransferState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_uses_latest_known_endpoint_instead_of_stale_task_address() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("moved-peer.txt");
    let id = selection.manifest.id.clone();
    let mut stale = peer.clone();
    stale.address = "127.0.0.1:1".into();
    a.app
        .store
        .put_task(&outgoing(&selection, stale, TransferState::Paused))
        .unwrap();
    let known = a.app.network.known_peers().unwrap();
    assert!(known
        .iter()
        .any(|p| p.device_id == peer.device_id && p.address == b.address));
    a.app.control_transfer(&id, "resume").await.unwrap();
    let sent = wait_for(&a.app, &id, TransferState::Completed).await;
    assert_eq!(sent.peer.address, b.address);
    assert_eq!(task(&b.app, &id).state, TransferState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_future_port_does_not_change_current_endpoint_advertisement() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let reserved_future_port = TcpListener::bind("127.0.0.1:0").unwrap();
    let new_port = reserved_future_port.local_addr().unwrap().port();
    let bound_port = a.address.parse::<std::net::SocketAddr>().unwrap().port();
    assert_ne!(new_port, bound_port);
    let mut settings = a.app.store.settings().unwrap();
    settings.listen_port = new_port;
    a.app.save_settings(settings).unwrap();
    assert_eq!(a.app.store.settings().unwrap().listen_port, new_port);
    assert_eq!(a.app.connect(&b.address).await.unwrap().status, "ready");
    let peers = b.app.network.known_peers().unwrap();
    let observed = peers
        .iter()
        .find(|peer| peer.device_id == a.app.identity.info().device_id)
        .unwrap();
    assert_eq!(
        observed.address, a.address,
        "hello must advertise the active listener, not a setting that requires restart"
    );
    assert_eq!(
        b.app.connect(&observed.address).await.unwrap().status,
        "ready"
    );
}

mod creation_races {
    use super::*;
    use axum::{
        extract::{Path, State},
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use hyper_util::{rt::TokioIo, service::TowerToHyperService};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct DelayedPeer {
        app: Arc<Service>,
        peer: PeerEndpoint,
        port: u16,
        create_started: Arc<Notify>,
        release_create: Arc<Notify>,
        cancel_missing: Arc<Notify>,
        release_missing: Arc<Notify>,
        delay_missing: Arc<AtomicBool>,
    }

    async fn hello(State(state): State<DelayedPeer>) -> Json<PeerHello> {
        Json(state.app.network.hello().unwrap())
    }

    async fn exchange(State(state): State<DelayedPeer>) -> Json<Value> {
        Json(
            json!({"hello": state.app.network.hello().unwrap(), "listen_port": state.port, "paired": true}),
        )
    }

    fn response(result: anyhow::Result<TransferRecord>) -> Response {
        match result {
            Ok(task) => Json(task).into_response(),
            Err(error) if error.is::<MissingTransfer>() => (
                StatusCode::NOT_FOUND,
                Json(json!({"error": error.to_string(), "code": "task_not_found"})),
            )
                .into_response(),
            Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
        }
    }

    async fn create(State(state): State<DelayedPeer>, Json(value): Json<Value>) -> Response {
        state.create_started.notify_one();
        state.release_create.notified().await;
        let manifest = serde_json::from_value(value["manifest"].clone()).unwrap();
        response(state.app.receiver.create(manifest, state.peer).await)
    }

    async fn status(State(state): State<DelayedPeer>, Path(id): Path<String>) -> Response {
        response(state.app.receiver.status(&id, &state.peer.device_id).await)
    }

    async fn control(
        State(state): State<DelayedPeer>,
        Path(id): Path<String>,
        Json(value): Json<Value>,
    ) -> Response {
        let result = state
            .app
            .receiver
            .control(
                &id,
                &state.peer.device_id,
                value["action"].as_str().unwrap(),
            )
            .await;
        if result.as_ref().is_err_and(|e| e.is::<MissingTransfer>())
            && state.delay_missing.swap(false, Ordering::SeqCst)
        {
            state.cancel_missing.notify_one();
            state.release_missing.notified().await;
        }
        response(result)
    }

    async fn cancelled(a: &Service, b: &Service, id: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let remote: Option<TransferRecord> = b.store.get(&format!("task:{id}")).unwrap();
                if remote.is_some_and(|t| t.state == TransferState::Cancelled)
                    && outbox(a, id).is_none()
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("late creation was not cancelled");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_in_flight_create_retries_even_when_404_reply_arrives_late() {
        for delay_missing in [false, true] {
            let a = Node::new().await;
            let b = Node::new().await;
            common::authorize(&a.app, &b.app);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let state = DelayedPeer {
                app: b.app.clone(),
                peer: PeerEndpoint {
                    device_id: a.app.identity.device_id.clone(),
                    fingerprint: a.app.identity.device_id.clone(),
                    device_name: "sender".into(),
                    address: a.address.clone(),
                },
                port: address.port(),
                create_started: Arc::new(Notify::new()),
                release_create: Arc::new(Notify::new()),
                cancel_missing: Arc::new(Notify::new()),
                release_missing: Arc::new(Notify::new()),
                delay_missing: Arc::new(AtomicBool::new(delay_missing)),
            };
            // Delay dispatch into the real Receiver to model a create body
            // arriving behind cancellation on a separate HTTPS connection.
            let router = Router::new()
                .route("/v1/hello", get(hello))
                .route("/v2/hello", post(exchange))
                .route("/v2/transfers", post(create))
                .route("/v2/transfers/{id}", get(status))
                .route("/v2/transfers/{id}/control", post(control))
                .with_state(state.clone());
            let acceptor =
                tokio_rustls::TlsAcceptor::from(Arc::new(b.app.identity.server_config().unwrap()));
            let server = tokio::spawn(async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let acceptor = acceptor.clone();
                    let router = router.clone();
                    tokio::spawn(async move {
                        let tls = acceptor.accept(socket).await.unwrap();
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(tls), TowerToHyperService::new(router))
                            .await;
                    });
                }
            });
            let peer = a.app.connect(&address.to_string()).await.unwrap().peer;
            let id = a
                .app
                .sender
                .create(a.selection("cancel-race.txt"), peer)
                .unwrap();
            tokio::time::timeout(Duration::from_secs(10), state.create_started.notified())
                .await
                .unwrap();
            let sender = a.app.sender.clone();
            let cancel_id = id.clone();
            let cancel = tokio::spawn(async move { sender.control(&cancel_id, "cancel").await });
            if delay_missing {
                tokio::time::timeout(Duration::from_secs(10), state.cancel_missing.notified())
                    .await
                    .unwrap();
                state.release_create.notify_one();
                cancelled(&a.app, &b.app, &id).await;
                // The original 404 must not overwrite a newer confirmed cancel.
                state.release_missing.notify_one();
                cancel.await.unwrap().unwrap();
            } else {
                cancel.await.unwrap().unwrap();
                assert!(outbox(&a.app, &id).is_some());
                state.release_create.notify_one();
                cancelled(&a.app, &b.app, &id).await;
            }
            let local = task(&a.app, &id);
            assert_eq!(local.state, TransferState::Cancelled);
            assert!(local.error.is_none());
            assert!(a
                .app
                .store
                .get::<bool>(&format!("create-pending:{id}"))
                .unwrap()
                .is_none());
            server.abort();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncertain_create_survives_restart_and_keeps_retrying_cancellation_after_404() {
    let a = Node::new().await;
    let b = Node::new().await;
    let peer = connect(&a, &b).await;
    let selection = a.selection("uncertain-create.txt");
    let id = &selection.manifest.id;
    // A process exit or network timeout can leave the create result unknown.
    a.app
        .store
        .put(&format!("create-pending:{id}"), &true)
        .unwrap();
    a.app
        .store
        .cancel_task(&outgoing(
            &selection,
            peer.clone(),
            TransferState::Cancelled,
        ))
        .unwrap();
    let root = a.stop().await;
    let restarted = Service::new(root.path()).unwrap();
    restarted.sender.retry_cancellations().await;
    assert!(outbox(&restarted, id).is_some());
    restarted
        .network
        .send_create(&peer, &selection.manifest)
        .await
        .unwrap();
    restarted.sender.retry_cancellations().await;
    assert_eq!(task(&b.app, id).state, TransferState::Cancelled);
    assert!(outbox(&restarted, id).is_none());
    assert!(restarted
        .store
        .get::<bool>(&format!("create-pending:{id}"))
        .unwrap()
        .is_none());
}
