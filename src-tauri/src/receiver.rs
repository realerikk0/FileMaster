use crate::{
    files::{self, PARTIALS_DIR},
    model::*,
    storage::Store,
};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, Mutex as AsyncMutex, Semaphore};

#[derive(Clone, Debug, Serialize)]
pub struct ReceiveCompleted {
    pub id: String,
    pub name: String,
    pub peer_name: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub target_dir: String,
}

#[derive(Clone)]
pub struct Receiver {
    store: Arc<Store>,
    locks: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
    slots: Arc<Semaphore>,
    completed: broadcast::Sender<ReceiveCompleted>,
    // Disk workers outlive an abandoned HTTP future. Retain the admission
    // lease on every worker clone until its actual writes have completed.
    authorization: Option<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
}

impl Receiver {
    pub fn new(store: Arc<Store>) -> Self {
        let (completed, _) = broadcast::channel(128);
        Self {
            store,
            locks: Arc::new(Mutex::new(HashMap::new())),
            slots: Arc::new(Semaphore::new(4)),
            completed,
            authorization: None,
        }
    }

    pub fn authorized(&self, guard: Arc<tokio::sync::OwnedRwLockReadGuard<()>>) -> Self {
        let mut receiver = self.clone();
        receiver.authorization = Some(guard);
        receiver
    }

    /// Subscribe to new, durably completed batches. Existing history is not replayed.
    pub fn subscribe_completed(&self) -> broadcast::Receiver<ReceiveCompleted> {
        self.completed.subscribe()
    }

    fn lock(&self, id: &str) -> Result<Arc<AsyncMutex<()>>> {
        files::valid_id(id)?;
        let mut locks = self
            .locks
            .lock()
            .map_err(|_| anyhow::anyhow!("任务锁异常"))?;
        // Only running/waiting operations own locks. Reap expired entries on
        // every lookup so even requests for nonexistent UUIDs cannot grow the
        // registry beyond the number of concurrent operations.
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(id.to_owned(), Arc::downgrade(&lock));
        Ok(lock)
    }

    async fn run<F>(&self, id: &str, work: F) -> Result<TransferRecord>
    where
        F: FnOnce(Self) -> Result<TransferRecord> + Send + 'static,
    {
        let lock = self.lock(id)?;
        let guard = lock.lock_owned().await;
        let receiver = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _authorization = receiver.authorization.clone();
            work(receiver)
        })
        .await?
    }

    pub async fn create(
        &self,
        manifest: TransferManifest,
        peer: PeerEndpoint,
    ) -> Result<TransferRecord> {
        self.create_with_options(manifest, peer, TransferOptions::default())
            .await
    }

    pub async fn status(&self, id: &str, peer_id: &str) -> Result<TransferRecord> {
        let (owned_id, peer_id) = (id.to_owned(), peer_id.to_owned());
        self.run(id, move |this| {
            let mut task = this.load(&owned_id, &peer_id)?;
            task.remote_partial_directory = actual_partial_directory(&task)?;
            Ok(task)
        })
        .await
    }

    pub async fn create_with_options(
        &self,
        manifest: TransferManifest,
        peer: PeerEndpoint,
        options: TransferOptions,
    ) -> Result<TransferRecord> {
        let id = manifest.id.clone();
        self.run(&id, move |this| {
            this.create_sync(manifest, peer, options, |path| fs2::available_space(path))
        })
        .await
    }

    /// Local approval only. This is never exposed as a remotely callable route.
    pub fn authorize_target_root(
        &self,
        peer_id: &str,
        root: &Path,
        allow_replace: bool,
    ) -> Result<()> {
        ensure_directory(root)?;
        let root = root.canonicalize()?;
        let mut grants: BTreeMap<String, bool> = self
            .store
            .get(&format!("transfer-roots:{peer_id}"))?
            .unwrap_or_default();
        grants.insert(root.to_string_lossy().into_owned(), allow_replace);
        self.store
            .put(&format!("transfer-roots:{peer_id}"), &grants)
    }

    pub fn target_root_grants(&self, peer_id: &str) -> Result<BTreeMap<String, bool>> {
        Ok(self
            .store
            .get(&format!("transfer-roots:{peer_id}"))?
            .unwrap_or_default())
    }

    pub fn revoke_target_root(&self, peer_id: &str, root: &str) -> Result<()> {
        let mut grants = self.target_root_grants(peer_id)?;
        grants.remove(root);
        self.store
            .put(&format!("transfer-roots:{peer_id}"), &grants)
    }

    fn check_destination_authorization(&self, task: &TransferRecord) -> Result<()> {
        if task.options.target_directory.is_none() {
            return Ok(());
        }
        let root = task_root(task)?;
        ensure_directory(&root)?;
        let grants = self.target_root_grants(&task.peer.device_id)?;
        ensure!(
            destination_authorized(&self.store, &root, &grants)?,
            "permission_denied: destination grant revoked"
        );
        ensure!(
            task.options.conflict_policy != ConflictPolicy::Replace
                || grants
                    .iter()
                    .any(|(grant, replace)| *replace && root.starts_with(grant)),
            "permission_denied: replacement grant revoked"
        );
        Ok(())
    }

    /// Resolve a remote "open containing folder" action from a receipt, never
    /// from an arbitrary client-provided path or command line.
    pub fn verified_directory(&self, transfer_id: &str, peer_id: &str) -> Result<PathBuf> {
        verified_directory(&self.store, transfer_id, peer_id)
    }

    pub async fn put_chunk(
        &self,
        id: &str,
        peer_id: &str,
        file_id: &str,
        index: u64,
        bytes: Bytes,
    ) -> Result<TransferRecord> {
        ensure!(bytes.len() <= CHUNK_SIZE as usize, "分块超过大小限制");
        let _slot = self.slots.acquire().await?;
        let (owned_id, peer_id, file_id) = (id.to_owned(), peer_id.to_owned(), file_id.to_owned());
        self.run(id, move |this| {
            this.put_sync(&owned_id, &peer_id, &file_id, index, &bytes)
        })
        .await
    }

    pub async fn complete(&self, id: &str, peer_id: &str) -> Result<TransferRecord> {
        let (owned_id, peer_id) = (id.to_owned(), peer_id.to_owned());
        self.run(id, move |this| this.complete_sync(&owned_id, &peer_id))
            .await
    }

    pub async fn control(&self, id: &str, peer_id: &str, action: &str) -> Result<TransferRecord> {
        let (owned_id, peer_id, action) = (id.to_owned(), peer_id.to_owned(), action.to_owned());
        self.run(id, move |this| {
            let mut task = this.load(&owned_id, &peer_id)?;
            if matches!(action.as_str(), "cancel" | "resume" | "repair")
                && matches!(
                    task.state,
                    TransferState::Completed | TransferState::Cancelled
                )
            {
                // A lost cancellation acknowledgement is safe to retry too.
                return Ok(task);
            }
            ensure!(
                !matches!(
                    task.state,
                    TransferState::Completed | TransferState::Cancelled
                ),
                "任务已结束"
            );
            match action.as_str() {
                "pause" => task.state = TransferState::Paused,
                "repair" if !task.options.strict_resume => {
                    this.reconcile(&mut task)?;
                }
                "resume" => {
                    this.check_destination_authorization(&task)?;
                    if task.state == TransferState::Preparing {
                        return this.initialize(task);
                    }
                    if task.options.strict_resume {
                        this.verify_checkpoint(&mut task)?;
                    } else {
                        this.reconcile(&mut task)?;
                    }
                    task.state = TransferState::Transferring;
                    task.error = None;
                }
                "cancel" if task.options.strict_resume => {
                    // Preserve partials and replacement backups. Cancellation
                    // is a stop request, not authorization to delete evidence.
                    task.state = TransferState::Cancelled;
                    task.error = None;
                    task.remote_partial_directory = actual_partial_directory(&task)?;
                }
                "cancel" => {
                    let root = task_root(&task)?;
                    let root_missing = symlink_metadata_if_present(&root)?.is_none();
                    if root_missing {
                        // A removed task directory has no partials to clean, but
                        // NotFound through a replaced ancestor is not a safe path.
                        ensure_existing_ancestors(&root)?;
                    } else {
                        ensure_directory(&root)?;
                        let partials = partials_directory(&task)?;
                        if symlink_metadata_if_present(&partials)?.is_some() {
                            ensure_directory(&partials)?;
                            // Remove only known regular partials; never recurse through untrusted paths.
                            for entry in &task.manifest.entries {
                                let path = partial_path(&task, &entry.id)?;
                                if let Some(metadata) = symlink_metadata_if_present(&path)? {
                                    ensure!(
                                        !files::is_link(&metadata) && metadata.is_file(),
                                        "临时文件被替换，拒绝清理链接"
                                    );
                                    files::guarded::Parent::open(&path)?.remove(false)?;
                                }
                            }
                            if fs::read_dir(&partials)?.next().is_none() {
                                files::guarded::Parent::open(&partials)?.remove(true)?;
                            }
                        }
                    }
                    task.completed_chunks
                        .retain(|chunk| task.published_files.contains(&chunk.file_id));
                    recount(&mut task);
                    task.state = TransferState::Cancelled;
                    task.error = None;
                }
                _ => anyhow::bail!("未知任务操作"),
            }
            this.save(&task)?;
            Ok(task)
        })
        .await
    }

    fn load(&self, id: &str, peer_id: &str) -> Result<TransferRecord> {
        let task: TransferRecord = self
            .store
            .get(&format!("task:{id}"))?
            .ok_or(MissingTransfer)?;
        ensure!(
            task.direction == Direction::Receive && task.peer.device_id == peer_id,
            "任务不属于当前设备"
        );
        Ok(task)
    }

    fn save(&self, task: &TransferRecord) -> Result<()> {
        self.store.put_task(task)
    }

    fn create_sync(
        &self,
        manifest: TransferManifest,
        peer: PeerEndpoint,
        options: TransferOptions,
        available_space: impl FnOnce(&Path) -> std::io::Result<u64>,
    ) -> Result<TransferRecord> {
        files::validate_manifest(&manifest)?;
        if let Some(existing) = self
            .store
            .get::<TransferRecord>(&format!("task:{}", manifest.id))?
        {
            ensure!(
                existing.direction == Direction::Receive
                    && existing.peer.device_id == peer.device_id
                    && existing.peer.fingerprint == peer.fingerprint
                    && existing.manifest == manifest
                    && existing.options == options,
                "任务 ID 与已有传输冲突"
            );
            if existing.state == TransferState::Preparing {
                return self.initialize(existing);
            }
            return Ok(existing);
        }
        let root = if let Some(requested) = &options.target_directory {
            let requested = PathBuf::from(requested);
            ensure!(
                requested.is_absolute(),
                "invalid_argument: targetDirectory must be absolute"
            );
            ensure_directory(&requested)?;
            let resolved = requested.canonicalize()?;
            let grants = self.target_root_grants(&peer.device_id)?;
            let replace_allowed = grants
                .iter()
                .any(|(root, replace)| resolved.starts_with(root) && *replace);
            ensure!(
                destination_authorized(&self.store, &resolved, &grants)?,
                "permission_denied: destination is outside authorized roots"
            );
            ensure!(
                options.conflict_policy != ConflictPolicy::Replace || replace_allowed,
                "permission_denied: replace needs explicit local approval"
            );
            resolved
        } else {
            ensure!(
                options.conflict_policy != ConflictPolicy::Replace,
                "invalid_argument: replace requires an explicit destination"
            );
            // Keep the user-selected default base, then validate its managed descendants.
            let default = self.store.settings()?.download_dir;
            fs::create_dir_all(&default).context("无法创建接收目录")?;
            let base = Path::new(&default).canonicalize()?;
            base.join(&manifest.id)
        };
        #[cfg(windows)]
        for entry in &manifest.entries {
            use std::os::windows::ffi::OsStrExt;
            ensure!(
                root.join(&entry.relative_path)
                    .as_os_str()
                    .encode_wide()
                    .count()
                    <= 240,
                "目标完整路径超过 Windows 长度限制: {}",
                entry.relative_path
            );
        }
        ensure!(
            options.target_directory.is_some()
                || (!root.exists() && fs::symlink_metadata(&root).is_err()),
            "目标任务目录已存在，请检查残留数据"
        );
        let task = TransferRecord {
            id: manifest.id.clone(),
            direction: Direction::Receive,
            state: TransferState::Preparing,
            manifest,
            peer,
            source_paths: BTreeMap::new(),
            target_dir: Some(root.to_string_lossy().into_owned()),
            options,
            target_paths: Default::default(),
            remote_receipt: None,
            remote_partial_directory: None,
            completed_chunks: vec![],
            published_files: vec![],
            completed_bytes: 0,
            created_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64,
            error: None,
        };
        // A new staging directory inherits the filesystem of its nearest existing parent.
        let partials = partials_directory(&task)?;
        let mut capacity_dir = partials.as_path();
        while symlink_metadata_if_present(capacity_dir)?.is_none() {
            capacity_dir = capacity_dir.parent().context("接收目录无效")?;
        }
        ensure_directory(capacity_dir)?;
        ensure!(
            available_space(capacity_dir)? >= task.manifest.total_bytes,
            "目标磁盘空间不足"
        );
        // Persist ownership BEFORE any task directory mutation. Replaying create
        // can resume setup even if the process dies before the first response.
        self.save(&task)?;
        self.initialize(task)
    }

    fn initialize(&self, mut task: TransferRecord) -> Result<TransferRecord> {
        let root = task_root(&task)?;
        ensure_directory(root.parent().context("接收目录无效")?)?;
        let setup = (|| -> Result<()> {
            match files::guarded::Parent::open(&root)?.create_directory() {
                Ok(()) => sync_directory(root.parent().context("接收目录无效")?)?,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error.into()),
            }
            ensure_directory(&root)?;
            let partials = partials_directory(&task)?;
            if task.options.target_directory.is_some() {
                let parent = root.join(PARTIALS_DIR);
                if !parent.exists() {
                    files::guarded::Parent::open(&parent)?.create_directory()?;
                }
                ensure_directory(&parent)?;
            }
            match files::guarded::Parent::open(&partials)?.create_directory() {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error.into()),
            }
            ensure_directory(&partials)?;
            for entry in &task.manifest.entries {
                if entry.kind == EntryKind::Directory {
                    safe_target(&root, &entry.relative_path, true)?;
                }
            }
            let mut reserved: HashSet<String> = task
                .manifest
                .entries
                .iter()
                .map(|entry| {
                    root.join(&entry.relative_path)
                        .to_string_lossy()
                        .to_lowercase()
                })
                .collect();
            reserved.extend(task.target_paths.values().map(|path| path.to_lowercase()));
            for entry in &task.manifest.entries {
                if entry.kind != EntryKind::File || task.target_paths.contains_key(&entry.id) {
                    continue;
                }
                let original = safe_target(&root, &entry.relative_path, false)?;
                let target =
                    choose_target(&original, &entry.relative_path, &task.options, &reserved)?;
                reserved.insert(target.to_string_lossy().to_lowercase());
                task.target_paths
                    .insert(entry.id.clone(), target.to_string_lossy().into_owned());
            }
            // Account for final receipts/checkpoints on every replay, including
            // setup attempts that failed after persisting a partial target plan.
            let mut projected = serde_json::to_vec(&task)?.len() as u64;
            for entry in &task.manifest.entries {
                if entry.kind == EntryKind::File {
                    let path = task
                        .target_paths
                        .get(&entry.id)
                        .context("target plan missing")?;
                    projected = projected.saturating_add(
                        1024 + 2 * serde_json::to_vec(path)?.len() as u64
                            + 2 * serde_json::to_vec(&entry.relative_path)?.len() as u64
                            + 96 * entry.chunk_hashes.len() as u64,
                    );
                }
            }
            ensure!(projected <= 60 * 1024 * 1024, "invalid_argument: receipt/checkpoint result would exceed 64 MiB; split this directory batch");
            self.save(&task)?;
            // A durable empty probe checks actual write access before accepting the manifest.
            let probe = partials.join("probe");
            files::open_regular(&probe, true, !probe.exists())?.sync_all()?;
            files::guarded::Parent::open(&probe)?.remove(false)?;
            sync_directory(&root)?;
            Ok(())
        })();
        if let Err(error) = setup {
            task.error = Some(error.to_string());
            self.save(&task)?;
            return Err(error);
        }
        task.state = TransferState::Transferring;
        task.error = None;
        self.save(&task)?;
        Ok(task)
    }

    fn put_sync(
        &self,
        id: &str,
        peer_id: &str,
        file_id: &str,
        index: u64,
        bytes: &[u8],
    ) -> Result<TransferRecord> {
        let mut task = self.load(id, peer_id)?;
        self.check_destination_authorization(&task)?;
        ensure!(
            !matches!(
                task.state,
                TransferState::Preparing
                    | TransferState::Paused
                    | TransferState::Cancelled
                    | TransferState::Completed
            ),
            "当前任务状态不允许写入"
        );
        let entry = task
            .manifest
            .entries
            .iter()
            .find(|entry| entry.id == file_id)
            .context("文件 ID 不存在")?
            .clone();
        ensure!(
            bytes.len() == files::chunk_length(&entry, index)?,
            "分块字节数不符"
        );
        ensure!(
            hex::encode(Sha256::digest(bytes)) == entry.chunk_hashes[index as usize],
            "分块 SHA-256 校验失败"
        );
        let root = task_root(&task)?;
        if task.published_files.contains(&entry.id) {
            return Ok(task);
        }
        let partial = partial_path(&task, file_id)?;
        let result = (|| -> Result<()> {
            ensure_directory(&root)?;
            ensure_directory(&partials_directory(&task)?)?;
            let mut file = files::open_regular(&partial, true, !partial.exists())?;
            file.seek(SeekFrom::Start(index * CHUNK_SIZE))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            sync_directory(&partials_directory(&task)?)?;
            Ok(())
        })();
        if let Err(error) = result {
            task.state = TransferState::Paused;
            task.error = Some(error.to_string());
            self.save(&task)?;
            return Err(error);
        }
        if !task
            .completed_chunks
            .iter()
            .any(|chunk| chunk.file_id == file_id && chunk.index == index)
        {
            task.completed_chunks.push(ChunkRef {
                file_id: file_id.to_owned(),
                index,
            });
        }
        task.state = TransferState::Transferring;
        task.error = None;
        task.remote_partial_directory = actual_partial_directory(&task)?;
        recount(&mut task);
        self.save(&task)?;
        Ok(task)
    }

    /// Validate exactly the persisted checkpoint. Unlike legacy repair, this
    /// never truncates a partial, drops a bad chunk or silently starts over.
    fn verify_checkpoint(&self, task: &mut TransferRecord) -> Result<()> {
        let checked = (|| -> Result<Vec<String>> {
            ensure_directory(&task_root(task)?)?;
            ensure_directory(&partials_directory(task)?)?;
            let mut published = task.published_files.clone();
            for entry in &task.manifest.entries {
                if entry.kind == EntryKind::Directory {
                    ensure_directory(&task_root(task)?.join(&entry.relative_path))?;
                    continue;
                }
                let target = target_path(task, entry)?;
                let partial = partial_path(task, &entry.id)?;
                let was_published = published.contains(&entry.id);
                if was_published
                    || (symlink_metadata_if_present(&partial)?.is_none() && target.exists())
                {
                    let (size, hash, _) = files::hash_file_guarded(&target)?;
                    if size == entry.size && Some(&hash) == entry.sha256.as_ref() {
                        if !was_published {
                            published.push(entry.id.clone());
                        }
                        continue;
                    }
                    ensure!(
                        !was_published,
                        "hash_mismatch: published file changed: {}",
                        entry.relative_path
                    );
                    // An authorized replacement's old destination may still exist.
                    ensure!(
                        task.options.conflict_policy == ConflictPolicy::Replace,
                        "path_conflict: destination changed"
                    );
                }
                let checkpoints: Vec<_> = task
                    .completed_chunks
                    .iter()
                    .filter(|chunk| chunk.file_id == entry.id)
                    .collect();
                if checkpoints.is_empty() {
                    if let Some(metadata) = symlink_metadata_if_present(&partial)? {
                        ensure!(
                            metadata.is_file()
                                && !files::is_link(&metadata)
                                && metadata.len() <= entry.size,
                            "hash_mismatch: invalid partial"
                        );
                    }
                    continue;
                }
                let mut file = files::open_regular(&partial, false, false)
                    .context("hash_mismatch: checkpoint file missing")?;
                ensure!(
                    file.metadata()?.len() <= entry.size,
                    "hash_mismatch: checkpoint has extra bytes"
                );
                let mut seen = HashSet::new();
                for chunk in checkpoints {
                    ensure!(
                        seen.insert(chunk.index),
                        "hash_mismatch: duplicate checkpoint"
                    );
                    let mut bytes = vec![0u8; files::chunk_length(entry, chunk.index)?];
                    file.seek(SeekFrom::Start(chunk.index * CHUNK_SIZE))?;
                    file.read_exact(&mut bytes)
                        .context("hash_mismatch: checkpoint truncated")?;
                    ensure!(
                        hex::encode(Sha256::digest(&bytes))
                            == entry.chunk_hashes[chunk.index as usize],
                        "hash_mismatch: checkpoint changed: {}",
                        entry.relative_path
                    );
                }
            }
            Ok(published)
        })();
        match checked {
            Ok(published) => {
                task.published_files = published;
                self.save(task)
            }
            Err(error) => {
                task.state = TransferState::Paused;
                task.error = Some(error.to_string());
                self.save(task)?;
                Err(error)
            }
        }
    }

    fn reconcile(&self, task: &mut TransferRecord) -> Result<()> {
        if let Err(error) = self.reconcile_checked(task) {
            task.state = TransferState::Paused;
            task.error = Some(error.to_string());
            self.save(task)?;
            return Err(error);
        }
        Ok(())
    }

    fn reconcile_checked(&self, task: &mut TransferRecord) -> Result<()> {
        if matches!(
            task.state,
            TransferState::Preparing | TransferState::Completed | TransferState::Cancelled
        ) {
            return Ok(());
        }
        let root = task_root(task)?;
        ensure_directory(&root)?;
        let mut chunks = Vec::new();
        let mut published = Vec::new();
        for entry in &task.manifest.entries {
            if entry.kind == EntryKind::Directory {
                safe_target(&root, &entry.relative_path, true)?;
                continue;
            }
            let target = target_path(&task, &entry)?;
            if fs::symlink_metadata(&target).is_ok() {
                let (size, hash, _) = files::hash_file_guarded(&target)?;
                ensure!(
                    size == entry.size && Some(&hash) == entry.sha256.as_ref(),
                    "已发布文件被修改，拒绝覆盖: {}",
                    entry.relative_path
                );
                let partial = partial_path(&task, &entry.id)?;
                if fs::symlink_metadata(&partial).is_ok() {
                    ensure_directory(&partials_directory(&task)?)?;
                    let metadata = fs::symlink_metadata(&partial)?;
                    ensure!(
                        metadata.is_file() && !files::is_link(&metadata),
                        "临时文件被替换，拒绝清理链接"
                    );
                    files::guarded::Parent::open(&partial)?.remove(false)?;
                    sync_directory(&partials_directory(&task)?)?;
                }
                published.push(entry.id.clone());
                chunks.extend((0..entry.chunk_hashes.len() as u64).map(|index| ChunkRef {
                    file_id: entry.id.clone(),
                    index,
                }));
                continue;
            }
            let partials = partials_directory(&task)?;
            ensure_directory(&partials)?;
            let partial = partial_path(&task, &entry.id)?;
            if fs::symlink_metadata(&partial).is_err() {
                continue;
            }
            let mut file = files::open_regular(&partial, true, false)?;
            if file.metadata()?.len() > entry.size {
                // Only task-owned partials reach here: an existing published
                // target was checked above, and link/path checks precede open.
                // Extra bytes outside the manifest cannot be repaired by block
                // retransmission, so durably remove them before revalidating.
                file.set_len(entry.size)?;
                file.sync_all()?;
            }
            let mut seen = HashSet::new();
            for chunk in task
                .completed_chunks
                .iter()
                .filter(|chunk| chunk.file_id == entry.id)
            {
                if !seen.insert(chunk.index) {
                    continue;
                }
                let Ok(length) = files::chunk_length(entry, chunk.index) else {
                    continue;
                };
                let mut buffer = vec![0u8; length];
                file.seek(SeekFrom::Start(chunk.index * CHUNK_SIZE))?;
                if file.read_exact(&mut buffer).is_ok()
                    && hex::encode(Sha256::digest(&buffer))
                        == entry.chunk_hashes[chunk.index as usize]
                {
                    chunks.push(chunk.clone());
                }
            }
        }
        task.completed_chunks = chunks;
        task.published_files = published;
        recount(task);
        self.save(task)
    }

    fn complete_sync(&self, id: &str, peer_id: &str) -> Result<TransferRecord> {
        let mut task = self.load(id, peer_id)?;
        if task.state == TransferState::Completed {
            return Ok(task);
        }
        self.check_destination_authorization(&task)?;
        ensure!(
            !matches!(task.state, TransferState::Cancelled | TransferState::Paused),
            "任务已取消或暂停"
        );
        if task.state == TransferState::Preparing {
            task = self.initialize(task)?;
        }
        if task.options.strict_resume {
            self.verify_checkpoint(&mut task)?;
        } else {
            self.reconcile(&mut task)?;
        }
        let count: usize = task
            .manifest
            .entries
            .iter()
            .map(|entry| entry.chunk_hashes.len())
            .sum();
        ensure!(
            task.completed_chunks.len() == count,
            "仍有缺失或损坏的分块，请继续传输"
        );
        task.state = TransferState::Verifying;
        self.save(&task)?;
        let root = task_root(&task)?;
        let result = (|| -> Result<()> {
            for entry in task.manifest.entries.clone() {
                if entry.kind == EntryKind::Directory || task.published_files.contains(&entry.id) {
                    continue;
                }
                ensure_directory(&partials_directory(&task)?)?;
                let partial = partial_path(&task, &entry.id)?;
                if entry.size == 0 && !partial.exists() {
                    files::open_regular(&partial, true, true)?.sync_all()?;
                }
                let (size, hash, _) = files::hash_file_guarded(&partial)?;
                ensure!(
                    size == entry.size && Some(&hash) == entry.sha256.as_ref(),
                    "整文件校验失败: {}",
                    entry.relative_path
                );
                let target = target_path(&task, &entry)?;
                publish_with_policy(
                    &partial,
                    &target,
                    &entry.relative_path,
                    &task.options,
                    &partials_directory(&task)?,
                    &entry.id,
                )?;
                sync_directory(target.parent().context("目标目录无效")?)?;
                sync_directory(&partials_directory(&task)?)?;
                task.published_files.push(entry.id.clone());
                self.save(&task)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            task.state = TransferState::Paused;
            task.error = Some(error.to_string());
            self.save(&task)?;
            return Err(error);
        }
        // Reopen the published destinations after all write handles are closed.
        // A durable receipt is only issued for bytes read from the final paths.
        match verify_published(&task) {
            Ok(receipt) => task.remote_receipt = Some(receipt),
            Err(error) => {
                task.state = TransferState::Paused;
                task.error = Some(error.to_string());
                self.save(&task)?;
                return Err(error);
            }
        }
        task.remote_partial_directory = actual_partial_directory(&task)?;
        task.state = TransferState::Completed;
        task.completed_bytes = task.manifest.total_bytes;
        task.error = None;
        self.save(&task)?;
        // Publish only after every file and the final task state are durable.
        // A missing or lagging UI subscriber must never fail the transfer.
        let _ = self.completed.send(ReceiveCompleted {
            id: task.id.clone(),
            name: task
                .manifest
                .entries
                .first()
                .map(|entry| entry.relative_path.clone())
                .unwrap_or_else(|| "文件传输".into()),
            peer_name: task.peer.device_name.clone(),
            file_count: task
                .manifest
                .entries
                .iter()
                .filter(|entry| entry.kind == EntryKind::File)
                .count(),
            total_bytes: task.manifest.total_bytes,
            target_dir: root.to_string_lossy().into_owned(),
        });
        Ok(task)
    }
}

/// Validate the receipt and the current path grant for an explicit folder-open
/// action. Callers launch only the platform file manager, with this path as one
/// argument; no client-supplied command line is accepted.
pub(crate) fn verified_directory(
    store: &Store,
    transfer_id: &str,
    peer_id: &str,
) -> Result<PathBuf> {
    files::valid_id(transfer_id)?;
    let task: TransferRecord = store
        .get(&format!("task:{transfer_id}"))?
        .ok_or(MissingTransfer)?;
    ensure!(
        task.direction == Direction::Receive && task.peer.device_id == peer_id,
        "permission_denied: transfer belongs to another device"
    );
    ensure!(
        task.state == TransferState::Completed,
        "invalid_argument: transfer is not complete"
    );
    let receipt = task
        .remote_receipt
        .as_ref()
        .context("unsupported: no receiver verification receipt")?;
    ensure!(
        receipt.all_verified
            && receipt.transfer_id == task.id
            && receipt.manifest_digest == task.manifest.digest(),
        "result_unknown: receipt does not match transfer"
    );
    let path = task_root(&task)?;
    ensure!(
        receipt.target_directory == path.to_string_lossy(),
        "result_unknown: receipt directory differs"
    );
    if task.options.target_directory.is_some() {
        let grants: BTreeMap<String, bool> = store
            .get(&format!("transfer-roots:{peer_id}"))?
            .unwrap_or_default();
        ensure!(
            destination_authorized(store, &path, &grants)?,
            "permission_denied: destination grant revoked"
        );
    }
    files::guarded::open_directory_chain(&path)?;
    Ok(path)
}

fn destination_authorized(
    store: &Store,
    path: &Path,
    grants: &BTreeMap<String, bool>,
) -> Result<bool> {
    if grants.keys().any(|grant| path.starts_with(grant)) {
        return Ok(true);
    }
    let settings = store.settings()?;
    Ok(Path::new(&settings.download_dir)
        .canonicalize()
        .is_ok_and(|base| path.starts_with(base)))
}

fn task_root(task: &TransferRecord) -> Result<PathBuf> {
    Ok(PathBuf::from(
        task.target_dir.as_deref().context("接收目录丢失")?,
    ))
}

fn choose_target(
    original: &Path,
    relative: &str,
    options: &TransferOptions,
    reserved: &HashSet<String>,
) -> Result<PathBuf> {
    if symlink_metadata_if_present(original)?.is_none() {
        return Ok(original.to_path_buf());
    }
    match options.conflict_policy {
        ConflictPolicy::Error => anyhow::bail!("path_conflict: target already exists: {relative}"),
        ConflictPolicy::Rename => {
            let parent = original.parent().context("target parent missing")?;
            let stem = original
                .file_stem()
                .and_then(|s| s.to_str())
                .context("invalid filename")?;
            let extension = original
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| format!(".{s}"))
                .unwrap_or_default();
            for index in 1..=10_000 {
                let name = format!("{stem} ({index}){extension}");
                files::validate_relative_path(&name)?;
                let candidate = parent.join(name);
                if !reserved.contains(&candidate.to_string_lossy().to_lowercase())
                    && symlink_metadata_if_present(&candidate)?.is_none()
                {
                    return Ok(candidate);
                }
            }
            anyhow::bail!("path_conflict: no unused name available")
        }
        ConflictPolicy::Replace => {
            let expected = options
                .expected_previous_hashes
                .get(relative)
                .context("invalid_argument: expected previous hash required for replace")?;
            let (_, hash, _) = files::hash_file_guarded(original)?;
            ensure!(
                &hash == expected,
                "hash_mismatch: existing file changed: {relative}"
            );
            Ok(original.to_path_buf())
        }
    }
}

fn publish_with_policy(
    source: &Path,
    target: &Path,
    relative: &str,
    options: &TransferOptions,
    partials: &Path,
    file_id: &str,
) -> Result<()> {
    ensure_directory(target.parent().context("target parent missing")?)?;
    if options.conflict_policy != ConflictPolicy::Replace {
        return publish_noclobber(source, target)
            .context("path_conflict: cannot publish without overwriting");
    }
    if symlink_metadata_if_present(target)?.is_none() {
        if let Some(expected) = options.expected_previous_hashes.get(relative) {
            let backup = partials.join(format!("{file_id}.previous"));
            let (_, hash, _) = files::hash_file_guarded(&backup)
                .context("hash_mismatch: expected existing destination disappeared")?;
            ensure!(
                &hash == expected,
                "hash_mismatch: replacement recovery backup changed"
            );
        }
        return publish_noclobber(source, target)
            .context("path_conflict: cannot publish replacement recovery");
    }
    let expected = options
        .expected_previous_hashes
        .get(relative)
        .context("invalid_argument: expected previous hash missing")?;
    let previous_handle = files::open_regular(target, false, false)?;
    let previous_modified = previous_handle.metadata()?.modified().ok();
    let (_, current_hash, _) = files::hash_file_guarded(target)?;
    let current_handle = files::open_regular(target, false, false)?;
    ensure!(
        files::guarded::same_file(&previous_handle, &current_handle)?,
        "hash_mismatch: destination identity changed before replacement"
    );
    drop(current_handle);
    ensure!(
        &current_hash == expected,
        "hash_mismatch: destination changed before replacement"
    );
    let backup = partials.join(format!("{file_id}.previous"));
    // Claim the exact current name with no-clobber rename, then inspect what was
    // actually moved. A concurrent replacement is never silently discarded.
    publish_noclobber(target, &backup)
        .context("path_conflict: previous-file backup exists; manual recovery required")?;
    sync_directory(target.parent().context("target parent missing")?)?;
    sync_directory(partials)?;
    let verified = (|| -> Result<bool> {
        let backup_handle = files::open_regular(&backup, false, false)?;
        ensure!(
            files::guarded::same_file(&previous_handle, &backup_handle)?
                && backup_handle.metadata()?.modified().ok() == previous_modified,
            "hash_mismatch: destination identity changed during replacement"
        );
        let (_, hash, _) = files::hash_file_guarded(&backup)?;
        Ok(hash == *expected)
    })();
    if !matches!(verified, Ok(true)) {
        let restored = publish_noclobber(&backup, target).is_ok();
        anyhow::bail!(
            "hash_mismatch: destination changed during replacement; restored={restored}; backup={}",
            backup.display()
        );
    }
    if let Err(error) = publish_noclobber(source, target) {
        let restored = publish_noclobber(&backup, target).is_ok();
        anyhow::bail!(
            "path_conflict: replacement stopped: {error}; restored={restored}; backup={}",
            backup.display()
        );
    }
    // Retain the old file in the task's private partials directory for recovery.
    Ok(())
}

fn verify_published(task: &TransferRecord) -> Result<RemoteReceipt> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let mut receipts = Vec::new();
    for entry in &task.manifest.entries {
        if entry.kind != EntryKind::File {
            continue;
        }
        ensure!(
            task.published_files.contains(&entry.id),
            "result_unknown: file publication not recorded"
        );
        let path = target_path(task, entry)?;
        let (bytes, destination_sha256, _) = files::hash_file_guarded(&path)?;
        let source_sha256 = entry.sha256.clone().context("manifest hash missing")?;
        ensure!(
            bytes == entry.size && destination_sha256 == source_sha256,
            "hash_mismatch: published destination differs: {}",
            entry.relative_path
        );
        receipts.push(FileReceipt {
            file_id: entry.id.clone(),
            relative_path: entry.relative_path.clone(),
            absolute_path: path.to_string_lossy().into_owned(),
            bytes,
            source_sha256,
            destination_sha256,
            hashes_match: true,
            verified_at: now,
        });
    }
    Ok(RemoteReceipt {
        transfer_id: task.id.clone(),
        manifest_digest: task.manifest.digest(),
        target_directory: task_root(task)?.to_string_lossy().into_owned(),
        files: receipts,
        total_bytes: task.manifest.total_bytes,
        verified_at: now,
        all_verified: true,
    })
}

fn actual_partial_directory(task: &TransferRecord) -> Result<Option<String>> {
    let partials = partials_directory(task)?;
    if symlink_metadata_if_present(&partials)?.is_none() {
        return Ok(None);
    }
    ensure_directory(&partials)?;
    Ok(if files::guarded::directory_has_entries(&partials)? {
        Some(partials.to_string_lossy().into_owned())
    } else {
        None
    })
}

fn partials_directory(task: &TransferRecord) -> Result<PathBuf> {
    let partials = task_root(task)?.join(PARTIALS_DIR);
    Ok(if task.options.target_directory.is_some() {
        partials.join(&task.id)
    } else {
        partials
    })
}

fn partial_path(task: &TransferRecord, file_id: &str) -> Result<PathBuf> {
    Ok(partials_directory(task)?.join(format!("{file_id}.part")))
}

fn target_path(task: &TransferRecord, entry: &Entry) -> Result<PathBuf> {
    let root = task_root(task)?;
    let target = task
        .target_paths
        .get(&entry.id)
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(&entry.relative_path));
    ensure!(
        target.starts_with(&root),
        "permission_denied: target escaped task root"
    );
    ensure_directory(target.parent().context("target parent missing")?)?;
    Ok(target)
}

fn ensure_directory(path: &Path) -> Result<()> {
    // Walk the entire absolute chain so replacing a parent with a link cannot redirect operations.
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)
            .with_context(|| format!("接收目录不可用: {}", ancestor.display()))?;
        ensure!(
            metadata.is_dir() && !files::is_link(&metadata),
            "拒绝非目录或链接路径: {}",
            ancestor.display()
        );
    }
    Ok(())
}

fn symlink_metadata_if_present(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("接收路径不可用: {}", path.display())),
    }
}

fn ensure_existing_ancestors(path: &Path) -> Result<()> {
    for ancestor in path.ancestors().skip(1) {
        if symlink_metadata_if_present(ancestor)?.is_some() {
            return ensure_directory(ancestor);
        }
    }
    Ok(())
}

fn safe_target(root: &Path, relative: &str, directory: bool) -> Result<PathBuf> {
    files::validate_relative_path(relative)?;
    ensure_directory(root)?;
    let mut path = root.to_path_buf();
    let parts: Vec<_> = relative.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        path.push(part);
        if directory || index < parts.len() - 1 {
            match files::guarded::Parent::open(&path)?.create_directory() {
                Ok(()) => sync_directory(path.parent().context("父目录无效")?)?,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error.into()),
            }
            ensure_directory(&path)?;
        }
    }
    Ok(path)
}

fn recount(task: &mut TransferRecord) {
    let entries: HashMap<_, _> = task
        .manifest
        .entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    task.completed_bytes = task
        .completed_chunks
        .iter()
        .filter_map(|chunk| {
            entries
                .get(chunk.file_id.as_str())
                .and_then(|entry| files::chunk_length(entry, chunk.index).ok())
                .map(|size| size as u64)
        })
        .sum();
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(path)?.sync_all()?;
    }
    #[cfg(windows)]
    {
        let _ = path;
    }
    Ok(())
}

fn publish_noclobber(source: &Path, target: &Path) -> Result<()> {
    files::guarded::rename_noreplace(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_capacity_follows_explicit_staging_directory() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().canonicalize().unwrap();
        let store = Arc::new(Store::new(&directory.join("database")).unwrap());
        let receiver = Receiver::new(store.clone());
        let default = directory.join("default");
        let destination = directory.join("destination");
        fs::create_dir(&default).unwrap();
        fs::create_dir(&destination).unwrap();
        let mut settings = store.settings().unwrap();
        settings.download_dir = default.to_string_lossy().into_owned();
        store.save_settings(&settings).unwrap();

        let peer = PeerEndpoint {
            device_id: "capacity-test".into(),
            device_name: "Capacity test".into(),
            fingerprint: "capacity".into(),
            address: "127.0.0.1:39871".into(),
        };
        receiver
            .authorize_target_root(&peer.device_id, &destination, false)
            .unwrap();
        let source = directory.join("payload.txt");
        fs::write(&source, b"payload").unwrap();
        let manifest = files::prepare(vec![source.to_string_lossy().into_owned()])
            .unwrap()
            .manifest;
        let options = TransferOptions {
            target_directory: Some(destination.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let error = receiver
            .create_sync(manifest.clone(), peer.clone(), options.clone(), |path| {
                Ok(if path == default {
                    manifest.total_bytes
                } else {
                    0
                })
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "目标磁盘空间不足");
        assert!(store
            .get::<TransferRecord>(&format!("task:{}", manifest.id))
            .unwrap()
            .is_none());

        let staging_parent = destination.join(PARTIALS_DIR);
        assert!(!staging_parent.exists());
        fs::create_dir(&staging_parent).unwrap();
        let required = manifest.total_bytes;
        let admitted = receiver
            .create_sync(manifest, peer, options, |path| {
                Ok(if path == staging_parent { required } else { 0 })
            })
            .unwrap();
        assert_eq!(admitted.state, TransferState::Transferring);
        assert_eq!(task_root(&admitted).unwrap(), destination);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn abandoned_request_keeps_authorization_until_disk_worker_finishes() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(directory.path()).unwrap());
        let gate = Arc::new(tokio::sync::RwLock::new(()));
        let lease = Arc::new(gate.clone().read_owned().await);
        let receiver = Receiver::new(store).authorized(lease);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let target = directory.path().join("completed-worker");
        let output = target.clone();
        let id = uuid::Uuid::new_v4().to_string();
        let request = tokio::spawn(async move {
            receiver
                .run(&id, move |_| {
                    let _ = started_tx.send(());
                    release_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    std::fs::write(output, b"finished").unwrap();
                    Err(anyhow::anyhow!("fixture worker finished"))
                })
                .await
        });
        started_rx.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(
            gate.try_write().is_err(),
            "aborting HTTP must not release the worker's admission lease"
        );
        release_tx.send(()).unwrap();
        let _exclusive = tokio::time::timeout(std::time::Duration::from_secs(5), gate.write())
            .await
            .unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"finished");
    }

    #[tokio::test]
    async fn unknown_task_queries_do_not_accumulate_locks_when_receiving_is_disabled() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(directory.path()).unwrap());
        let mut settings = store.settings().unwrap();
        settings.receive_enabled = false;
        store.save_settings(&settings).unwrap();
        let receiver = Receiver::new(store.clone());

        for index in 0..2_000u64 {
            let id = format!("00000000-0000-0000-0000-{index:012x}");
            let error = receiver.status(&id, "unknown-peer").await.unwrap_err();
            assert!(error.is::<MissingTransfer>());
            assert!(receiver.locks.lock().unwrap().len() <= 1);
        }

        assert!(store.list::<TransferRecord>("task:").unwrap().is_empty());
        assert!(receiver
            .locks
            .lock()
            .unwrap()
            .values()
            .all(|lock| lock.upgrade().is_none()));
    }

    #[test]
    fn pruning_keeps_running_and_waiting_operations_on_the_same_task_lock() {
        let directory = tempfile::tempdir().unwrap();
        let receiver = Receiver::new(Arc::new(Store::new(directory.path()).unwrap()));
        let id = uuid::Uuid::new_v4().to_string();
        let first = receiver.lock(&id).unwrap();
        let identity = Arc::downgrade(&first);
        let guard = first.try_lock_owned().unwrap();
        let waiting = receiver.lock(&id).unwrap();

        // Lookups for other tasks reap stale entries without splitting a lock
        // whose owner or waiters still protect an in-flight disk operation.
        for _ in 0..100 {
            drop(receiver.lock(&uuid::Uuid::new_v4().to_string()).unwrap());
        }
        let next = receiver.lock(&id).unwrap();
        assert!(Arc::ptr_eq(&waiting, &next));
        assert!(next.try_lock().is_err());
        drop(next);
        drop(guard);
        assert!(waiting.try_lock().is_ok());
        assert!(identity.upgrade().is_some());
        drop(waiting);
        assert!(identity.upgrade().is_none());

        let current = receiver.lock(&uuid::Uuid::new_v4().to_string()).unwrap();
        assert_eq!(receiver.locks.lock().unwrap().len(), 1);
        drop(current);
    }

    #[tokio::test]
    async fn aborting_a_request_does_not_release_its_running_disk_operation_lock() {
        let directory = tempfile::tempdir().unwrap();
        let receiver = Receiver::new(Arc::new(Store::new(directory.path()).unwrap()));
        let id = uuid::Uuid::new_v4().to_string();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let worker = receiver.clone();
        let worker_id = id.clone();
        let request = tokio::spawn(async move {
            worker
                .run(&worker_id, move |_| {
                    entered.send(()).unwrap();
                    wait.recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                    Err(anyhow::anyhow!("finished test disk operation"))
                })
                .await
        });
        started.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());

        // The request future is gone, but its blocking work still owns the
        // original lock. Pruning must not let a new operation bypass it.
        drop(receiver.lock(&uuid::Uuid::new_v4().to_string()).unwrap());
        let next = receiver.lock(&id).unwrap();
        assert!(next.try_lock().is_err());
        drop(next);
        release.send(()).unwrap();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            receiver.status(&id, "unknown-peer"),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.is::<MissingTransfer>());
    }
}
