use crate::{files, model::*, network::Network, storage::Store};
use anyhow::{bail, Context, Result};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct CancelIntent {
    id: String,
    peer: PeerEndpoint,
}

#[derive(Debug)]
struct PeerPaused;
impl std::fmt::Display for PeerPaused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "接收端已暂停，等待接收端继续")
    }
}
impl std::error::Error for PeerPaused {}

#[derive(Debug)]
struct LocalTaskStopped;
impl std::fmt::Display for LocalTaskStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "本机任务已暂停或结束")
    }
}
impl std::error::Error for LocalTaskStopped {}
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type TransferAuthorization = Arc<dyn Fn() -> Result<()> + Send + Sync>;

pub struct Sender {
    authorizations: Mutex<HashMap<String, TransferAuthorization>>,
    store: Arc<Store>,
    network: Arc<Network>,
    running: Mutex<HashSet<String>>,
    edit: Mutex<()>,
    speeds: Mutex<HashMap<String, (Instant, u64, f64)>>,
    buffers: tokio::sync::Semaphore,
}

impl Sender {
    pub fn new(store: Arc<Store>, network: Arc<Network>) -> Self {
        Self {
            authorizations: Mutex::new(HashMap::new()),
            store,
            network,
            running: Mutex::new(HashSet::new()),
            edit: Mutex::new(()),
            speeds: Mutex::new(HashMap::new()),
            buffers: tokio::sync::Semaphore::new(4),
        }
    }

    pub fn create(
        self: &Arc<Self>,
        prepared: PreparedSelection,
        peer: PeerEndpoint,
    ) -> Result<String> {
        self.create_with_options(prepared, peer, TransferOptions::default())
    }

    pub fn create_with_options(
        self: &Arc<Self>,
        prepared: PreparedSelection,
        peer: PeerEndpoint,
        options: TransferOptions,
    ) -> Result<String> {
        self.create_checked(prepared, peer, options, Arc::new(|| Ok(())))
    }

    pub fn create_checked(
        self: &Arc<Self>,
        prepared: PreparedSelection,
        peer: PeerEndpoint,
        options: TransferOptions,
        check: TransferAuthorization,
    ) -> Result<String> {
        check()?;
        anyhow::ensure!(
            self.network.pairing.is_paired(&peer.device_id),
            "请先验证接收设备"
        );
        let id = prepared.manifest.id.clone();
        let record = TransferRecord {
            id: id.clone(),
            direction: Direction::Send,
            state: TransferState::Queued,
            manifest: prepared.manifest,
            peer,
            source_paths: prepared.source_paths,
            target_dir: None,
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
        anyhow::ensure!(
            self.store
                .get::<TransferRecord>(&format!("task:{id}"))?
                .is_none(),
            "该任务已开始"
        );
        check()?;
        self.store.put_task(&record)?;
        self.authorizations
            .lock()
            .unwrap()
            .insert(id.clone(), check);
        self.launch(id.clone())?;
        Ok(id)
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut TransferRecord)) -> Result<TransferRecord> {
        let _lock = self.edit.lock().unwrap();
        let mut task = self.task(id)?;
        f(&mut task);
        self.store.put_task(&task)?;
        Ok(task)
    }

    fn task(&self, id: &str) -> Result<TransferRecord> {
        self.store.get(&format!("task:{id}"))?.context("任务不存在")
    }

    pub fn speed(&self, id: &str) -> f64 {
        self.speeds
            .lock()
            .unwrap()
            .get(id)
            .filter(|(t, _, _)| t.elapsed() < Duration::from_secs(10))
            .map(|(_, _, s)| *s)
            .unwrap_or(0.0)
    }

    fn sample(&self, id: &str, bytes: u64) {
        let mut speeds = self.speeds.lock().unwrap();
        let slot = speeds
            .entry(id.into())
            .or_insert((Instant::now(), bytes, 0.0));
        let elapsed = slot.0.elapsed().as_secs_f64();
        if elapsed >= 0.25 {
            slot.2 = bytes.saturating_sub(slot.1) as f64 / elapsed;
            slot.0 = Instant::now();
            slot.1 = bytes;
        }
    }

    pub async fn control(self: &Arc<Self>, id: &str, action: &str) -> Result<()> {
        self.control_checked(id, action, None).await
    }

    fn check_authorization(&self, id: &str) -> Result<()> {
        let check = self.authorizations.lock().unwrap().get(id).cloned();
        if let Some(check) = check {
            check()?;
        } else {
            anyhow::ensure!(
                !self.task(id)?.options.strict_resume,
                "permission_denied: resume requires a new authorized session"
            );
        }
        Ok(())
    }

    pub async fn control_checked(
        self: &Arc<Self>,
        id: &str,
        action: &str,
        check: Option<TransferAuthorization>,
    ) -> Result<()> {
        if let Some(check) = check {
            check()?;
            self.authorizations.lock().unwrap().insert(id.into(), check);
        }
        let task = self.task(id)?;
        anyhow::ensure!(task.direction == Direction::Send, "不是发送任务");
        if matches!(
            task.state,
            TransferState::Completed | TransferState::Cancelled
        ) && matches!(action, "cancel" | "resume")
        {
            return Ok(());
        }
        anyhow::ensure!(
            !matches!(
                task.state,
                TransferState::Completed | TransferState::Cancelled
            ),
            "任务已结束"
        );
        match action {
            "pause" | "cancel" => {
                if action == "cancel" {
                    let _guard = self.edit.lock().unwrap();
                    let mut local = self.task(id)?;
                    local.state = TransferState::Cancelled;
                    local.error = Some("正在通知接收端取消".into());
                    self.store.cancel_task(&local)?;
                } else {
                    self.update(id, |t| {
                        t.state = TransferState::Paused;
                        t.error = None;
                    })?;
                }
                let peer = self.current_endpoint(&task.peer)?;
                // A 404 only proves absence at the time of this request. An
                // earlier create can still arrive later on another connection.
                let creation_pending = self.creation_pending(id)?;
                match self.network.send_control(&peer, id, action).await {
                    Ok(remote) if action == "cancel" => {
                        self.finish_cancel(id, remote)?;
                    }
                    Ok(remote) if remote.state == TransferState::Completed => {
                        self.apply_completion(id, remote)?;
                    }
                    Ok(_) => {}
                    Err(e)
                        if action == "cancel" && remote_task_missing(&e) && !creation_pending =>
                    {
                        self.finish_absent_cancel(id)?;
                    }
                    Err(e) => {
                        self.update(id, |t| {
                            // A worker/retry may have confirmed cancellation
                            // while this older request was still in flight.
                            if action == "cancel" && t.error.is_none() {
                                return;
                            }
                            t.error = Some(format!(
                                "本机已{}；对方尚未确认：{e}",
                                if action == "pause" {
                                    "暂停"
                                } else {
                                    "取消"
                                }
                            ))
                        })?;
                    }
                }
            }
            "resume" => {
                anyhow::ensure!(
                    self.network.pairing.is_paired(&task.peer.device_id),
                    "请重新验证设备后继续传输"
                );
                if task.options.strict_resume {
                    let source = PreparedSelection {
                        manifest: task.manifest.clone(),
                        source_paths: task.source_paths.clone(),
                    };
                    tokio::task::spawn_blocking(move || files::verify_sources(&source)).await??;
                }
                anyhow::ensure!(
                    matches!(
                        task.state,
                        TransferState::Paused | TransferState::Failed | TransferState::Waiting
                    ),
                    "任务正在运行"
                );
                self.check_authorization(id)?;
                self.update(id, |t| {
                    t.state = TransferState::Queued;
                    t.error = None;
                })?;
                self.store.put(&format!("resume:{id}"), &true)?;
                self.launch(id.into())?;
            }
            _ => bail!("未知操作"),
        }
        Ok(())
    }

    pub fn launch(self: &Arc<Self>, id: String) -> Result<()> {
        if !self.running.lock().unwrap().insert(id.clone()) {
            return Ok(());
        }
        let this = self.clone();
        tokio::spawn(async move {
            let result = this.run(&id).await;
            if let Err(error) = result {
                let _ = this.update(&id, |t| {
                    if !matches!(
                        t.state,
                        TransferState::Paused | TransferState::Cancelled | TransferState::Completed
                    ) {
                        t.state = TransferState::Failed;
                        t.error = Some(format!("{error:#}"));
                    }
                });
            }
            this.running.lock().unwrap().remove(&id);
            if let Ok(Some(intent)) = this.store.get::<CancelIntent>(&format!("cancel:{id}")) {
                this.retry_cancellation(&intent).await;
            }
            // A resume can arrive while the previous worker is unwinding.
            if this
                .task(&id)
                .is_ok_and(|t| t.state == TransferState::Queued)
            {
                let _ = this.launch(id);
            }
        });
        Ok(())
    }

    async fn run(&self, id: &str) -> Result<()> {
        let task = self.task(id)?;
        let selection = Arc::new(PreparedSelection {
            manifest: task.manifest,
            source_paths: task.source_paths,
        });
        loop {
            let task = self.task(id)?;
            self.check_authorization(id)?;
            if !self.network.pairing.is_paired(&task.peer.device_id) {
                self.update(id, |t| {
                    if !matches!(t.state, TransferState::Completed | TransferState::Cancelled) {
                        t.state = TransferState::Paused;
                        t.error = Some("请重新验证设备后继续传输".into());
                    }
                })?;
                return Ok(());
            }
            if matches!(
                task.state,
                TransferState::Paused | TransferState::Cancelled | TransferState::Completed
            ) {
                return Ok(());
            }
            let peer = self.current_endpoint(&task.peer)?;
            if peer.address != task.peer.address {
                self.update(id, |t| t.peer = peer.clone())?;
            }
            match self.attempt(id, &peer, selection.clone()).await {
                Ok(()) => return Ok(()),
                Err(error) if error.is::<LocalTaskStopped>() => return Ok(()),
                Err(error) if pairing_required(&error) => {
                    self.store
                        .put(&format!("pairing:blocked:{}", peer.device_id), &true)?;
                    self.update(id, |t| {
                        if !matches!(t.state, TransferState::Completed | TransferState::Cancelled) {
                            t.state = TransferState::Paused;
                            t.error = Some("对方已解除配对，请重新验证设备后继续".into());
                        }
                    })?;
                    return Ok(());
                }
                Err(error)
                    if task.options.strict_resume
                        && (error.is::<PeerPaused>() || is_transient(&error)) =>
                {
                    self.update(id, |t| {
                        if !matches!(t.state, TransferState::Completed | TransferState::Cancelled) {
                            t.state = TransferState::Paused;
                            t.error = Some(format!("result_unknown: transfer interrupted; query status, then explicitly resume: {error}"));
                        }
                    })?;
                    return Ok(());
                }
                Err(error) if error.is::<PeerPaused>() => {
                    self.update(id, |t| {
                        if !matches!(t.state, TransferState::Paused | TransferState::Cancelled) {
                            t.state = TransferState::Waiting;
                            t.error = Some(error.to_string());
                        }
                    })?;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(error) if is_transient(&error) => {
                    self.update(id, |t| {
                        if !matches!(t.state, TransferState::Paused | TransferState::Cancelled) {
                            t.state = TransferState::Waiting;
                            t.error = Some(format!("连接中断，正在等待重连：{error}"));
                        }
                    })?;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Err(error) => {
                    // A peer-side pause may race with an in-flight block request.
                    if let Ok(remote) = self.network.send_status(&peer, id).await {
                        if remote.state == TransferState::Paused {
                            self.update(id, |t| {
                                if !matches!(
                                    t.state,
                                    TransferState::Paused | TransferState::Cancelled
                                ) {
                                    t.state = TransferState::Waiting;
                                    t.error =
                                        Some(remote.error.unwrap_or_else(|| {
                                            "接收端已暂停，等待接收端继续".into()
                                        }));
                                }
                            })?;
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            continue;
                        }
                        if remote.state == TransferState::Cancelled {
                            self.update(id, |t| {
                                t.state = TransferState::Cancelled;
                                t.error = Some("接收端已取消任务".into());
                                t.completed_bytes = remote.completed_bytes;
                            })?;
                            return Ok(());
                        }
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn attempt(
        &self,
        id: &str,
        peer: &PeerEndpoint,
        selection: Arc<PreparedSelection>,
    ) -> Result<()> {
        self.check_authorization(id)?;
        let options = self.task(id)?.options;
        // Recover a durable completion receipt before touching local sources:
        // they may have been moved after the receiver finished and its ACK was lost.
        let mut sources_verified = false;
        let known = match self.network.send_status(peer, id).await {
            Ok(remote) => Some(remote),
            Err(error) if remote_task_missing(&error) => None,
            Err(error) => return Err(error),
        };
        let mut remote = match known {
            Some(remote) if remote.state != TransferState::Preparing => {
                self.store.remove(&format!("create-pending:{id}"))?;
                remote
            }
            _ => {
                let scan = selection.clone();
                tokio::task::spawn_blocking(move || files::verify_sources(&scan)).await??;
                sources_verified = true;
                let created = self
                    .network
                    .send_create_options_with_dispatch(peer, &selection.manifest, &options, || {
                        // Check cancellation and persist uncertainty immediately
                        // before dispatch, after encoding and client setup succeed.
                        self.check_authorization(id)?;
                        let _guard = self.edit.lock().unwrap();
                        if matches!(
                            self.task(id)?.state,
                            TransferState::Paused
                                | TransferState::Cancelled
                                | TransferState::Completed
                        ) {
                            return Err(LocalTaskStopped.into());
                        }
                        self.store.put(&format!("create-pending:{id}"), &true)
                    })
                    .await?;
                self.store.remove(&format!("create-pending:{id}"))?;
                if created.state == TransferState::Completed {
                    created
                } else {
                    // An idempotent create can recover an earlier request whose
                    // response was lost; reconcile its blocks before using them.
                    self.network.send_status(peer, id).await?
                }
            }
        };
        anyhow::ensure!(
            remote.manifest == selection.manifest && remote.options == options,
            "request_conflict: remote manifest/options differ"
        );
        if remote.state == TransferState::Cancelled {
            bail!("对方已取消此任务");
        }
        let resuming = self
            .store
            .get::<bool>(&format!("resume:{id}"))?
            .unwrap_or(false);
        if remote.state != TransferState::Completed && resuming {
            if options.strict_resume {
                let scan = selection.clone();
                tokio::task::spawn_blocking(move || files::verify_sources(&scan)).await??;
                sources_verified = true;
            }
            remote = self.network.send_control(peer, id, "resume").await?;
        } else if remote.state == TransferState::Paused {
            return Err(PeerPaused.into());
        } else if remote.state != TransferState::Completed && !options.strict_resume {
            remote = self.network.send_control(peer, id, "repair").await?;
        }
        let done: HashSet<_> = remote
            .completed_chunks
            .iter()
            .map(|c| (c.file_id.clone(), c.index))
            .collect();
        let jobs: Vec<_> = selection
            .manifest
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .flat_map(|e| (0..e.chunk_hashes.len() as u64).map(move |index| (e.id.clone(), index)))
            .filter(|c| !done.contains(c))
            .collect();
        if remote.state != TransferState::Completed && !jobs.is_empty() && !sources_verified {
            let scan = selection.clone();
            tokio::task::spawn_blocking(move || files::verify_sources(&scan)).await??;
        }
        self.store.remove(&format!("resume:{id}"))?;
        self.update(id, |t| {
            if !matches!(t.state, TransferState::Paused | TransferState::Cancelled) {
                t.state = TransferState::Transferring;
                t.error = None;
                t.completed_chunks = remote.completed_chunks.clone();
                t.completed_bytes = remote.completed_bytes;
                t.target_dir = remote.target_dir.clone();
                t.remote_partial_directory = remote.remote_partial_directory.clone();
            }
        })?;
        self.sample(id, remote.completed_bytes);
        if remote.state != TransferState::Completed {
            let mut jobs = stream::iter(jobs.into_iter().map(|(file_id, index)| {
                let selection = selection.clone();
                async move {
                    let _permit = self.buffers.acquire().await?;
                    if matches!(
                        self.task(id)?.state,
                        TransferState::Paused | TransferState::Cancelled
                    ) {
                        return Ok::<_, anyhow::Error>(None);
                    }
                    self.check_authorization(id)?;
                    let fid = file_id.clone();
                    let bytes = tokio::task::spawn_blocking(move || {
                        files::read_chunk(&selection, &fid, index)
                    })
                    .await??;
                    self.check_authorization(id)?;
                    let size = bytes.len() as u64;
                    let received = self
                        .network
                        .send_chunk(peer, id, &file_id, index, bytes)
                        .await?;
                    if matches!(
                        received.state,
                        TransferState::Paused | TransferState::Cancelled
                    ) {
                        bail!("对方暂停或取消了任务");
                    }
                    Ok(Some((ChunkRef { file_id, index }, size)))
                }
            }))
            .buffer_unordered(4);
            let mut first_error = None;
            while let Some(result) = jobs.next().await {
                match result {
                    Ok(Some((chunk, size))) => {
                        let t = self.update(id, |t| {
                            if !t.completed_chunks.contains(&chunk) {
                                t.completed_chunks.push(chunk);
                                t.completed_bytes += size;
                            }
                        })?;
                        self.sample(id, t.completed_bytes);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        if first_error.is_none() {
                            first_error = Some(e);
                        }
                    }
                }
                // Unacknowledged requests may finish remotely; recovery queries durable state.
                if first_error.is_some() {
                    break;
                }
            }
            drop(jobs);
            if let Some(e) = first_error {
                return Err(e);
            }
            if matches!(
                self.task(id)?.state,
                TransferState::Paused | TransferState::Cancelled
            ) {
                return Ok(());
            }
            self.update(id, |t| t.state = TransferState::Verifying)?;
            self.check_authorization(id)?;
            remote = self.network.send_complete(peer, id).await?;
        }
        anyhow::ensure!(
            remote.state == TransferState::Completed,
            "接收端尚未确认完成"
        );
        validate_receipt(&selection.manifest, &remote, options.strict_resume)?;
        self.update(id, |t| {
            if t.state != TransferState::Cancelled {
                t.state = TransferState::Completed;
                t.error = None;
                t.completed_bytes = t.manifest.total_bytes;
                t.completed_chunks = remote.completed_chunks;
                t.published_files = remote.published_files;
                t.target_dir = remote.target_dir;
                t.target_paths = remote.target_paths;
                t.remote_receipt = remote.remote_receipt;
                t.remote_partial_directory = remote.remote_partial_directory;
            }
        })?;
        Ok(())
    }

    fn current_endpoint(&self, original: &PeerEndpoint) -> Result<PeerEndpoint> {
        let peer = self
            .network
            .known_peers()?
            .into_iter()
            .find(|p| p.device_id == original.device_id)
            .unwrap_or_else(|| original.clone());
        anyhow::ensure!(
            peer.fingerprint == original.fingerprint,
            "permission_denied: receiver identity changed"
        );
        Ok(peer)
    }

    /// Remote GET is read-only. Only local cached receipts are updated here;
    /// recovery/repair is never triggered by observing a transfer.
    pub async fn refresh_status(&self, id: &str) -> Result<TransferRecord> {
        let task = self.task(id)?;
        anyhow::ensure!(
            task.direction == Direction::Send,
            "invalid_argument: not an outgoing transfer"
        );
        if matches!(
            task.state,
            TransferState::Completed | TransferState::Cancelled
        ) && task.error.is_none()
        {
            return Ok(task);
        }
        let peer = self.current_endpoint(&task.peer)?;
        let remote = match self.network.send_status(&peer, id).await {
            Ok(remote) => remote,
            Err(error) if remote_task_missing(&error) => return Ok(task),
            Err(error) => return Err(error),
        };
        anyhow::ensure!(
            remote.manifest == task.manifest && remote.options == task.options,
            "request_conflict: remote transfer differs"
        );
        if remote.state == TransferState::Completed {
            self.apply_completion(id, remote)?;
        } else if remote.state == TransferState::Cancelled {
            self.finish_cancel(id, remote)?;
        } else {
            self.update(id, |local| {
                if !matches!(
                    local.state,
                    TransferState::Completed | TransferState::Cancelled
                ) {
                    local.remote_partial_directory = remote.remote_partial_directory;
                }
            })?;
        }
        self.task(id)
    }

    fn apply_completion(&self, id: &str, remote: TransferRecord) -> Result<()> {
        let original = self.task(id)?;
        validate_receipt(&original.manifest, &remote, original.options.strict_resume)?;
        self.update(id, |t| {
            t.state = TransferState::Completed;
            t.completed_bytes = remote.completed_bytes;
            t.completed_chunks = remote.completed_chunks;
            t.published_files = remote.published_files;
            t.target_dir = remote.target_dir;
            t.target_paths = remote.target_paths;
            t.remote_receipt = remote.remote_receipt;
            t.remote_partial_directory = remote.remote_partial_directory;
            t.error = None;
        })?;
        Ok(())
    }

    fn finish_cancel(&self, id: &str, remote: TransferRecord) -> Result<()> {
        anyhow::ensure!(
            matches!(
                remote.state,
                TransferState::Completed | TransferState::Cancelled
            ),
            "对方尚未确认取消"
        );
        if remote.state == TransferState::Completed {
            self.apply_completion(id, remote)?;
        } else {
            self.update(id, |t| {
                t.state = TransferState::Cancelled;
                t.completed_bytes = remote.completed_bytes;
                t.completed_chunks = remote.completed_chunks;
                t.published_files = remote.published_files;
                t.remote_partial_directory = remote.remote_partial_directory;
                t.error = None;
            })?;
        }
        self.store.remove(&format!("cancel:{id}"))?;
        self.store.remove(&format!("create-pending:{id}"))?;
        Ok(())
    }

    fn creation_pending(&self, id: &str) -> Result<bool> {
        Ok(self
            .store
            .get::<bool>(&format!("create-pending:{id}"))?
            .unwrap_or(false))
    }

    fn finish_absent_cancel(&self, id: &str) -> Result<()> {
        self.update(id, |t| {
            t.state = TransferState::Cancelled;
            t.error = None;
        })?;
        self.store.remove(&format!("cancel:{id}"))?;
        Ok(())
    }

    pub async fn retry_cancellations(&self) {
        let Ok(intents) = self.store.list::<CancelIntent>("cancel:") else {
            return;
        };
        for intent in intents {
            self.retry_cancellation(&intent).await;
        }
    }

    async fn retry_cancellation(&self, intent: &CancelIntent) {
        if !self.network.pairing.is_paired(&intent.peer.device_id)
            || self
                .store
                .get::<bool>(&format!("pairing:blocked:{}", intent.peer.device_id))
                .ok()
                .flatten()
                .unwrap_or(false)
        {
            return;
        }
        let Ok(peer) = self.current_endpoint(&intent.peer) else {
            return;
        };
        let Ok(creation_pending) = self.creation_pending(&intent.id) else {
            return;
        };
        match self.network.send_control(&peer, &intent.id, "cancel").await {
            Ok(remote) => {
                let _ = self.finish_cancel(&intent.id, remote);
            }
            Err(e) if remote_task_missing(&e) && !creation_pending => {
                let _ = self.finish_absent_cancel(&intent.id);
            }
            Err(e) if pairing_required(&e) => {
                let _ = self
                    .store
                    .put(&format!("pairing:blocked:{}", peer.device_id), &true);
            }
            Err(_) => {}
        }
    }
}

fn pairing_required(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<crate::network::RemoteFailure>()
            .is_some_and(|e| {
                e.status == 403
                    && matches!(
                        e.code.as_deref(),
                        Some("pairing_required" | "pairing_revoked")
                    )
            })
    })
}

fn remote_task_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::network::RemoteFailure>()
        .is_some_and(|e| e.status == 404 && e.code.as_deref() == Some("task_not_found"))
}

fn is_transient(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<crate::network::RemoteFailure>()
            .is_some_and(|e| e.status == 408 || e.status == 429 || e.status >= 500)
            || e.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_body())
            || e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::NotConnected
                )
            })
    })
}

fn validate_receipt(
    manifest: &TransferManifest,
    remote: &TransferRecord,
    required: bool,
) -> Result<()> {
    anyhow::ensure!(
        manifest == &remote.manifest,
        "request_conflict: completion manifest differs"
    );
    let Some(receipt) = &remote.remote_receipt else {
        anyhow::ensure!(
            !required,
            "unsupported: peer did not supply a verified receipt"
        );
        return Ok(());
    };
    let files: Vec<_> = manifest
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .collect();
    anyhow::ensure!(
        receipt.transfer_id == manifest.id
            && receipt.manifest_digest == manifest.digest()
            && receipt.all_verified
            && receipt.total_bytes == manifest.total_bytes
            && receipt.files.len() == files.len(),
        "hash_mismatch: invalid receiver receipt"
    );
    let mut seen = HashSet::new();
    for received in &receipt.files {
        anyhow::ensure!(
            seen.insert(&received.file_id),
            "hash_mismatch: duplicate receipt file"
        );
        let entry = files
            .iter()
            .find(|entry| entry.id == received.file_id)
            .context("hash_mismatch: unknown receipt file")?;
        anyhow::ensure!(
            received.bytes == entry.size
                && Some(&received.source_sha256) == entry.sha256.as_ref()
                && received.source_sha256 == received.destination_sha256
                && received.hashes_match
                && received.relative_path == entry.relative_path
                && !received.absolute_path.is_empty(),
            "hash_mismatch: receipt does not match source"
        );
    }
    Ok(())
}
