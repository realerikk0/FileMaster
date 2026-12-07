use bytes::Bytes;
use filemaster::{files, model::*, service::Service};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Fixture {
    dir: tempfile::TempDir,
    app: Arc<Service>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let app = Service::new(&dir.path().join("database")).unwrap();
        let mut settings = app.store.settings().unwrap();
        settings.download_dir = dir.path().join("received").to_string_lossy().into_owned();
        settings.public_ip_enabled = false;
        app.store.save_settings(&settings).unwrap();
        Self { dir, app }
    }

    fn selection(&self, name: &str) -> PreparedSelection {
        let path = self.dir.path().join(name);
        fs::write(&path, format!("history fixture: {name}")).unwrap();
        files::prepare(vec![path.to_string_lossy().into_owned()]).unwrap()
    }

    fn record(&self, name: &str, state: TransferState) -> TransferRecord {
        let selection = self.selection(name);
        TransferRecord {
            id: selection.manifest.id.clone(),
            direction: Direction::Send,
            state,
            manifest: selection.manifest,
            peer: peer(),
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
        }
    }

    fn visible_ids(&self) -> Vec<String> {
        self.app
            .snapshot()
            .unwrap()
            .tasks
            .into_iter()
            .map(|task| task.id)
            .collect()
    }
}

fn peer() -> PeerEndpoint {
    PeerEndpoint {
        address: "127.0.0.1:39871".into(),
        device_id: "history-peer".into(),
        fingerprint: "history-peer-fingerprint".into(),
        device_name: "History test peer".into(),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// Cross a real timestamp boundary so accidental replacement of finished_at is observable.
fn advance_past(timestamp: i64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while now() <= timestamp {
        assert!(Instant::now() < deadline, "system clock did not advance");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn clearing_survives_restart_and_preserves_files_records_and_cancel_outbox() {
    let fx = Fixture::new();
    let sent = fx.record("sent.txt", TransferState::Completed);
    let mut received = fx.record("received.txt", TransferState::Completed);
    received.direction = Direction::Receive;
    received.source_paths.clear();
    let destination = fx.dir.path().join("received").join(&received.id);
    fs::create_dir_all(&destination).unwrap();
    let destination_file = destination.join("received.txt");
    fs::write(&destination_file, b"received bytes must survive").unwrap();
    received.target_dir = Some(destination.to_string_lossy().into_owned());
    let cancelled = fx.record("cancelled.txt", TransferState::Cancelled);
    fx.app.store.put_task(&sent).unwrap();
    fx.app.store.put_task(&received).unwrap();
    fx.app.store.cancel_task(&cancelled).unwrap();
    let outbox: serde_json::Value = fx
        .app
        .store
        .get(&format!("cancel:{}", cancelled.id))
        .unwrap()
        .unwrap();
    let source_file = PathBuf::from(sent.source_paths.values().next().unwrap());
    let source_bytes = fs::read(&source_file).unwrap();

    assert_eq!(fx.app.clear_history(None).unwrap(), 3);
    assert!(fx.visible_ids().is_empty());
    let database = fx.app.store.root.clone();
    drop(fx.app);
    let restarted = Service::new(&database).unwrap();
    assert!(restarted.snapshot().unwrap().tasks.is_empty());
    for original in [&sent, &received, &cancelled] {
        let saved: TransferRecord = restarted
            .store
            .get(&format!("task:{}", original.id))
            .unwrap()
            .unwrap();
        assert_eq!(&saved, original, "task and immutable manifest must remain");
        assert!(restarted.store.history_meta(&original.id).unwrap().hidden);
        assert!(restarted.task_details(&original.id).is_err());
    }
    assert_eq!(
        restarted
            .store
            .get::<serde_json::Value>(&format!("cancel:{}", cancelled.id))
            .unwrap(),
        Some(outbox)
    );
    assert_eq!(fs::read(source_file).unwrap(), source_bytes);
    assert_eq!(
        fs::read(destination_file).unwrap(),
        b"received bytes must survive"
    );
    assert_eq!(restarted.clear_history(None).unwrap(), 0);
}

#[test]
fn selected_clear_rejects_every_active_state_without_partially_hiding_history() {
    let fx = Fixture::new();
    let mut completed = fx.record("completed.txt", TransferState::Completed);
    let mut active = fx.record("active.txt", TransferState::Preparing);
    // Put the valid task first in both request order and lexical database order.
    completed.id = "00000000-0000-4000-8000-000000000001".into();
    completed.manifest.id = completed.id.clone();
    active.id = "ffffffff-ffff-4fff-bfff-ffffffffffff".into();
    active.manifest.id = active.id.clone();
    fx.app.store.put_task(&completed).unwrap();
    for state in [
        TransferState::Preparing,
        TransferState::Queued,
        TransferState::Transferring,
        TransferState::Paused,
        TransferState::Waiting,
        TransferState::Verifying,
    ] {
        active.state = state;
        fx.app.store.put_task(&active).unwrap();
        let ids = [completed.id.clone(), active.id.clone()];
        assert!(fx.app.clear_history(Some(&ids)).is_err(), "{state:?}");
        assert!(!fx.app.store.history_meta(&completed.id).unwrap().hidden);
        assert!(!fx.app.store.history_meta(&active.id).unwrap().hidden);
        assert_eq!(fx.visible_ids().len(), 2);
    }
}

#[test]
fn unknown_id_aborts_the_entire_selected_clear() {
    let fx = Fixture::new();
    let mut completed = fx.record("completed.txt", TransferState::Completed);
    completed.id = "00000000-0000-4000-8000-000000000001".into();
    completed.manifest.id = completed.id.clone();
    fx.app.store.put_task(&completed).unwrap();
    let ids = [
        completed.id.clone(),
        "ffffffff-ffff-4fff-bfff-ffffffffffff".into(),
    ];
    assert!(fx.app.store.clear_history(Some(&ids)).is_err());
    assert!(!fx.app.store.history_meta(&completed.id).unwrap().hidden);
    assert_eq!(fx.visible_ids(), vec![completed.id]);
}

#[test]
fn clear_counts_only_newly_hidden_terminal_tasks_and_empty_selection_is_a_noop() {
    let fx = Fixture::new();
    let completed = fx.record("completed.txt", TransferState::Completed);
    let failed = fx.record("failed.txt", TransferState::Failed);
    let cancelled = fx.record("cancelled.txt", TransferState::Cancelled);
    let paused = fx.record("paused.txt", TransferState::Paused);
    for task in [&completed, &failed, &cancelled, &paused] {
        fx.app.store.put_task(task).unwrap();
    }
    assert_eq!(fx.app.clear_history(Some(&[])).unwrap(), 0);
    assert_eq!(fx.visible_ids().len(), 4);
    let repeated = [completed.id.clone(), completed.id.clone()];
    assert_eq!(fx.app.clear_history(Some(&repeated)).unwrap(), 1);
    assert_eq!(fx.app.clear_history(Some(&repeated)).unwrap(), 0);
    assert_eq!(fx.app.clear_history(None).unwrap(), 2);
    assert_eq!(fx.app.clear_history(None).unwrap(), 0);
    assert_eq!(fx.visible_ids(), vec![paused.id]);
}

#[test]
fn terminal_rewrites_preserve_finish_time_and_hidden_state() {
    let fx = Fixture::new();
    let before = now();
    let mut task = fx.record("timestamps.txt", TransferState::Transferring);
    fx.app.store.put_task(&task).unwrap();
    let active = fx.app.store.history_meta(&task.id).unwrap();
    assert!(active.updated_at >= before);
    assert!(active.finished_at.is_none());
    assert!(!active.hidden);
    task.state = TransferState::Completed;
    fx.app.store.put_task(&task).unwrap();
    let completed = fx.app.store.history_meta(&task.id).unwrap();
    let finished = completed.finished_at.unwrap();
    assert!((before..=now()).contains(&finished));
    assert!(completed.updated_at >= active.updated_at);
    fx.app
        .clear_history(Some(std::slice::from_ref(&task.id)))
        .unwrap();
    advance_past(finished);

    // A delayed acknowledgement or reconciliation write must not resurrect history.
    fx.app.store.put_task(&task).unwrap();
    let rewritten = fx.app.store.history_meta(&task.id).unwrap();
    assert_eq!(rewritten.finished_at, Some(finished));
    assert!(rewritten.hidden);
    assert!(rewritten.updated_at >= completed.updated_at);
    assert!(fx.visible_ids().is_empty());
}

#[test]
fn resuming_a_hidden_failure_clears_finish_time_and_restores_visibility() {
    let fx = Fixture::new();
    let mut task = fx.record("retry.txt", TransferState::Failed);
    task.error = Some("temporary disk failure".into());
    fx.app.store.put_task(&task).unwrap();
    let failed_at = fx
        .app
        .store
        .history_meta(&task.id)
        .unwrap()
        .finished_at
        .unwrap();
    fx.app
        .clear_history(Some(std::slice::from_ref(&task.id)))
        .unwrap();
    // A same-state failure update is still part of the original finished attempt.
    fx.app.store.put_task(&task).unwrap();
    assert!(fx.app.store.history_meta(&task.id).unwrap().hidden);
    advance_past(failed_at);
    task.state = TransferState::Transferring;
    task.error = None;
    fx.app.store.put_task(&task).unwrap();
    let resumed = fx.app.store.history_meta(&task.id).unwrap();
    assert!(!resumed.hidden);
    assert_eq!(resumed.finished_at, None);
    assert!(resumed.updated_at > failed_at);
    assert_eq!(fx.visible_ids(), vec![task.id.clone()]);
    assert!(fx.app.task_details(&task.id).is_ok());
    task.state = TransferState::Completed;
    fx.app.store.put_task(&task).unwrap();
    assert!(
        fx.app
            .store
            .history_meta(&task.id)
            .unwrap()
            .finished_at
            .unwrap()
            > failed_at
    );
}

#[test]
fn legacy_records_without_history_metadata_remain_visible_without_invented_finish_time() {
    let fx = Fixture::new();
    let task = fx.record("legacy.txt", TransferState::Completed);
    // Old databases stored the complete task as a plain kv value and had no metadata.
    fx.app
        .store
        .put(&format!("task:{}", task.id), &task)
        .unwrap();
    let database = fx.app.store.root.clone();
    drop(fx.app);
    let restarted = Service::new(&database).unwrap();
    let metadata = restarted.store.history_meta(&task.id).unwrap();
    assert!(!metadata.hidden);
    assert_eq!(metadata.finished_at, None);
    assert_eq!(metadata.updated_at, task.created_at);
    let snapshot = restarted.snapshot().unwrap();
    assert_eq!(snapshot.tasks.len(), 1);
    assert_eq!(snapshot.tasks[0].id, task.id);
    assert_eq!(snapshot.tasks[0].finished_at, None);
    let details = restarted.task_details(&task.id).unwrap();
    assert_eq!(details.finished_at, None);
    assert_eq!(details.updated_at, task.created_at);
    assert_eq!(
        restarted
            .clear_history(Some(std::slice::from_ref(&task.id)))
            .unwrap(),
        1
    );
    restarted.store.put_task(&task).unwrap();
    assert!(restarted.snapshot().unwrap().tasks.is_empty());
    let metadata = restarted.store.history_meta(&task.id).unwrap();
    assert!(metadata.hidden);
    assert_eq!(metadata.finished_at, None);
    assert_eq!(
        restarted
            .store
            .get::<TransferRecord>(&format!("task:{}", task.id))
            .unwrap(),
        Some(task)
    );
}

#[test]
fn details_reject_hidden_and_unknown_tasks_but_keep_other_history_accessible() {
    let fx = Fixture::new();
    let completed = fx.record("visible.txt", TransferState::Completed);
    let mut failed = fx.record("failed.txt", TransferState::Failed);
    failed.error = Some("接收磁盘空间不足".into());
    fx.app.store.put_task(&completed).unwrap();
    fx.app.store.put_task(&failed).unwrap();
    let detail = fx.app.task_details(&completed.id).unwrap();
    assert_eq!(detail.id, completed.id);
    assert_eq!(detail.direction, completed.direction);
    assert_eq!(detail.state, completed.state);
    assert_eq!(detail.peer_name, completed.peer.device_name);
    assert_eq!(detail.peer_address, completed.peer.address);
    assert_eq!(detail.created_at, completed.created_at);
    assert_eq!(detail.target_dir, completed.target_dir);
    assert_eq!(detail.total_bytes, completed.manifest.total_bytes);
    assert_eq!(detail.completed_bytes, completed.completed_bytes);
    let metadata = fx.app.store.history_meta(&completed.id).unwrap();
    assert_eq!(detail.updated_at, metadata.updated_at);
    assert_eq!(detail.finished_at, metadata.finished_at);
    assert_eq!(detail.entries.len(), completed.manifest.entries.len());
    for (entry, expected) in detail.entries.iter().zip(&completed.manifest.entries) {
        assert_eq!(entry.relative_path, expected.relative_path);
        assert_eq!(entry.kind, expected.kind);
        assert_eq!(entry.size, expected.size);
    }
    assert_eq!(fx.app.task_details(&failed.id).unwrap().error, failed.error);
    assert!(fx
        .app
        .task_details(&uuid::Uuid::new_v4().to_string())
        .is_err());
    fx.app
        .clear_history(Some(std::slice::from_ref(&completed.id)))
        .unwrap();
    assert!(fx.app.task_details(&completed.id).is_err());
    assert!(fx.app.task_details(&failed.id).is_ok());
    assert_eq!(fx.visible_ids(), vec![failed.id]);
}

#[tokio::test]
async fn completed_receiver_replay_after_clear_stays_hidden_and_does_not_recreate_files() {
    let fx = Fixture::new();
    let source = fx.dir.path().join("中文📦");
    fs::create_dir_all(source.join("空目录")).unwrap();
    fs::write(source.join("空文件.txt"), []).unwrap();
    fs::write(
        source.join("payload.txt"),
        b"completed receiver history replay",
    )
    .unwrap();
    let selection = files::prepare(vec![source.to_string_lossy().into_owned()]).unwrap();
    let peer = peer();
    let task = fx
        .app
        .receiver
        .create(selection.manifest.clone(), peer.clone())
        .await
        .unwrap();
    for entry in &selection.manifest.entries {
        for index in 0..entry.chunk_hashes.len() as u64 {
            let bytes = files::read_chunk(&selection, &entry.id, index).unwrap();
            fx.app
                .receiver
                .put_chunk(
                    &task.id,
                    &peer.device_id,
                    &entry.id,
                    index,
                    Bytes::from(bytes),
                )
                .await
                .unwrap();
        }
    }
    let completed = fx
        .app
        .receiver
        .complete(&task.id, &peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let finished_at = fx.app.store.history_meta(&task.id).unwrap().finished_at;
    assert!(finished_at.is_some());
    let target = Path::new(completed.target_dir.as_ref().unwrap()).join("中文📦");
    assert_eq!(
        files::hash_file(&target.join("payload.txt")).unwrap(),
        files::hash_file(&source.join("payload.txt")).unwrap()
    );
    fx.app
        .clear_history(Some(std::slice::from_ref(&task.id)))
        .unwrap();

    let database = fx.app.store.root.clone();
    drop(fx.app);
    let restarted = Service::new(&database).unwrap();
    assert_eq!(
        restarted
            .receiver
            .create(selection.manifest.clone(), peer.clone())
            .await
            .unwrap(),
        completed
    );
    assert_eq!(
        restarted
            .receiver
            .complete(&task.id, &peer.device_id)
            .await
            .unwrap(),
        completed
    );
    assert!(restarted.snapshot().unwrap().tasks.is_empty());
    assert!(restarted.task_details(&task.id).is_err());
    assert_eq!(
        restarted
            .store
            .list::<TransferRecord>("task:")
            .unwrap()
            .len(),
        1
    );
    let metadata = restarted.store.history_meta(&task.id).unwrap();
    assert!(metadata.hidden);
    assert_eq!(metadata.finished_at, finished_at);
    assert_eq!(
        fs::read(target.join("payload.txt")).unwrap(),
        b"completed receiver history replay"
    );
    assert_eq!(fs::metadata(target.join("空文件.txt")).unwrap().len(), 0);
    assert_eq!(fs::read_dir(target.join("空目录")).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(fx.dir.path().join("received"))
            .unwrap()
            .count(),
        1
    );
}
