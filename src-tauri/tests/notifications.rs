use bytes::Bytes;
use filemaster::{
    files,
    model::*,
    receiver::{ReceiveCompleted, Receiver},
    storage::Store,
};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::broadcast::{self, error::TryRecvError};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<Store>,
    receiver: Receiver,
    source: PathBuf,
    peer: PeerEndpoint,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(&dir.path().join("database")).unwrap());
        let mut settings = store.settings().unwrap();
        settings.download_dir = dir.path().join("received").to_string_lossy().into_owned();
        settings.public_ip_enabled = false;
        store.save_settings(&settings).unwrap();
        let receiver = Receiver::new(store.clone());
        let source = dir.path().join("收件📦");
        fs::create_dir(&source).unwrap();
        Self {
            _dir: dir,
            store,
            receiver,
            source,
            peer: PeerEndpoint {
                address: "127.0.0.1:39871".into(),
                device_id: "notification-peer".into(),
                fingerprint: "notification-peer-fingerprint".into(),
                device_name: "发送电脑".into(),
            },
        }
    }

    fn prepare(&self) -> PreparedSelection {
        files::prepare(vec![self.source.to_string_lossy().into_owned()]).unwrap()
    }

    async fn create(&self, selection: &PreparedSelection) -> TransferRecord {
        self.receiver
            .create(selection.manifest.clone(), self.peer.clone())
            .await
            .unwrap()
    }

    async fn upload(&self, selection: &PreparedSelection) {
        for entry in &selection.manifest.entries {
            for index in 0..entry.chunk_hashes.len() as u64 {
                upload_chunk(&self.receiver, selection, &self.peer, entry, index).await;
            }
        }
    }
}

async fn upload_chunk(
    receiver: &Receiver,
    selection: &PreparedSelection,
    peer: &PeerEndpoint,
    entry: &Entry,
    index: u64,
) {
    receiver
        .put_chunk(
            &selection.manifest.id,
            &peer.device_id,
            &entry.id,
            index,
            Bytes::from(files::read_chunk(selection, &entry.id, index).unwrap()),
        )
        .await
        .unwrap();
}

fn no_event(events: &mut broadcast::Receiver<ReceiveCompleted>) {
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

async fn next_event(events: &mut broadcast::Receiver<ReceiveCompleted>) -> ReceiveCompleted {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("completion event was not delivered")
        .unwrap()
}

#[tokio::test]
async fn completed_batch_notifies_after_files_and_completed_state_are_durable() {
    let fx = Fixture::new();
    fs::write(fx.source.join("一.txt"), b"first payload").unwrap();
    fs::write(fx.source.join("二.txt"), b"second payload").unwrap();
    fs::write(fx.source.join("空.txt"), []).unwrap();
    fs::create_dir(fx.source.join("空目录")).unwrap();
    let selection = fx.prepare();
    let mut events = fx.receiver.subscribe_completed();
    let mut other_subscriber = fx.receiver.clone().subscribe_completed();
    let task = fx.create(&selection).await;
    no_event(&mut events);
    fx.upload(&selection).await;
    no_event(&mut events);

    let receiver = fx.receiver.clone();
    let id = task.id.clone();
    let peer_id = fx.peer.device_id.clone();
    let completion = tokio::spawn(async move { receiver.complete(&id, &peer_id).await });
    let event = next_event(&mut events).await;
    // Inspect immediately on delivery, without waiting for the completion caller.
    let persisted: TransferRecord = fx
        .store
        .get(&format!("task:{}", event.id))
        .unwrap()
        .unwrap();
    assert_eq!(persisted.state, TransferState::Completed);
    assert!(fx
        .store
        .history_meta(&event.id)
        .unwrap()
        .finished_at
        .is_some());
    let target = PathBuf::from(&event.target_dir).join("收件📦");
    assert_eq!(fs::read(target.join("一.txt")).unwrap(), b"first payload");
    assert_eq!(fs::read(target.join("二.txt")).unwrap(), b"second payload");
    assert_eq!(fs::metadata(target.join("空.txt")).unwrap().len(), 0);
    assert!(target.join("空目录").is_dir());
    assert_eq!(event.id, task.id);
    assert_eq!(event.name, "收件📦");
    assert_eq!(event.peer_name, fx.peer.device_name);
    assert_eq!(event.file_count, 3);
    assert_eq!(event.total_bytes, selection.manifest.total_bytes);
    assert_eq!(Some(&event.target_dir), persisted.target_dir.as_ref());
    assert_eq!(
        serde_json::to_value(next_event(&mut other_subscriber).await).unwrap(),
        serde_json::to_value(&event).unwrap()
    );
    assert_eq!(completion.await.unwrap().unwrap(), persisted);
    no_event(&mut events);
    no_event(&mut other_subscriber);
}

#[tokio::test]
async fn concurrent_completion_and_restart_replays_do_not_repeat_notifications() {
    let fx = Fixture::new();
    fs::write(fx.source.join("file.txt"), b"one completion").unwrap();
    let selection = fx.prepare();
    let mut events = fx.receiver.subscribe_completed();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let (first, duplicate) = tokio::join!(
        fx.receiver.complete(&task.id, &fx.peer.device_id),
        fx.receiver.complete(&task.id, &fx.peer.device_id)
    );
    let completed = first.unwrap();
    assert_eq!(duplicate.unwrap(), completed);
    assert_eq!(next_event(&mut events).await.id, task.id);
    no_event(&mut events);
    fx.store
        .clear_history(Some(std::slice::from_ref(&task.id)))
        .unwrap();
    no_event(&mut events);

    let restarted = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
    let mut restarted_events = restarted.subscribe_completed();
    no_event(&mut restarted_events);
    assert_eq!(
        restarted
            .create(selection.manifest, fx.peer.clone())
            .await
            .unwrap(),
        completed
    );
    assert_eq!(
        restarted
            .status(&task.id, &fx.peer.device_id)
            .await
            .unwrap(),
        completed
    );
    assert_eq!(
        restarted
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap(),
        completed
    );
    no_event(&mut restarted_events);
    no_event(&mut events);
    assert!(fx.store.history_meta(&task.id).unwrap().hidden);
}

#[tokio::test]
async fn incomplete_invalid_paused_and_cancelled_transfers_do_not_notify() {
    let fx = Fixture::new();
    fs::write(fx.source.join("file.txt"), b"unfinished payload").unwrap();
    let selection = fx.prepare();
    let mut events = fx.receiver.subscribe_completed();
    let task = fx.create(&selection).await;
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    let file = selection
        .manifest
        .entries
        .iter()
        .find(|entry| entry.kind == EntryKind::File)
        .unwrap();
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            &fx.peer.device_id,
            &file.id,
            0,
            Bytes::from(vec![0; file.size as usize])
        )
        .await
        .is_err());
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "pause")
        .await
        .unwrap();
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    no_event(&mut events);
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "resume")
        .await
        .unwrap();
    let cancelled = fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "cancel")
        .await
        .unwrap();
    assert_eq!(cancelled.state, TransferState::Cancelled);
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    no_event(&mut events);
}

#[tokio::test]
async fn whole_file_verification_failure_does_not_notify_or_publish_success() {
    let fx = Fixture::new();
    fs::write(fx.source.join("file.txt"), b"chunk hash is correct").unwrap();
    let mut selection = fx.prepare();
    let file = selection
        .manifest
        .entries
        .iter_mut()
        .find(|entry| entry.kind == EntryKind::File)
        .unwrap();
    file.sha256 = Some("0".repeat(64));
    let mut events = fx.receiver.subscribe_completed();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let error = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("整文件校验失败"));
    let saved: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
    assert_eq!(saved.state, TransferState::Paused);
    assert!(!PathBuf::from(task.target_dir.unwrap())
        .join("收件📦/file.txt")
        .exists());
    no_event(&mut events);
}

#[tokio::test]
async fn failed_completed_commit_does_not_notify_and_recovery_emits_once() {
    let fx = Fixture::new();
    fs::write(fx.source.join("file.txt"), b"published before final commit").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let mut events = fx.receiver.subscribe_completed();
    let connection = rusqlite::Connection::open(fx.store.root.join("filemaster.sqlite3")).unwrap();
    connection.execute_batch("CREATE TRIGGER reject_completed BEFORE UPDATE OF value ON kv WHEN NEW.key LIKE 'task:%' AND json_extract(NEW.value,'$.state')='completed' BEGIN SELECT RAISE(FAIL,'synthetic completed commit failure'); END;").unwrap();
    let error = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("synthetic completed commit failure"));
    let saved: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
    assert_eq!(saved.state, TransferState::Verifying);
    assert!(fx
        .store
        .history_meta(&task.id)
        .unwrap()
        .finished_at
        .is_none());
    no_event(&mut events);
    connection
        .execute_batch("DROP TRIGGER reject_completed;")
        .unwrap();
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    assert_eq!(next_event(&mut events).await.id, task.id);
    no_event(&mut events);
}

#[tokio::test]
async fn resuming_partial_transfer_after_restart_notifies_only_on_final_completion() {
    let fx = Fixture::new();
    fs::write(
        fx.source.join("large.bin"),
        vec![37; CHUNK_SIZE as usize + 11],
    )
    .unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    let mut old_events = fx.receiver.subscribe_completed();
    let file = selection
        .manifest
        .entries
        .iter()
        .find(|entry| entry.kind == EntryKind::File)
        .unwrap();
    upload_chunk(&fx.receiver, &selection, &fx.peer, file, 0).await;
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "pause")
        .await
        .unwrap();
    no_event(&mut old_events);
    let database = fx.store.root.clone();
    drop(fx.receiver);
    drop(fx.store);
    assert!(matches!(old_events.try_recv(), Err(TryRecvError::Closed)));

    let restarted = Receiver::new(Arc::new(Store::new(&database).unwrap()));
    let mut events = restarted.subscribe_completed();
    let partial = restarted
        .status(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(partial.completed_chunks.len(), 1);
    no_event(&mut events);
    restarted
        .control(&task.id, &fx.peer.device_id, "resume")
        .await
        .unwrap();
    upload_chunk(&restarted, &selection, &fx.peer, file, 1).await;
    no_event(&mut events);
    restarted
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.id, task.id);
    assert_eq!(event.total_bytes, CHUNK_SIZE + 11);
    assert_eq!(
        files::hash_file(&PathBuf::from(event.target_dir).join("收件📦/large.bin")).unwrap(),
        files::hash_file(&fx.source.join("large.bin")).unwrap()
    );
    no_event(&mut events);
}

#[tokio::test]
async fn zero_byte_batches_notify_once_with_accurate_file_counts() {
    for include_empty_file in [false, true] {
        let fx = Fixture::new();
        fs::create_dir(fx.source.join("空目录")).unwrap();
        if include_empty_file {
            fs::write(fx.source.join("空.txt"), []).unwrap();
        }
        let selection = fx.prepare();
        let mut events = fx.receiver.subscribe_completed();
        let task = fx.create(&selection).await;
        no_event(&mut events);
        fx.receiver
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap();
        let event = next_event(&mut events).await;
        assert_eq!(event.total_bytes, 0);
        assert_eq!(event.file_count, usize::from(include_empty_file));
        assert!(PathBuf::from(event.target_dir)
            .join("收件📦/空目录")
            .is_dir());
        no_event(&mut events);
    }
}

#[tokio::test]
async fn no_subscribers_or_late_subscription_does_not_fail_or_replay_completion() {
    let fx = Fixture::new();
    fs::write(fx.source.join("file.txt"), b"notifications are best effort").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let mut late = fx.receiver.subscribe_completed();
    no_event(&mut late);
    assert_eq!(
        fx.receiver
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap(),
        completed
    );
    no_event(&mut late);
}
