mod common;
use filemaster::{model::*, service::Service};
use std::{
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Node {
    root: tempfile::TempDir,
    app: Arc<Service>,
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
        app.start().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if tokio::net::TcpStream::connect(address).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("listener did not start");
        Self {
            root,
            app,
            address: address.to_string(),
        }
    }
}

async fn connect(a: &Node, b: &Node) {
    common::authorize(&a.app, &b.app);
    assert_eq!(a.app.connect(&b.address).await.unwrap().status, "ready");
}

// Hold new TLS connections without changing the actual peer certificate. This
// exercises stale requests through the real HTTPS handshake rather than a mock.
struct GateProxy {
    address: String,
    target: Arc<Mutex<String>>,
    blocked: Arc<AtomicBool>,
    accepted: Arc<Notify>,
    release: Arc<Notify>,
    listener: tokio::task::JoinHandle<()>,
}
impl GateProxy {
    async fn new(target: String) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let blocked = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let target = Arc::new(Mutex::new(target));
        let target_task = target.clone();
        let (blocked_task, accepted_task, release_task) =
            (blocked.clone(), accepted.clone(), release.clone());
        let listener = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (blocked, accepted, release, target) = (
                    blocked_task.clone(),
                    accepted_task.clone(),
                    release_task.clone(),
                    target_task.clone(),
                );
                tokio::spawn(async move {
                    if blocked.load(Ordering::SeqCst) {
                        let released = release.notified();
                        tokio::pin!(released);
                        released.as_mut().enable();
                        accepted.notify_one();
                        if blocked.load(Ordering::SeqCst) {
                            released.await;
                        }
                    }
                    let target = target.lock().unwrap().clone();
                    if let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
                    }
                });
            }
        });
        Self {
            address,
            target,
            blocked,
            accepted,
            release,
            listener,
        }
    }
    fn block(&self) {
        self.blocked.store(true, Ordering::SeqCst);
    }
    fn replace_target(&self, target: &str) {
        *self.target.lock().unwrap() = target.to_owned();
    }
    async fn wait_for_request(&self) {
        tokio::time::timeout(Duration::from_secs(8), self.accepted.notified())
            .await
            .expect("no delayed connection arrived");
    }
    fn unblock(&self) {
        self.blocked.store(false, Ordering::SeqCst);
        self.release.notify_waiters();
    }
}
impl Drop for GateProxy {
    fn drop(&mut self) {
        self.unblock();
        self.listener.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_new_target_clears_old_ready_and_prevents_send() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let input = a.root.path().join("only-for-b.txt");
    std::fs::write(&input, b"private").unwrap();
    a.app
        .prepare_paths(vec![input.to_string_lossy().into_owned()])
        .await
        .unwrap();
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable = unused.local_addr().unwrap().to_string();
    drop(unused);
    assert!(a.app.connect(&unreachable).await.is_err());
    assert!(a.app.snapshot().unwrap().peer.is_none());
    assert!(a.app.start_transfer().await.is_err());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delayed_old_connection_cannot_replace_new_target() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    connect(&a, &b).await;
    let proxy = GateProxy::new(b.address.clone()).await;
    proxy.block();
    let (app, address) = (a.app.clone(), proxy.address.clone());
    let old = tokio::spawn(async move { app.connect(&address).await });
    proxy.wait_for_request().await;
    assert!(a.app.snapshot().unwrap().peer.is_none());
    common::authorize(&a.app, &c.app);
    let newest = a.app.connect(&c.address).await.unwrap();
    proxy.unblock();
    assert!(old
        .await
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("连接目标已改变"));
    let actual = a.app.snapshot().unwrap().peer.unwrap();
    assert_eq!(actual.peer.device_id, newest.peer.device_id);
    assert_eq!(actual.peer.address, c.address);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_new_connection_keeps_a_delayed_old_handshake_invalid() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let proxy = GateProxy::new(b.address.clone()).await;
    proxy.block();
    let (app, address) = (a.app.clone(), proxy.address.clone());
    let old = tokio::spawn(async move { app.connect(&address).await });
    proxy.wait_for_request().await;
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable = unused.local_addr().unwrap().to_string();
    drop(unused);
    assert!(a.app.connect(&unreachable).await.is_err());
    proxy.unblock();
    assert!(old.await.unwrap().is_err());
    assert!(a.app.snapshot().unwrap().peer.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_heartbeat_cannot_restore_a_previous_target() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    connect(&a, &b).await;
    let proxy = GateProxy::new(b.address.clone()).await;
    assert_eq!(a.app.connect(&proxy.address).await.unwrap().status, "ready");
    proxy.block();
    proxy.wait_for_request().await;
    common::authorize(&a.app, &c.app);
    assert_eq!(a.app.connect(&c.address).await.unwrap().status, "ready");
    proxy.unblock();
    // A stale heartbeat response must not restore an earlier selected target.
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let view = a.app.snapshot().unwrap().peer.unwrap();
        assert_eq!(view.peer.device_id, c.app.identity.device_id);
        assert_eq!(view.peer.address, c.address);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_file_selection_during_ready_check_requires_new_confirmation() {
    let a = Node::new().await;
    let b = Node::new().await;
    connect(&a, &b).await;
    let proxy = GateProxy::new(b.address.clone()).await;
    a.app.connect(&proxy.address).await.unwrap();
    let input = a.root.path().join("confirmed.txt");
    std::fs::write(&input, b"confirmed").unwrap();
    a.app
        .prepare_paths(vec![input.to_string_lossy().into_owned()])
        .await
        .unwrap();
    proxy.block();
    let app = a.app.clone();
    let send = tokio::spawn(async move { app.start_transfer().await });
    proxy.wait_for_request().await;
    a.app.clear_selection().unwrap();
    proxy.unblock();
    assert!(send
        .await
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("待发送文件已改变"));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_identity_during_send_requires_manual_reconnection() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    let proxy = GateProxy::new(b.address.clone()).await;
    common::authorize(&a.app, &b.app);
    let original = a.app.connect(&proxy.address).await.unwrap();
    let input = a.root.path().join("confirmed-for-original.txt");
    std::fs::write(&input, b"private selection").unwrap();
    a.app
        .prepare_paths(vec![input.to_string_lossy().into_owned()])
        .await
        .unwrap();
    proxy.block();
    let app = a.app.clone();
    let send = tokio::spawn(async move { app.start_transfer().await });
    proxy.wait_for_request().await;
    proxy.replace_target(&c.address);
    proxy.unblock();
    assert!(send.await.unwrap().is_err());
    let snapshot = a.app.snapshot().unwrap();
    assert!(snapshot.peer.is_none());
    assert!(snapshot.selection.is_some());
    for node in [&a, &b, &c] {
        assert!(node
            .app
            .store
            .list::<TransferRecord>("task:")
            .unwrap()
            .is_empty());
    }

    // An explicit new address lookup cannot silently grant a changed identity.
    let selected = a.app.connect(&proxy.address).await.unwrap();
    assert_eq!(selected.status, "pairing_required");
    assert!(a.app.start_transfer().await.is_err());
    let code = c.app.network.pairing.generate_code().unwrap();
    a.app
        .network
        .pair(&proxy.address, &code.code)
        .await
        .unwrap();
    a.app.connect(&proxy.address).await.unwrap();
    assert_ne!(selected.peer.device_id, original.peer.device_id);
    assert_eq!(selected.peer.device_id, c.app.identity.device_id);
    let id = a.app.start_transfer().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let task: TransferRecord = a.app.store.get(&format!("task:{id}")).unwrap().unwrap();
            if task.state == TransferState::Completed {
                break;
            }
            assert_ne!(task.state, TransferState::Failed, "{:?}", task.error);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("manually selected replacement did not receive the transfer");
    let received: TransferRecord = c.app.store.get(&format!("task:{id}")).unwrap().unwrap();
    assert_eq!(
        std::fs::read(
            std::path::Path::new(received.target_dir.as_ref().unwrap())
                .join("confirmed-for-original.txt")
        )
        .unwrap(),
        b"private selection"
    );
    assert!(b
        .app
        .store
        .list::<TransferRecord>("task:")
        .unwrap()
        .is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_preserves_selected_identity_when_the_address_changes_owner() {
    let a = Node::new().await;
    let b = Node::new().await;
    let c = Node::new().await;
    let proxy = GateProxy::new(b.address.clone()).await;
    common::authorize(&a.app, &b.app);
    a.app.connect(&proxy.address).await.unwrap();
    proxy.replace_target(&c.address);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let peer = a.app.snapshot().unwrap().peer.unwrap();
            assert_eq!(peer.peer.device_id, b.app.identity.device_id);
            if peer.status == "offline" {
                assert!(peer.error.is_some());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("failed pinned heartbeat left the old selection Ready");
    assert!(c.app.network.known_peers().unwrap().is_empty());
}
