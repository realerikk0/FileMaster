use bytes::Bytes;
use filemaster::{files, model::*, receiver::Receiver, storage::Store};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::TempDir;
use uuid::Uuid;

struct Fixture {
    _dir: TempDir,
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
        settings.download_dir = dir.path().join("received").to_string_lossy().into();
        store.save_settings(&settings).unwrap();
        let receiver = Receiver::new(store.clone());
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        Self {
            _dir: dir,
            store,
            receiver,
            source,
            peer: PeerEndpoint {
                device_id: "peer-one".into(),
                device_name: "Another Mac".into(),
                fingerprint: "1234".into(),
                address: "127.0.0.1:39871".into(),
            },
        }
    }

    fn prepare(&self) -> PreparedSelection {
        files::prepare(vec![self.source.to_string_lossy().into()]).unwrap()
    }
    async fn create(&self, selection: &PreparedSelection) -> TransferRecord {
        self.receiver
            .create(selection.manifest.clone(), self.peer.clone())
            .await
            .unwrap()
    }
    async fn upload(&self, selection: &PreparedSelection) {
        for entry in selection.manifest.entries.iter().rev() {
            for index in (0..entry.chunk_hashes.len() as u64).rev() {
                let bytes = files::read_chunk(selection, &entry.id, index).unwrap();
                self.receiver
                    .put_chunk(
                        &selection.manifest.id,
                        &self.peer.device_id,
                        &entry.id,
                        index,
                        Bytes::from(bytes),
                    )
                    .await
                    .unwrap();
            }
        }
    }
}

#[tokio::test]
async fn roundtrip_out_of_order_chunks_directories_and_empty_files() {
    let fx = Fixture::new();
    fs::create_dir(fx.source.join("空目录")).unwrap();
    fs::write(fx.source.join("空文件.txt"), []).unwrap();
    let payload: Vec<u8> = (0..(CHUNK_SIZE as usize + 73))
        .map(|i| (i % 251) as u8)
        .collect();
    fs::write(fx.source.join("中文🚀.bin"), &payload).unwrap();
    let selection = fx.prepare();
    let first = fx.create(&selection).await;
    assert_eq!(fx.create(&selection).await, first);
    fx.upload(&selection).await;
    let file = selection
        .manifest
        .entries
        .iter()
        .find(|entry| entry.size > 0)
        .unwrap();
    let bytes = files::read_chunk(&selection, &file.id, 0).unwrap();
    let duplicate = fx
        .receiver
        .put_chunk(&first.id, &fx.peer.device_id, &file.id, 0, bytes.into())
        .await
        .unwrap();
    assert_eq!(duplicate.completed_bytes, payload.len() as u64);
    assert_eq!(duplicate.completed_chunks.len(), 2);
    let completed = fx
        .receiver
        .complete(&first.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let root = Path::new(completed.target_dir.as_ref().unwrap());
    assert_eq!(fs::read(root.join("source/中文🚀.bin")).unwrap(), payload);
    assert!(root.join("source/空目录").is_dir());
    assert_eq!(
        fs::metadata(root.join("source/空文件.txt")).unwrap().len(),
        0
    );
    assert_eq!(
        fx.receiver
            .complete(&first.id, &fx.peer.device_id)
            .await
            .unwrap(),
        completed
    );
    let saved: Vec<TransferRecord> = fx.store.list("task:").unwrap();
    assert_eq!(saved, vec![completed]);
}

#[tokio::test]
async fn resume_after_reopening_database_and_repair_corrupt_chunk() {
    let fx = Fixture::new();
    fs::write(
        fx.source.join("data.bin"),
        vec![42; CHUNK_SIZE as usize + 12],
    )
    .unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let bytes = files::read_chunk(&selection, &entry.id, 0).unwrap();
    fx.receiver
        .put_chunk(&task.id, &fx.peer.device_id, &entry.id, 0, bytes.into())
        .await
        .unwrap();
    let reloaded = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
    let status = reloaded
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .unwrap();
    assert_eq!(status.completed_chunks.len(), 1);
    let partial = Path::new(task.target_dir.as_ref().unwrap())
        .join(files::PARTIALS_DIR)
        .join(format!("{}.part", entry.id));
    fs::write(partial, b"damaged").unwrap();
    let status = reloaded
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .unwrap();
    assert!(status.completed_chunks.is_empty());
    assert_eq!(status.completed_bytes, 0);
    fx.upload(&selection).await;
    assert_eq!(
        reloaded
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
}

#[tokio::test]
async fn published_before_database_commit_is_reconciled() {
    let fx = Fixture::new();
    fs::write(fx.source.join("crash.txt"), b"survives crash").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let root = Path::new(task.target_dir.as_ref().unwrap());
    let partial = root
        .join(files::PARTIALS_DIR)
        .join(format!("{}.part", entry.id));
    fs::rename(partial, root.join(&entry.relative_path)).unwrap();
    let restarted = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
    let status = restarted
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .unwrap();
    assert_eq!(status.published_files, vec![entry.id.clone()]);
    assert_eq!(
        restarted
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
}

#[tokio::test]
async fn owner_manifest_and_chunk_integrity_are_enforced() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data"), b"hello").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    assert!(fx.receiver.status(&task.id, "intruder").await.is_err());
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            "intruder",
            &entry.id,
            0,
            Bytes::from_static(b"hello")
        )
        .await
        .is_err());
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            &fx.peer.device_id,
            &entry.id,
            0,
            Bytes::from_static(b"wrong")
        )
        .await
        .is_err());
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            &fx.peer.device_id,
            &entry.id,
            1,
            Bytes::from_static(b"hello")
        )
        .await
        .is_err());
    let mut changed = selection.manifest.clone();
    changed.entries[0].relative_path = "new-name".into();
    assert!(fx.receiver.create(changed, fx.peer.clone()).await.is_err());
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    assert_eq!(
        fx.receiver
            .control(&task.id, &fx.peer.device_id, "repair")
            .await
            .unwrap()
            .completed_bytes,
        0
    );
}

#[tokio::test]
async fn pause_resume_cancel_preserves_published_files() {
    let fx = Fixture::new();
    fs::write(fx.source.join("a"), b"first").unwrap();
    fs::write(fx.source.join("b"), b"second").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "pause")
        .await
        .unwrap();
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            &fx.peer.device_id,
            &entry.id,
            0,
            files::read_chunk(&selection, &entry.id, 0).unwrap().into()
        )
        .await
        .is_err());
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "resume")
        .await
        .unwrap();
    fx.upload(&selection).await;
    let root = Path::new(task.target_dir.as_ref().unwrap());
    fs::rename(
        root.join(files::PARTIALS_DIR)
            .join(format!("{}.part", entry.id)),
        root.join(&entry.relative_path),
    )
    .unwrap();
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .unwrap();
    let cancelled = fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "cancel")
        .await
        .unwrap();
    assert_eq!(cancelled.state, TransferState::Cancelled);
    assert_eq!(
        fx.receiver
            .control(&task.id, &fx.peer.device_id, "cancel")
            .await
            .unwrap(),
        cancelled,
        "lost cancellation acknowledgements must be safe to retry"
    );
    assert!(root.join(&entry.relative_path).is_file());
    assert!(!root.join(files::PARTIALS_DIR).exists());
}

#[test]
fn source_edits_and_cross_platform_path_collisions_are_rejected() {
    let fx = Fixture::new();
    fs::write(fx.source.join("source.txt"), b"original").unwrap();
    let selection = fx.prepare();
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    fs::write(fx.source.join("source.txt"), b"modified").unwrap();
    assert!(files::verify_sources(&selection).is_err());
    assert!(files::read_chunk(&selection, &entry.id, 0).is_err());
    for path in [
        "../escape",
        "/absolute",
        "C:/root",
        "a\\b",
        "NUL.txt",
        "COM1.log",
        "LPT¹",
        "dot.",
        "space ",
        "one//two",
        ".filemaster-partials/foo",
    ] {
        assert!(
            files::validate_relative_path(path).is_err(),
            "unexpected valid {path}"
        );
    }
    let mut manifest = selection.manifest.clone();
    let mut conflicting = entry.clone();
    conflicting.id = Uuid::new_v4().to_string();
    conflicting.relative_path = conflicting.relative_path.to_uppercase();
    manifest.total_bytes += conflicting.size;
    manifest.entries.push(conflicting);
    assert!(files::validate_manifest(&manifest).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_rejected_and_cancellation_never_follows_them() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    fs::write(fx.source.join("payload"), b"safe").unwrap();
    let selection = fx.prepare();
    symlink(fx.source.join("payload"), fx.source.join("link")).unwrap();
    assert!(files::prepare(vec![fx.source.to_string_lossy().into()]).is_err());
    let task = fx.create(&selection).await;
    let outside = fx._dir.path().join("must-keep");
    fs::write(&outside, b"keep").unwrap();
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let root = Path::new(task.target_dir.as_ref().unwrap());
    symlink(
        &outside,
        root.join(files::PARTIALS_DIR)
            .join(format!("{}.part", entry.id)),
    )
    .unwrap();
    assert!(fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "cancel")
        .await
        .is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
    assert!(fx
        .receiver
        .put_chunk(
            &task.id,
            &fx.peer.device_id,
            &entry.id,
            0,
            Bytes::from_static(b"safe")
        )
        .await
        .is_err());
}

#[tokio::test]
async fn empty_directory_transfer_finishes_without_chunks() {
    let fx = Fixture::new();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    assert!(Path::new(completed.target_dir.as_ref().unwrap())
        .join("source")
        .is_dir());
}

#[tokio::test]
async fn interrupted_create_replays_setup_and_refuses_modified_publication() {
    let fx = Fixture::new();
    fs::write(fx.source.join("keep.txt"), b"original").unwrap();
    let selection = fx.prepare();
    let mut task = fx.create(&selection).await;
    let root = PathBuf::from(task.target_dir.as_ref().unwrap());
    task.state = TransferState::Preparing;
    fx.store.put_task(&task).unwrap();
    fs::remove_dir_all(&root).unwrap(); // simulate crash immediately after Preparing commit
    let ready = fx
        .receiver
        .create(selection.manifest.clone(), fx.peer.clone())
        .await
        .unwrap();
    assert_eq!(ready.state, TransferState::Transferring);
    assert!(root.join(files::PARTIALS_DIR).is_dir());
    fx.upload(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let target = root.join(&entry.relative_path);
    fs::write(&target, b"user-owned edit").unwrap();
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    assert_eq!(fs::read(target).unwrap(), b"user-owned edit");
}

#[tokio::test]
async fn overlong_partial_is_repaired_without_retransmission_or_touching_published_file() {
    use std::io::Write;

    let fx = Fixture::new();
    let original = vec![0x63; CHUNK_SIZE as usize + 31];
    fs::write(fx.source.join("a-resume.bin"), &original).unwrap();
    fs::write(fx.source.join("b-published.txt"), b"keep published content").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let root = Path::new(task.target_dir.as_ref().unwrap());
    let overlong = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.relative_path.ends_with("a-resume.bin"))
        .unwrap();
    let published = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.relative_path.ends_with("b-published.txt"))
        .unwrap();
    let partial = root
        .join(files::PARTIALS_DIR)
        .join(format!("{}.part", overlong.id));
    let mut corrupted = fs::OpenOptions::new().append(true).open(&partial).unwrap();
    corrupted
        .write_all(b"unexpected bytes after the valid last block")
        .unwrap();
    corrupted.sync_all().unwrap();
    drop(corrupted);
    assert!(fs::metadata(&partial).unwrap().len() > overlong.size);
    let published_path = root.join(&published.relative_path);
    fs::rename(
        root.join(files::PARTIALS_DIR)
            .join(format!("{}.part", published.id)),
        &published_path,
    )
    .unwrap();

    let restarted = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
    let status = restarted
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .unwrap();
    assert_eq!(
        status.completed_chunks.len(),
        3,
        "all original durable blocks remain acknowledged"
    );
    assert_eq!(status.completed_bytes, selection.manifest.total_bytes);
    assert_eq!(fs::metadata(&partial).unwrap().len(), overlong.size);
    assert_eq!(
        fs::read(&published_path).unwrap(),
        b"keep published content"
    );
    // No put_chunk calls after recovery: valid blocks must not need retransmit.
    assert_eq!(
        restarted
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
    assert_eq!(
        fs::read(root.join(&overlong.relative_path)).unwrap(),
        original
    );
    assert_eq!(fs::read(published_path).unwrap(), b"keep published content");
}

#[tokio::test]
async fn missing_manifest_directories_are_restored_on_resume_after_restart() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.source.join("empty/nested")).unwrap();
    fs::write(fx.source.join("data.txt"), b"received data").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    fx.receiver
        .control(&task.id, &fx.peer.device_id, "pause")
        .await
        .unwrap();
    let root = Path::new(task.target_dir.as_ref().unwrap());
    fs::remove_dir_all(root.join("source")).unwrap();

    let restarted = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
    let resumed = restarted
        .control(&task.id, &fx.peer.device_id, "resume")
        .await
        .unwrap();
    assert_eq!(resumed.state, TransferState::Transferring);
    assert!(root.join("source/empty/nested").is_dir());
    assert_eq!(
        restarted
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap()
            .state,
        TransferState::Completed
    );
    assert_eq!(
        fs::read(root.join("source/data.txt")).unwrap(),
        b"received data"
    );
}

#[tokio::test]
async fn directory_only_completion_restores_missing_tree_without_resume() {
    for interrupted_preparing in [false, true] {
        let fx = Fixture::new();
        fs::create_dir_all(fx.source.join("empty/nested")).unwrap();
        let selection = fx.prepare();
        let mut task = fx.create(&selection).await;
        let root = Path::new(task.target_dir.as_ref().unwrap());
        if interrupted_preparing {
            task.state = TransferState::Preparing;
            fx.store.put_task(&task).unwrap();
            fs::remove_dir_all(root).unwrap();
        } else {
            fs::remove_dir_all(root.join("source")).unwrap();
        }

        let restarted = Receiver::new(Arc::new(Store::new(&fx.store.root).unwrap()));
        let completed = restarted
            .complete(&task.id, &fx.peer.device_id)
            .await
            .unwrap();
        assert_eq!(completed.state, TransferState::Completed);
        assert!(root.join("source/empty/nested").is_dir());

        // A completion receipt is immutable; later user deletions are not undone.
        fs::remove_dir_all(root.join("source")).unwrap();
        assert_eq!(
            restarted
                .complete(&task.id, &fx.peer.device_id)
                .await
                .unwrap(),
            completed
        );
        assert_eq!(
            restarted
                .control(&task.id, &fx.peer.device_id, "repair")
                .await
                .unwrap(),
            completed
        );
        assert!(!root.join("source").exists());
    }
}

#[tokio::test]
async fn manifest_directories_replaced_with_files_are_rejected() {
    for action in ["repair", "resume", "complete"] {
        let fx = Fixture::new();
        fs::create_dir(fx.source.join("empty")).unwrap();
        let selection = fx.prepare();
        let task = fx.create(&selection).await;
        let replaced = Path::new(task.target_dir.as_ref().unwrap()).join("source/empty");
        fs::remove_dir(&replaced).unwrap();
        fs::write(&replaced, b"keep user file").unwrap();

        let result = match action {
            "repair" => {
                fx.receiver
                    .control(&task.id, &fx.peer.device_id, "repair")
                    .await
            }
            "resume" => {
                fx.receiver
                    .control(&task.id, &fx.peer.device_id, action)
                    .await
            }
            _ => fx.receiver.complete(&task.id, &fx.peer.device_id).await,
        };
        assert!(
            result.is_err(),
            "{action} accepted a file in place of a directory"
        );
        let saved: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
        assert_eq!(saved.state, TransferState::Paused);
        assert_eq!(fs::read(&replaced).unwrap(), b"keep user file");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn manifest_directory_symlinks_are_rejected_without_touching_their_targets() {
    use std::os::unix::fs::symlink;

    for action in ["repair", "resume", "complete"] {
        let fx = Fixture::new();
        fs::create_dir(fx.source.join("empty")).unwrap();
        let selection = fx.prepare();
        let task = fx.create(&selection).await;
        let replaced = Path::new(task.target_dir.as_ref().unwrap()).join("source/empty");
        let outside = fx._dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"outside data").unwrap();
        fs::remove_dir(&replaced).unwrap();
        symlink(&outside, &replaced).unwrap();

        let result = match action {
            "repair" => {
                fx.receiver
                    .control(&task.id, &fx.peer.device_id, "repair")
                    .await
            }
            "resume" => {
                fx.receiver
                    .control(&task.id, &fx.peer.device_id, action)
                    .await
            }
            _ => fx.receiver.complete(&task.id, &fx.peer.device_id).await,
        };
        assert!(result.is_err(), "{action} accepted a directory symlink");
        let saved: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
        assert_eq!(saved.state, TransferState::Paused);
        assert!(fs::symlink_metadata(&replaced)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"outside data");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn missing_root_cancellation_after_restart_preserves_receipts_and_can_clear_history() {
    for state in [
        TransferState::Preparing,
        TransferState::Queued,
        TransferState::Transferring,
        TransferState::Paused,
        TransferState::Waiting,
        TransferState::Verifying,
    ] {
        let fx = Fixture::new();
        fs::write(fx.source.join("published.txt"), b"published").unwrap();
        fs::write(fx.source.join("partial.txt"), b"unfinished").unwrap();
        let selection = fx.prepare();
        let task = fx.create(&selection).await;
        fx.upload(&selection).await;
        let published = selection
            .manifest
            .entries
            .iter()
            .find(|entry| entry.relative_path.ends_with("published.txt"))
            .unwrap();
        let root = Path::new(task.target_dir.as_ref().unwrap());
        fs::rename(
            root.join(files::PARTIALS_DIR)
                .join(format!("{}.part", published.id)),
            root.join(&published.relative_path),
        )
        .unwrap();
        let mut saved = fx
            .receiver
            .control(&task.id, &fx.peer.device_id, "repair")
            .await
            .unwrap();
        saved.state = state;
        saved.error = Some("previous disk error".into());
        fx.store.put_task(&saved).unwrap();
        fs::remove_dir_all(root).unwrap();

        let reopened = Arc::new(Store::new(&fx.store.root).unwrap());
        let restarted = Receiver::new(reopened.clone());
        let cancelled = restarted
            .control(&task.id, &fx.peer.device_id, "cancel")
            .await
            .unwrap();
        assert_eq!(cancelled.state, TransferState::Cancelled, "from {state:?}");
        assert_eq!(cancelled.error, None);
        assert_eq!(cancelled.published_files, vec![published.id.clone()]);
        assert_eq!(
            cancelled.completed_chunks,
            vec![ChunkRef {
                file_id: published.id.clone(),
                index: 0
            }]
        );
        assert_eq!(cancelled.completed_bytes, published.size);
        assert!(!root.exists());
        assert!(reopened
            .history_meta(&task.id)
            .unwrap()
            .finished_at
            .is_some());
        assert_eq!(
            reopened
                .clear_history(Some(std::slice::from_ref(&task.id)))
                .unwrap(),
            1
        );
        assert!(reopened.visible_tasks().unwrap().is_empty());
        assert_eq!(
            restarted
                .control(&task.id, &fx.peer.device_id, "cancel")
                .await
                .unwrap(),
            cancelled
        );
        assert!(reopened.history_meta(&task.id).unwrap().hidden);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_rejects_root_links_and_missing_roots_below_linked_ancestors() {
    use std::os::unix::fs::symlink;

    for state in [TransferState::Preparing, TransferState::Paused] {
        for replace_parent in [false, true] {
            let fx = Fixture::new();
            let selection = fx.prepare();
            let mut task = fx.create(&selection).await;
            task.state = state;
            fx.store.put_task(&task).unwrap();
            let root = Path::new(task.target_dir.as_ref().unwrap());
            let outside = fx._dir.path().join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("keep.txt"), b"outside data").unwrap();
            fs::remove_dir_all(root).unwrap();
            if replace_parent {
                let parent = root.parent().unwrap();
                fs::remove_dir(parent).unwrap();
                symlink(&outside, parent).unwrap();
            } else {
                symlink(&outside, root).unwrap();
            }

            assert!(fx
                .receiver
                .control(&task.id, &fx.peer.device_id, "cancel")
                .await
                .is_err());
            let saved: TransferRecord =
                fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
            assert_eq!(saved.state, state);
            assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"outside data");
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_does_not_hide_permission_errors() {
    use std::os::unix::fs::PermissionsExt;

    for deny_root_metadata in [false, true] {
        let fx = Fixture::new();
        fs::write(fx.source.join("data.txt"), b"unfinished data").unwrap();
        let selection = fx.prepare();
        let task = fx.create(&selection).await;
        fx.upload(&selection).await;
        let root = Path::new(task.target_dir.as_ref().unwrap());
        let partials = root.join(files::PARTIALS_DIR);
        let (locked, probe) = if deny_root_metadata {
            (root.parent().unwrap(), root)
        } else {
            (root, partials.as_path())
        };
        let original_permissions = fs::metadata(locked).unwrap().permissions();
        fs::set_permissions(locked, fs::Permissions::from_mode(0o000)).unwrap();
        let permission_denied = fs::symlink_metadata(probe)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
        if !permission_denied {
            // Root/privileged test runners can bypass Unix mode bits.
            fs::set_permissions(locked, original_permissions).unwrap();
            continue;
        }
        let result = fx
            .receiver
            .control(&task.id, &fx.peer.device_id, "cancel")
            .await;
        fs::set_permissions(locked, original_permissions).unwrap();

        assert!(result.is_err());
        let saved: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
        assert_eq!(saved.state, TransferState::Transferring);
        assert_eq!(saved.completed_bytes, selection.manifest.total_bytes);
        assert_eq!(fs::read_dir(&partials).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn status_does_not_repair_truncate_publish_or_change_database() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data"), b"original").unwrap();
    let selection = fx.prepare();
    let task = fx.create(&selection).await;
    fx.upload(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let partial = Path::new(task.target_dir.as_ref().unwrap())
        .join(files::PARTIALS_DIR)
        .join(format!("{}.part", entry.id));
    fs::write(&partial, b"corruption with extra bytes").unwrap();
    let before: TransferRecord = fx.store.get(&format!("task:{}", task.id)).unwrap().unwrap();
    let read = fx
        .receiver
        .status(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(read, before);
    assert_eq!(fs::read(&partial).unwrap(), b"corruption with extra bytes");
    assert_eq!(
        fx.store
            .get::<TransferRecord>(&format!("task:{}", task.id))
            .unwrap()
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn strict_resume_rejects_corruption_without_rewriting_checkpoint() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data"), b"original").unwrap();
    let selection = fx.prepare();
    let task = fx
        .receiver
        .create_with_options(
            selection.manifest.clone(),
            fx.peer.clone(),
            TransferOptions {
                strict_resume: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fx.upload(&selection).await;
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let partial = Path::new(task.target_dir.as_ref().unwrap())
        .join(files::PARTIALS_DIR)
        .join(format!("{}.part", entry.id));
    fs::write(&partial, b"damaged checkpoint and extra").unwrap();
    assert!(fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "resume")
        .await
        .unwrap_err()
        .to_string()
        .contains("hash_mismatch"));
    let read = fx
        .receiver
        .status(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(read.completed_chunks.len(), 1);
    assert_eq!(read.state, TransferState::Paused);
    assert_eq!(fs::read(partial).unwrap(), b"damaged checkpoint and extra");
    assert!(fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "repair")
        .await
        .is_err());
}

#[tokio::test]
async fn receipt_reopens_destinations_and_survives_completed_cancel() {
    let fx = Fixture::new();
    fs::write(fx.source.join("中文 文件.txt"), b"verified bytes").unwrap();
    fs::write(fx.source.join("empty"), b"").unwrap();
    let selection = fx.prepare();
    let task = fx
        .receiver
        .create_with_options(
            selection.manifest.clone(),
            fx.peer.clone(),
            TransferOptions {
                strict_resume: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fx.upload(&selection).await;
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    let receipt = completed.remote_receipt.as_ref().unwrap();
    assert!(receipt.all_verified);
    assert_eq!(receipt.manifest_digest, selection.manifest.digest());
    assert_eq!(receipt.files.len(), 2);
    for file in &receipt.files {
        let (bytes, hash, _) = files::hash_file(Path::new(&file.absolute_path)).unwrap();
        assert_eq!(file.bytes, bytes);
        assert_eq!(file.source_sha256, hash);
        assert_eq!(file.destination_sha256, hash);
    }
    assert_eq!(
        fx.receiver
            .control(&task.id, &fx.peer.device_id, "cancel")
            .await
            .unwrap(),
        completed
    );
}

#[tokio::test]
async fn destination_policies_return_actual_renamed_path_and_guard_replace() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data.txt"), b"new contents").unwrap();
    let selection = fx.prepare();
    let base = PathBuf::from(fx.store.settings().unwrap().download_dir);
    fs::create_dir_all(base.join("source")).unwrap();
    let base = base.canonicalize().unwrap();
    fs::write(base.join("source/data.txt"), b"old contents").unwrap();
    let options = TransferOptions {
        target_directory: Some(base.to_string_lossy().into()),
        conflict_policy: ConflictPolicy::Error,
        strict_resume: true,
        ..Default::default()
    };
    assert!(fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .is_err());
    let selection = fx.prepare();
    let options = TransferOptions {
        target_directory: Some(base.to_string_lossy().into()),
        conflict_policy: ConflictPolicy::Rename,
        strict_resume: true,
        ..Default::default()
    };
    let task = fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .unwrap();
    fx.upload(&selection).await;
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(
        fs::read(base.join("source/data.txt")).unwrap(),
        b"old contents"
    );
    let renamed = base.join("source").join("data (1).txt");
    assert_eq!(fs::read(&renamed).unwrap(), b"new contents");
    let receipt = completed.remote_receipt.unwrap();
    assert_eq!(
        Path::new(&receipt.files[0].absolute_path),
        renamed.as_path()
    );

    let selection = fx.prepare();
    let (_, previous_hash, _) = files::hash_file(&base.join("source/data.txt")).unwrap();
    let options = TransferOptions {
        target_directory: Some(base.to_string_lossy().into()),
        conflict_policy: ConflictPolicy::Replace,
        strict_resume: true,
        expected_previous_hashes: [("source/data.txt".into(), previous_hash)].into(),
    };
    assert!(fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("permission_denied"));
    fx.receiver
        .authorize_target_root(&fx.peer.device_id, &base, true)
        .unwrap();
    let task = fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .unwrap();
    fx.upload(&selection).await;
    fs::write(base.join("source/data.txt"), b"concurrent user change").unwrap();
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .is_err());
    assert_eq!(
        fs::read(base.join("source/data.txt")).unwrap(),
        b"concurrent user change"
    );
}

#[tokio::test]
async fn authorized_destination_survives_an_unavailable_default_through_completion() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data.txt"), b"new contents").unwrap();
    let selection = fx.prepare();
    let unavailable = PathBuf::from(fx.store.settings().unwrap().download_dir);
    fs::write(&unavailable, b"unrelated file").unwrap();
    let target = fx._dir.path().join("authorized");
    fs::create_dir(&target).unwrap();
    let target = target.canonicalize().unwrap();
    let options = TransferOptions {
        target_directory: Some(target.to_string_lossy().into_owned()),
        strict_resume: true,
        ..Default::default()
    };
    assert!(fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options.clone())
        .await
        .unwrap_err()
        .to_string()
        .contains("permission_denied"));
    assert!(!target.join(files::PARTIALS_DIR).exists());

    fx.receiver
        .authorize_target_root(&fx.peer.device_id, &target, false)
        .unwrap();
    let task = fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .unwrap();
    fx.upload(&selection).await;
    for action in ["pause", "resume"] {
        fx.receiver
            .control(&task.id, &fx.peer.device_id, action)
            .await
            .unwrap();
    }
    let receipt = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(receipt.state, TransferState::Completed);
    assert_eq!(
        fx.receiver
            .verified_directory(&task.id, &fx.peer.device_id)
            .unwrap(),
        target
    );
    assert_eq!(
        fs::read(target.join("source/data.txt")).unwrap(),
        b"new contents"
    );
    assert_eq!(fs::read(unavailable).unwrap(), b"unrelated file");
}

#[tokio::test]
async fn authorized_replace_keeps_recoverable_old_file_and_verified_receipt() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data.txt"), b"new contents").unwrap();
    let selection = fx.prepare();
    let base = PathBuf::from(fx.store.settings().unwrap().download_dir);
    fs::create_dir_all(base.join("source")).unwrap();
    let base = base.canonicalize().unwrap();
    fs::write(base.join("source/data.txt"), b"old contents").unwrap();
    let (_, hash, _) = files::hash_file(&base.join("source/data.txt")).unwrap();
    fx.receiver
        .authorize_target_root(&fx.peer.device_id, &base, true)
        .unwrap();
    let options = TransferOptions {
        target_directory: Some(base.to_string_lossy().into()),
        conflict_policy: ConflictPolicy::Replace,
        strict_resume: true,
        expected_previous_hashes: [("source/data.txt".into(), hash)].into(),
    };
    let task = fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .unwrap();
    fx.upload(&selection).await;
    let completed = fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    let backup = base
        .join(files::PARTIALS_DIR)
        .join(&task.id)
        .join(format!("{}.previous", entry.id));
    assert_eq!(fs::read(backup).unwrap(), b"old contents");
    assert_eq!(
        fs::read(base.join("source/data.txt")).unwrap(),
        b"new contents"
    );
    assert!(completed.remote_receipt.unwrap().all_verified);
}

#[tokio::test]
async fn strict_cancel_retains_partial_and_destination_grant_can_be_revoked() {
    let fx = Fixture::new();
    fs::write(fx.source.join("data"), b"original").unwrap();
    let selection = fx.prepare();
    let outside = fx._dir.path().join("authorized");
    fs::create_dir(&outside).unwrap();
    let outside = outside.canonicalize().unwrap();
    let options = TransferOptions {
        target_directory: Some(outside.to_string_lossy().into()),
        strict_resume: true,
        ..Default::default()
    };
    assert!(fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options.clone())
        .await
        .is_err());
    fx.receiver
        .authorize_target_root(&fx.peer.device_id, &outside, false)
        .unwrap();
    let task = fx
        .receiver
        .create_with_options(selection.manifest.clone(), fx.peer.clone(), options)
        .await
        .unwrap();
    fx.upload(&selection).await;
    fx.receiver
        .revoke_target_root(&fx.peer.device_id, outside.to_str().unwrap())
        .unwrap();
    assert!(fx
        .receiver
        .complete(&task.id, &fx.peer.device_id)
        .await
        .unwrap_err()
        .to_string()
        .contains("permission_denied"));
    let cancelled = fx
        .receiver
        .control(&task.id, &fx.peer.device_id, "cancel")
        .await
        .unwrap();
    assert_eq!(cancelled.state, TransferState::Cancelled);
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::File)
        .unwrap();
    assert_eq!(
        fs::read(
            outside
                .join(files::PARTIALS_DIR)
                .join(&task.id)
                .join(format!("{}.part", entry.id))
        )
        .unwrap(),
        b"original"
    );
}
