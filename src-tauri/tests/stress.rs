//! Opt-in acceptance checks. These write 10 GiB and 10,000 files to a temporary
//! directory on the selected volume. Run the release test binary under a native
//! memory profiler; Cargo compilation must not be included in reported peak RSS.
use bytes::Bytes;
use filemaster::{files, model::*, receiver::Receiver, storage::Store};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

fn setup(root: &Path) -> (Arc<Store>, Receiver, PeerEndpoint) {
    let store = Arc::new(Store::new(&root.join("database")).unwrap());
    let mut settings = store.settings().unwrap();
    settings.download_dir = root.join("received").to_string_lossy().into();
    store.save_settings(&settings).unwrap();
    let receiver = Receiver::new(store.clone());
    let peer = PeerEndpoint {
        device_id: "stress-peer".into(),
        device_name: "Acceptance runner".into(),
        fingerprint: "stress-local".into(),
        address: "127.0.0.1:39871".into(),
    };
    (store, receiver, peer)
}

fn workspace_temp() -> tempfile::TempDir {
    let base = std::env::var_os("FILEMASTER_STRESS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
    fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("filemaster-stress-")
        .tempdir_in(base)
        .unwrap()
}

#[tokio::test]
#[ignore = "writes 10 GiB; opt-in acceptance check"]
async fn ten_gib_real_io_and_durable_resume() {
    const SIZE: u64 = 10 * 1024 * 1024 * 1024;
    let started = Instant::now();
    let temp = workspace_temp();
    assert!(fs2::available_space(temp.path()).unwrap() > SIZE + 1024 * 1024 * 1024);
    let path = temp.path().join("ten-gib.bin");
    let mut source = File::create(&path).unwrap();
    source.set_len(SIZE).unwrap();
    source.write_all(b"FileMaster first").unwrap();
    source.seek(SeekFrom::Start(SIZE - 16)).unwrap();
    source.write_all(b"FileMaster final").unwrap();
    source.sync_all().unwrap();
    drop(source);
    // Sparse only describes fixture creation; prepare/read_chunk/put_chunk/final
    // hash below process every byte, including all zero-filled source ranges.
    let prepared = files::prepare(vec![path.to_string_lossy().into()]).unwrap();
    assert_eq!(prepared.manifest.total_bytes, SIZE);
    println!(
        "STRESS large prepare_seconds={:.3}",
        started.elapsed().as_secs_f64()
    );
    let (store, receiver, peer) = setup(temp.path());
    let task = receiver
        .create(prepared.manifest.clone(), peer.clone())
        .await
        .unwrap();
    let entry = &prepared.manifest.entries[0];
    assert_eq!(entry.chunk_hashes.len(), 1280);
    let mut transmitted = 0u64;
    for index in 0..3 {
        let bytes = files::read_chunk(&prepared, &entry.id, index).unwrap();
        transmitted += bytes.len() as u64;
        receiver
            .put_chunk(&task.id, &peer.device_id, &entry.id, index, bytes.into())
            .await
            .unwrap();
    }
    drop(receiver);
    let database = store.root.clone();
    drop(store);
    let receiver = Receiver::new(Arc::new(Store::new(&database).unwrap()));
    let durable = receiver.status(&task.id, &peer.device_id).await.unwrap();
    assert_eq!(durable.completed_chunks.len(), 3);
    let acknowledged: HashSet<_> = durable.completed_chunks.iter().map(|c| c.index).collect();
    let transfer_started = Instant::now();
    for index in 0..entry.chunk_hashes.len() as u64 {
        if acknowledged.contains(&index) {
            continue;
        }
        let bytes = files::read_chunk(&prepared, &entry.id, index).unwrap();
        transmitted += bytes.len() as u64;
        receiver
            .put_chunk(
                &task.id,
                &peer.device_id,
                &entry.id,
                index,
                Bytes::from(bytes),
            )
            .await
            .unwrap();
        if (index + 1) % 128 == 0 {
            println!(
                "STRESS large transferred_gib={} transfer_seconds={:.3}",
                (index + 1) / 128,
                transfer_started.elapsed().as_secs_f64()
            );
        }
    }
    assert_eq!(
        transmitted, SIZE,
        "durably acknowledged chunks must not be sent twice"
    );
    let completed = receiver.complete(&task.id, &peer.device_id).await.unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    let received = Path::new(completed.target_dir.as_ref().unwrap()).join(&entry.relative_path);
    let (size, hash, _) = files::hash_file(&received).unwrap();
    assert_eq!(size, SIZE);
    assert_eq!(Some(&hash), entry.sha256.as_ref());
    println!("STRESS large bytes={SIZE} chunks=1280 resumed_missing_chunks=1277 transmitted_bytes={transmitted} sha256={hash} total_seconds={:.3}", started.elapsed().as_secs_f64());
}

#[tokio::test]
#[ignore = "creates and verifies 10,000 files; opt-in acceptance check"]
async fn ten_thousand_small_files() {
    let started = Instant::now();
    let temp = workspace_temp();
    let source = temp.path().join("small-files");
    fs::create_dir(&source).unwrap();
    for index in 0..10_000 {
        let folder = source.join(format!("group-{:03}", index / 100));
        fs::create_dir_all(&folder).unwrap();
        let mut contents = vec![(index % 251) as u8; 1024];
        contents[..8].copy_from_slice(&(index as u64).to_le_bytes());
        fs::write(folder.join(format!("file-{index:05}.bin")), contents).unwrap();
    }
    let prepared = files::prepare(vec![source.to_string_lossy().into()]).unwrap();
    assert_eq!(prepared.manifest.total_bytes, 10_240_000);
    assert_eq!(
        prepared
            .manifest
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .count(),
        10_000
    );
    println!(
        "STRESS small prepare_seconds={:.3}",
        started.elapsed().as_secs_f64()
    );
    let (_, receiver, peer) = setup(temp.path());
    let task = receiver
        .create(prepared.manifest.clone(), peer.clone())
        .await
        .unwrap();
    let transfer_started = Instant::now();
    for (index, entry) in prepared
        .manifest
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
        .enumerate()
    {
        let bytes = files::read_chunk(&prepared, &entry.id, 0).unwrap();
        receiver
            .put_chunk(&task.id, &peer.device_id, &entry.id, 0, bytes.into())
            .await
            .unwrap();
        if (index + 1) % 1000 == 0 {
            println!(
                "STRESS small transferred_files={} transfer_seconds={:.3}",
                index + 1,
                transfer_started.elapsed().as_secs_f64()
            );
        }
    }
    let completed = receiver.complete(&task.id, &peer.device_id).await.unwrap();
    assert_eq!(completed.state, TransferState::Completed);
    assert_eq!(completed.published_files.len(), 10_000);
    let target = Path::new(completed.target_dir.as_ref().unwrap());
    for entry in prepared
        .manifest
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
    {
        let (size, hash, _) = files::hash_file(&target.join(&entry.relative_path)).unwrap();
        assert_eq!(size, 1024);
        assert_eq!(Some(&hash), entry.sha256.as_ref());
    }
    println!(
        "STRESS small files=10000 bytes=10240000 all_sha256_verified=true total_seconds={:.3}",
        started.elapsed().as_secs_f64()
    );
}
