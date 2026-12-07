use crate::{
    files,
    identity::Identity,
    model::*,
    network::{Network, PeerView},
    receiver::Receiver,
    sender::Sender,
    storage::Store,
};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub struct Service {
    pub store: Arc<Store>,
    pub identity: Arc<Identity>,
    pub network: Arc<Network>,
    pub remote: Arc<crate::remote::RemoteManager>,
    pub receiver: Arc<Receiver>,
    pub sender: Arc<Sender>,
    selection: Mutex<Option<PreparedSelection>>,
    peer: Mutex<Option<PeerView>>,
    peer_states: Mutex<HashMap<String, (Instant, PeerView)>>,
    preparation_slots: tokio::sync::Semaphore,
    connection_generation: AtomicU64,
    public_ip: Mutex<Option<String>>,
    pub server_error: Mutex<Option<String>>,
    preparation_error: Mutex<Option<String>>,
    preparing: AtomicBool,
    samples: Mutex<HashMap<String, (Instant, u64, f64)>>,
}

#[derive(Clone, Serialize)]
pub struct InterfaceInfo {
    pub name: String,
    pub address: String,
}

#[derive(Clone, Serialize)]
pub struct SelectionEntry {
    pub id: String,
    pub relative_path: String,
    pub kind: EntryKind,
    pub size: u64,
}
#[derive(Clone, Serialize)]
pub struct SelectionView {
    pub id: String,
    pub entries: Vec<SelectionEntry>,
    pub total_bytes: u64,
    pub file_count: usize,
}
impl From<&PreparedSelection> for SelectionView {
    fn from(p: &PreparedSelection) -> Self {
        Self {
            id: p.manifest.id.clone(),
            entries: p
                .manifest
                .entries
                .iter()
                .map(|e| SelectionEntry {
                    id: e.id.clone(),
                    relative_path: e.relative_path.clone(),
                    kind: e.kind,
                    size: e.size,
                })
                .collect(),
            total_bytes: p.manifest.total_bytes,
            file_count: p
                .manifest
                .entries
                .iter()
                .filter(|e| e.kind == EntryKind::File)
                .count(),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct TaskView {
    pub id: String,
    pub sequence: u64,
    pub direction: Direction,
    pub state: TransferState,
    pub name: String,
    pub peer_name: String,
    pub peer_address: String,
    pub peer_device_id: String,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub file_count: usize,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
    pub target_dir: Option<String>,
    pub remote_receipt: Option<RemoteReceipt>,
    pub speed_bps: f64,
    pub eta_seconds: Option<u64>,
}
#[derive(Serialize)]
pub struct TaskDetailEntry {
    pub id: String,
    pub relative_path: String,
    pub kind: EntryKind,
    pub size: u64,
}
#[derive(Serialize)]
pub struct TaskDetail {
    pub id: String,
    pub direction: Direction,
    pub state: TransferState,
    pub peer_name: String,
    pub peer_address: String,
    pub peer_device_id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
    pub target_dir: Option<String>,
    pub remote_receipt: Option<RemoteReceipt>,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub entries: Vec<TaskDetailEntry>,
}
#[derive(Serialize)]
pub struct Snapshot {
    pub settings: Settings,
    pub identity: IdentityInfo,
    pub interfaces: Vec<InterfaceInfo>,
    pub public_ip: Option<String>,
    pub peer: Option<PeerView>,
    pub devices: Vec<DeviceView>,
    pub tasks: Vec<TaskView>,
    pub timeline_sequence: u64,
    pub selection: Option<SelectionView>,
    pub preparing: bool,
    pub preparation_error: Option<String>,
    pub server_error: Option<String>,
}

#[derive(Serialize)]
pub struct DeviceView {
    pub peer: PeerEndpoint,
    pub status: String,
    pub error: Option<String>,
    pub paired: bool,
    pub app_version: String,
    pub last_seen: i64,
    pub last_activity: i64,
    pub unread_count: u32,
    pub draft: String,
    pub last_message: String,
    pub remote_supported: bool,
    pub remote_authorized: bool,
    pub chat_supported: bool,
}

#[derive(Serialize)]
pub struct ConversationPage {
    pub messages: Vec<ChatMessage>,
    pub tasks: Vec<TaskView>,
    pub next_cursor: Option<String>,
    pub read_through: u64,
}

impl Service {
    pub fn new(root: &Path) -> Result<Arc<Self>> {
        Self::new_inner(root, None)
    }
    pub fn with_remote_backend(
        root: &Path,
        backend: Arc<dyn crate::remote::types::DesktopBackend>,
        secrets: Arc<dyn crate::remote::auth::SecretStore>,
    ) -> Result<Arc<Self>> {
        Self::new_inner(root, Some((backend, secrets)))
    }
    #[allow(clippy::type_complexity)]
    fn new_inner(
        root: &Path,
        desktop: Option<(
            Arc<dyn crate::remote::types::DesktopBackend>,
            Arc<dyn crate::remote::auth::SecretStore>,
        )>,
    ) -> Result<Arc<Self>> {
        // Acquire before opening SQLite, recovering transfers or loading the
        // identity: a duplicate process must not mutate the running instance.
        let store = Arc::new(Store::new_exclusive(root)?);
        if store.get::<Settings>("settings")?.is_none() {
            let mut settings = store.settings()?;
            settings.device_name = hostname::get()
                .unwrap_or_else(|_| "FileMaster".into())
                .to_string_lossy()
                .into_owned();
            store.save_settings(&settings)?;
        }
        // Never silently start reading source files or sending data after a process restart.
        for mut t in store.list::<TransferRecord>("task:")? {
            // An interrupted create must be replayable; its directory may not exist yet.
            if t.direction == Direction::Receive && t.state == TransferState::Preparing {
                continue;
            }
            if matches!(
                t.state,
                TransferState::Queued
                    | TransferState::Transferring
                    | TransferState::Waiting
                    | TransferState::Verifying
                    | TransferState::Preparing
            ) {
                t.state = TransferState::Paused;
                t.error = Some("程序已重新启动，点击继续恢复任务".into());
                store.put_task(&t)?;
            }
        }
        let identity = Arc::new(Identity::load_or_create(&store.root)?);
        let receiver = Arc::new(Receiver::new(store.clone()));
        let remote = if let Some((backend, secrets)) = desktop {
            let auth = crate::remote::auth::RemoteAuth::new(identity.device_id.clone(), secrets);
            crate::remote::RemoteManager::with_backend(
                identity.clone(),
                store.clone(),
                backend,
                auth,
            )
        } else {
            crate::remote::RemoteManager::new(identity.clone(), store.clone())
        };
        let network = Arc::new(Network::with_remote(
            identity.clone(),
            store.clone(),
            receiver.clone(),
            remote.clone(),
        ));
        let sender = Arc::new(Sender::new(store.clone(), network.clone()));
        store.recover_chat()?;
        // Keep contacts independently of the bounded routing cache. Do not
        // turn future cache entries into grants; pairing owns that migration.
        let mut old_peers = network.known_peers()?;
        old_peers.extend(
            store
                .list::<TransferRecord>("task:")?
                .into_iter()
                .map(|t| t.peer),
        );
        for peer in old_peers {
            if store
                .get::<DeviceRecord>(&format!("device:{}", peer.device_id))?
                .is_none()
            {
                store.put(
                    &format!("device:{}", peer.device_id),
                    &DeviceRecord {
                        peer,
                        app_version: String::new(),
                        last_seen: 0,
                        last_activity: 0,
                        unread_count: 0,
                        draft: String::new(),
                    },
                )?;
            }
        }
        Ok(Arc::new(Self {
            store,
            identity,
            receiver,
            network,
            remote,
            sender,
            selection: Mutex::new(None),
            peer: Mutex::new(None),
            peer_states: Mutex::new(HashMap::new()),
            preparation_slots: tokio::sync::Semaphore::new(2),
            connection_generation: AtomicU64::new(0),
            public_ip: Mutex::new(None),
            server_error: Mutex::new(None),
            preparation_error: Mutex::new(None),
            preparing: AtomicBool::new(false),
            samples: Mutex::new(HashMap::new()),
        }))
    }

    pub fn start(self: &Arc<Self>) -> Result<()> {
        let port = self.store.settings()?.listen_port;
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this
                .network
                .clone()
                .serve(([0, 0, 0, 0], port).into())
                .await
            {
                *this.server_error.lock().unwrap() = Some(format!(
                    "接收服务未启动（端口 {port}）：{e:#}。请检查端口占用与系统网络权限。"
                ));
            }
        });
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.refresh_public_ip().await;
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let (generation, current) = {
                    let peer = this.peer.lock().unwrap();
                    (
                        this.connection_generation.load(Ordering::SeqCst),
                        peer.clone(),
                    )
                };
                if let Some(current) = current {
                    let result = this.network.reconnect(&current.peer).await;
                    let mut active = this.peer.lock().unwrap();
                    // A newer manual connection supersedes this request.
                    if this.connection_generation.load(Ordering::SeqCst) == generation {
                        match result {
                            Ok(peer) => {
                                this.record_peer(&peer);
                                *active = Some(peer);
                            }
                            Err(error) => {
                                if let Some(peer) = active.as_mut() {
                                    peer.status = "offline".into();
                                    peer.error = Some(format!("{error:#}"));
                                    this.record_peer(peer);
                                }
                            }
                        }
                    }
                }
            }
        });
        // Offline cancellation retries must never delay the five-second Ready heartbeat.
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.sender.retry_cancellations().await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
        Ok(())
    }

    pub async fn connect(&self, address: &str) -> Result<PeerView> {
        self.connect_versioned(address, None)
            .await
            .map(|(_, peer)| peer)
    }

    async fn connect_versioned(
        &self,
        address: &str,
        selected: Option<(u64, PeerEndpoint)>,
    ) -> Result<(u64, PeerView)> {
        let expected_generation = selected.as_ref().map(|(generation, _)| *generation);
        let generation = {
            let mut peer = self.peer.lock().unwrap();
            anyhow::ensure!(
                expected_generation.is_none_or(
                    |expected| expected == self.connection_generation.load(Ordering::SeqCst)
                ),
                "连接目标已改变，请重新确认发送"
            );
            let generation = self.connection_generation.fetch_add(1, Ordering::SeqCst) + 1;
            // A failed attempt must not leave the former recipient Ready.
            *peer = None;
            generation
        };
        let result = match selected {
            Some((_, peer)) => self.network.reconnect(&peer).await,
            None => self.network.connect(address).await,
        };
        let mut active = self.peer.lock().unwrap();
        anyhow::ensure!(
            self.connection_generation.load(Ordering::SeqCst) == generation,
            "连接目标已改变，此次连接已停止"
        );
        let peer = result?;
        self.record_peer(&peer);
        *active = Some(peer.clone());
        Ok((generation, peer))
    }

    fn record_peer(&self, peer: &PeerView) {
        if peer.status == "ready" && peer.paired {
            let _ = self
                .store
                .remove(&format!("pairing:blocked:{}", peer.peer.device_id));
        }
        self.peer_states
            .lock()
            .unwrap()
            .insert(peer.peer.device_id.clone(), (Instant::now(), peer.clone()));
    }

    pub fn device_endpoint(&self, device_id: &str) -> Result<PeerEndpoint> {
        self.store
            .get::<DeviceRecord>(&format!("device:{device_id}"))?
            .map(|d| d.peer)
            .context("设备不存在，请先连接或配对")
    }

    pub async fn reconnect_device(&self, device_id: &str) -> Result<PeerView> {
        let endpoint = self.device_endpoint(device_id)?;
        let generation = self.connection_generation.load(Ordering::SeqCst);
        let result = self
            .connect_versioned(&endpoint.address, Some((generation, endpoint.clone())))
            .await;
        match result {
            Ok((_, view)) => Ok(view),
            Err(error) => {
                if self.connection_generation.load(Ordering::SeqCst) == generation + 1 {
                    let device = self
                        .store
                        .get::<DeviceRecord>(&format!("device:{device_id}"))?
                        .context("设备不存在")?;
                    self.record_peer(&PeerView {
                        peer: endpoint,
                        status: "offline".into(),
                        error: Some(format!("{error:#}")),
                        paired: self.network.pairing.is_paired(device_id),
                        app_version: device.app_version,
                        remote_supported: false,
                        remote_authorized: false,
                        chat_supported: false,
                    });
                }
                Err(error)
            }
        }
    }

    pub async fn pair_device(&self, address: &str, code: &str) -> Result<PeerView> {
        let view = self.network.pair(address, code).await?;
        self.record_peer(&view);
        self.connection_generation.fetch_add(1, Ordering::SeqCst);
        *self.peer.lock().unwrap() = Some(view.clone());
        Ok(view)
    }

    pub async fn send_paths(
        self: &Arc<Self>,
        device_id: &str,
        paths: Vec<String>,
    ) -> Result<String> {
        let endpoint = self.device_endpoint(device_id)?;
        anyhow::ensure!(self.network.pairing.is_paired(device_id), "请先验证设备");
        let _slot = self.preparation_slots.acquire().await?;
        let ready = self.network.reconnect(&endpoint).await?;
        self.record_peer(&ready);
        anyhow::ensure!(
            ready.status == "ready",
            "{}",
            ready.error.unwrap_or_else(|| "设备尚未就绪".into())
        );
        let prepared = tokio::task::spawn_blocking(move || files::prepare(paths)).await??;
        // The immutable endpoint belongs to this request, not the visible chat.
        let latest = self.device_endpoint(device_id)?;
        let ready = self.network.reconnect(&latest).await?;
        self.record_peer(&ready);
        anyhow::ensure!(
            ready.status == "ready" && ready.paired,
            "设备未就绪或已解除配对"
        );
        self.sender.create(prepared, ready.peer)
    }

    /// The caller binds this request to an authorized remote session and its
    /// operation ledger. No current-chat or last-used-device fallback is used.
    pub async fn automation_transfer_start(
        self: &Arc<Self>,
        device_id: &str,
        paths: Vec<String>,
        authorized_source_roots: Vec<String>,
        options: TransferOptions,
    ) -> Result<TransferRecord> {
        self.automation_transfer_start_checked(
            device_id,
            paths,
            authorized_source_roots,
            options,
            Arc::new(|| Ok(())),
        )
        .await
    }

    pub async fn automation_transfer_start_checked(
        self: &Arc<Self>,
        device_id: &str,
        paths: Vec<String>,
        authorized_source_roots: Vec<String>,
        mut options: TransferOptions,
        check: crate::sender::TransferAuthorization,
    ) -> Result<TransferRecord> {
        check()?;
        options.strict_resume = true;
        let endpoint = self.device_endpoint(device_id)?;
        anyhow::ensure!(
            self.network.pairing.is_paired(device_id),
            "permission_denied: device is not paired"
        );
        let _slot = self.preparation_slots.acquire().await?;
        let prepared = tokio::task::spawn_blocking(move || {
            files::authorize_sources(&paths, &authorized_source_roots)?;
            let selection = files::prepare_authorized(paths, &authorized_source_roots)?;
            files::authorize_sources(
                &selection.source_paths.values().cloned().collect::<Vec<_>>(),
                &authorized_source_roots,
            )?;
            Ok::<_, anyhow::Error>(selection)
        })
        .await??;
        check()?;
        let ready = self.network.reconnect(&endpoint).await?;
        check()?;
        anyhow::ensure!(
            ready.status == "ready"
                && ready.paired
                && ready.peer.device_id == device_id
                && ready.peer.fingerprint == endpoint.fingerprint,
            "permission_denied: receiver identity/authorization changed"
        );
        let id = self
            .sender
            .create_checked(prepared, ready.peer, options, check)?;
        self.automation_transfer_status(device_id, &id)
    }

    pub fn automation_transfer_status(
        &self,
        device_id: &str,
        transfer_id: &str,
    ) -> Result<TransferRecord> {
        files::valid_id(transfer_id)?;
        let task: TransferRecord = self
            .store
            .get(&format!("task:{transfer_id}"))?
            .context("session_not_found: transfer not found")?;
        anyhow::ensure!(
            task.direction == Direction::Send && task.peer.device_id == device_id,
            "permission_denied: transfer belongs to another device"
        );
        Ok(task)
    }

    pub async fn automation_transfer_refresh(
        &self,
        device_id: &str,
        transfer_id: &str,
    ) -> Result<TransferRecord> {
        self.automation_transfer_status(device_id, transfer_id)?;
        anyhow::ensure!(
            self.network.pairing.is_paired(device_id),
            "permission_denied: device is not paired"
        );
        self.sender.refresh_status(transfer_id).await
    }

    pub async fn automation_transfer_resume(
        self: &Arc<Self>,
        device_id: &str,
        transfer_id: &str,
        manifest_digest: &str,
        authorized_source_roots: Vec<String>,
    ) -> Result<TransferRecord> {
        self.automation_transfer_resume_checked(
            device_id,
            transfer_id,
            manifest_digest,
            authorized_source_roots,
            Arc::new(|| Ok(())),
        )
        .await
    }

    pub async fn automation_transfer_resume_checked(
        self: &Arc<Self>,
        device_id: &str,
        transfer_id: &str,
        manifest_digest: &str,
        authorized_source_roots: Vec<String>,
        check: crate::sender::TransferAuthorization,
    ) -> Result<TransferRecord> {
        check()?;
        let task = self
            .automation_transfer_refresh(device_id, transfer_id)
            .await?;
        anyhow::ensure!(
            task.options.strict_resume && task.manifest.digest() == manifest_digest,
            "request_conflict: transfer manifest identity differs"
        );
        let endpoint = self.device_endpoint(device_id)?;
        anyhow::ensure!(
            endpoint.fingerprint == task.peer.fingerprint
                && self.network.pairing.is_paired(device_id),
            "permission_denied: device identity/authorization changed"
        );
        if task.state == TransferState::Completed {
            return Ok(task);
        }
        let paths = task.source_paths.values().cloned().collect::<Vec<_>>();
        tokio::task::spawn_blocking(move || {
            files::authorize_sources(&paths, &authorized_source_roots)
        })
        .await??;
        let ready = self.network.reconnect(&endpoint).await?;
        anyhow::ensure!(
            ready.status == "ready" && ready.paired,
            "disconnected: receiver is not ready"
        );
        check()?;
        self.sender
            .control_checked(transfer_id, "resume", Some(check))
            .await?;
        self.automation_transfer_status(device_id, transfer_id)
    }

    pub async fn automation_transfer_cancel(
        self: &Arc<Self>,
        device_id: &str,
        transfer_id: &str,
    ) -> Result<TransferRecord> {
        let task = self.automation_transfer_status(device_id, transfer_id)?;
        if task.state == TransferState::Completed {
            return Ok(task);
        }
        self.sender.control(transfer_id, "cancel").await?;
        self.automation_transfer_status(device_id, transfer_id)
    }

    pub async fn send_text(&self, device_id: &str, id: &str, text: &str) -> Result<ChatMessage> {
        let peer = self.device_endpoint(device_id)?;
        let message = self.store.begin_chat(&peer, id, text)?;
        if message.state == "sent" {
            return Ok(message);
        }
        let result = async {
            anyhow::ensure!(self.network.pairing.is_paired(device_id), "请先验证设备");
            let ready = self.network.reconnect(&peer).await?;
            self.record_peer(&ready);
            anyhow::ensure!(
                ready.status == "ready" && ready.chat_supported,
                "设备未就绪或需要升级"
            );
            self.network.send_text(&ready.peer, id, text).await
        }
        .await;
        let message = self.store.finish_chat(
            device_id,
            id,
            result.as_ref().err().map(|e| format!("{e:#}")),
        )?;
        result?;
        Ok(message)
    }

    pub async fn unpair_device(self: &Arc<Self>, device_id: &str) -> Result<()> {
        let mut result = self.network.pairing.revoke(device_id).await;
        self.remote.revoke_peer(device_id).await;
        for task in self.store.list::<TransferRecord>("task:")? {
            if task.peer.device_id == device_id && !crate::storage::is_terminal(task.state) {
                let stopped = if task.direction == Direction::Send {
                    self.sender.control(&task.id, "pause").await
                } else {
                    self.receiver
                        .control(&task.id, device_id, "pause")
                        .await
                        .map(|_| ())
                };
                if result.is_ok() {
                    result = stopped;
                }
            }
        }
        self.peer_states.lock().unwrap().remove(device_id);
        result
    }

    pub fn conversation(
        &self,
        device_id: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<ConversationPage> {
        self.device_endpoint(device_id)?;
        let cursor: Option<u64> = before
            .map(str::parse)
            .transpose()
            .context("聊天分页位置无效")?;
        anyhow::ensure!(
            cursor.is_none_or(|value| value <= i64::MAX as u64),
            "聊天分页位置无效"
        );
        let limit = limit.clamp(1, 100);
        let mut entries = self
            .store
            .conversation_entries(device_id, cursor, limit + 1)?;
        let more = entries.len() > limit;
        entries.truncate(limit);
        let read_through = entries.first().map_or(0, |entry| entry.sequence());
        let next_cursor = if more {
            entries.last().map(|entry| entry.sequence().to_string())
        } else {
            None
        };
        let mut messages = Vec::new();
        let mut tasks = Vec::new();
        for entry in entries {
            match entry {
                crate::storage::ConversationEntry::Message(message) => messages.push(message),
                crate::storage::ConversationEntry::Transfer(task, meta, sequence) => {
                    tasks.push((*task, meta, sequence))
                }
            }
        }
        Ok(ConversationPage {
            messages,
            tasks: self.task_views(tasks),
            next_cursor,
            read_through,
        })
    }

    pub async fn prepare_paths(self: &Arc<Self>, paths: Vec<String>) -> Result<SelectionView> {
        anyhow::ensure!(
            !self.preparing.swap(true, Ordering::SeqCst),
            "正在扫描，请稍候"
        );
        *self.preparation_error.lock().unwrap() = None;
        *self.selection.lock().unwrap() = None;
        let result = tokio::task::spawn_blocking(move || files::prepare(paths)).await;
        self.preparing.store(false, Ordering::SeqCst);
        match result.context("扫描任务意外退出").and_then(|r| r) {
            Ok(selection) => {
                let view = SelectionView::from(&selection);
                *self.selection.lock().unwrap() = Some(selection);
                Ok(view)
            }
            Err(error) => {
                *self.preparation_error.lock().unwrap() = Some(format!("{error:#}"));
                Err(error)
            }
        }
    }

    pub fn clear_selection(&self) -> Result<()> {
        anyhow::ensure!(!self.preparing.load(Ordering::SeqCst), "正在扫描，请稍候");
        *self.selection.lock().unwrap() = None;
        *self.preparation_error.lock().unwrap() = None;
        Ok(())
    }

    pub async fn start_transfer(self: &Arc<Self>) -> Result<String> {
        let (expected_generation, p) = {
            let peer = self.peer.lock().unwrap();
            (
                self.connection_generation.load(Ordering::SeqCst),
                peer.clone().context("请先连接接收设备")?,
            )
        };
        let prepared = self
            .selection
            .lock()
            .unwrap()
            .as_ref()
            .context("请添加文件或文件夹")?
            .clone();
        let (generation, peer) = self
            .connect_versioned(&p.peer.address, Some((expected_generation, p.peer.clone())))
            .await?;
        anyhow::ensure!(peer.status == "ready", "对方尚未就绪，请检查连接和设备授权");
        // Keep selection/recipient validation and task creation in one critical
        // section: a newer connection or file selection cannot change what
        // the user just confirmed while the readiness handshake is in flight.
        let active = self.peer.lock().unwrap();
        anyhow::ensure!(
            self.connection_generation.load(Ordering::SeqCst) == generation
                && active
                    .as_ref()
                    .is_some_and(|p| p.peer.device_id == peer.peer.device_id),
            "连接目标已改变，请重新确认发送"
        );
        let mut selection = self.selection.lock().unwrap();
        anyhow::ensure!(
            selection
                .as_ref()
                .is_some_and(|s| s.manifest.id == prepared.manifest.id),
            "待发送文件已改变，请重新确认发送"
        );
        let id = self.sender.create(prepared, peer.peer)?;
        *selection = None;
        Ok(id)
    }

    pub async fn control_transfer(self: &Arc<Self>, id: &str, action: &str) -> Result<()> {
        let t: TransferRecord = self
            .store
            .get(&format!("task:{id}"))?
            .context("任务不存在")?;
        if action == "resume" {
            anyhow::ensure!(
                self.network.pairing.is_paired(&t.peer.device_id),
                "请重新验证设备后继续传输"
            );
            let peer = self
                .network
                .reconnect(&self.device_endpoint(&t.peer.device_id)?)
                .await?;
            self.record_peer(&peer);
            anyhow::ensure!(
                peer.paired && peer.status == "ready",
                "请重新验证设备后继续传输"
            );
        }
        if t.direction == Direction::Send {
            self.sender.control(id, action).await
        } else {
            self.receiver
                .control(id, &t.peer.device_id, action)
                .await
                .map(|_| ())
        }
    }

    pub fn task_details(&self, id: &str) -> Result<TaskDetail> {
        let meta = self.store.history_meta(id)?;
        anyhow::ensure!(!meta.hidden, "这条历史记录已清除");
        let task: TransferRecord = self
            .store
            .get(&format!("task:{id}"))?
            .context("任务不存在")?;
        Ok(TaskDetail {
            id: task.id,
            direction: task.direction,
            state: task.state,
            peer_name: task.peer.device_name,
            peer_address: task.peer.address,
            peer_device_id: task.peer.device_id,
            created_at: task.created_at,
            updated_at: meta.updated_at,
            finished_at: meta.finished_at,
            error: task.error,
            target_dir: if task.direction == Direction::Receive {
                task.target_dir
            } else {
                None
            },
            remote_receipt: task.remote_receipt,
            total_bytes: task.manifest.total_bytes,
            completed_bytes: task.completed_bytes,
            entries: task
                .manifest
                .entries
                .into_iter()
                .map(|e| TaskDetailEntry {
                    id: e.id,
                    relative_path: e.relative_path,
                    kind: e.kind,
                    size: e.size,
                })
                .collect(),
        })
    }

    pub fn clear_history(&self, ids: Option<&[String]>) -> Result<usize> {
        let count = self.store.clear_history(ids)?;
        self.samples.lock().unwrap().clear();
        Ok(count)
    }

    pub fn save_settings(&self, settings: Settings) -> Result<()> {
        self.store.save_settings(&settings)?;
        if !settings.public_ip_enabled {
            *self.public_ip.lock().unwrap() = None;
        }
        Ok(())
    }

    pub async fn refresh_public_ip(&self) -> Result<Option<String>> {
        if !self.store.settings()?.public_ip_enabled {
            *self.public_ip.lock().unwrap() = None;
            return Ok(None);
        }
        let result = async {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?;
            let json: serde_json::Value = client
                .get("https://api.ipify.org?format=json")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let ip = json["ip"]
                .as_str()
                .context("公网地址返回无效")?
                .parse::<std::net::Ipv4Addr>()?;
            Ok::<_, anyhow::Error>(ip.to_string())
        }
        .await;
        let ip = result.ok();
        if self.store.settings()?.public_ip_enabled {
            *self.public_ip.lock().unwrap() = ip.clone();
        }
        Ok(ip)
    }

    pub fn allowed_open_path(&self, requested: Option<String>) -> Result<PathBuf> {
        let path =
            if let Some(p) = requested {
                let tasks: Vec<TransferRecord> = self.store.list("task:")?;
                anyhow::ensure!(
                    tasks.iter().any(|t| t.direction == Direction::Receive
                        && t.target_dir.as_deref() == Some(&p)),
                    "只能打开本机接收任务目录"
                );
                PathBuf::from(p)
            } else {
                PathBuf::from(self.store.settings()?.download_dir)
            };
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    fn task_views(
        &self,
        records: Vec<(TransferRecord, crate::storage::HistoryMeta, u64)>,
    ) -> Vec<TaskView> {
        let mut samples = self.samples.lock().unwrap();
        records
            .into_iter()
            .map(|(t, meta, sequence)| {
                let slot =
                    samples
                        .entry(t.id.clone())
                        .or_insert((Instant::now(), t.completed_bytes, 0.0));
                let elapsed = slot.0.elapsed().as_secs_f64();
                if elapsed >= 1.0 {
                    slot.2 = t.completed_bytes.saturating_sub(slot.1) as f64 / elapsed;
                    slot.0 = Instant::now();
                    slot.1 = t.completed_bytes;
                }
                let speed = if t.state == TransferState::Transferring {
                    if t.direction == Direction::Send {
                        self.sender.speed(&t.id)
                    } else {
                        slot.2
                    }
                } else {
                    0.0
                };
                TaskView {
                    id: t.id,
                    sequence,
                    direction: t.direction,
                    state: t.state,
                    name: t
                        .manifest
                        .entries
                        .first()
                        .map(|e| e.relative_path.clone())
                        .unwrap_or_else(|| "文件传输".into()),
                    peer_name: t.peer.device_name,
                    peer_address: t.peer.address,
                    peer_device_id: t.peer.device_id,
                    total_bytes: t.manifest.total_bytes,
                    completed_bytes: t.completed_bytes,
                    file_count: t
                        .manifest
                        .entries
                        .iter()
                        .filter(|e| e.kind == EntryKind::File)
                        .count(),
                    created_at: t.created_at,
                    updated_at: meta.updated_at,
                    finished_at: meta.finished_at,
                    error: t.error,
                    target_dir: if t.direction == Direction::Receive {
                        t.target_dir
                    } else {
                        None
                    },
                    remote_receipt: t.remote_receipt,
                    speed_bps: speed,
                    eta_seconds: if speed > 0.0 {
                        Some(
                            ((t.manifest.total_bytes.saturating_sub(t.completed_bytes)) as f64
                                / speed)
                                .ceil() as u64,
                        )
                    } else {
                        None
                    },
                }
            })
            .collect()
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let settings = self.store.settings()?;
        let task_snapshot = self.store.visible_tasks_snapshot()?;
        let timeline_sequence = task_snapshot.timeline_sequence;
        let mut records = task_snapshot.tasks;
        records.sort_by_key(|(_, _, sequence)| std::cmp::Reverse(*sequence));
        let tasks = self.task_views(records);
        let states = self.peer_states.lock().unwrap();
        let mut devices: Vec<DeviceView> = self
            .store
            .list::<DeviceRecord>("device:")?
            .into_iter()
            .map(|d| -> Result<DeviceView> {
                let state = states
                    .get(&d.peer.device_id)
                    .filter(|(seen, _)| seen.elapsed() < Duration::from_secs(20))
                    .map(|(_, v)| v);
                let paired = self.network.pairing.is_paired(&d.peer.device_id);
                let latest_text = self
                    .store
                    .chat_messages(&d.peer.device_id, None, 1)?
                    .into_iter()
                    .next();
                let latest_task = tasks
                    .iter()
                    .filter(|t| t.peer_device_id == d.peer.device_id)
                    .max_by_key(|t| t.sequence);
                let (activity, preview) = match (latest_text, latest_task) {
                    (Some(m), t) if t.is_none_or(|t| m.sequence >= t.sequence) => {
                        (m.created_at, m.text.chars().take(80).collect())
                    }
                    (_, Some(t)) => (t.created_at, format!("[文件] {}", t.name)),
                    _ => (d.last_activity, String::new()),
                };
                Ok(DeviceView {
                    peer: d.peer,
                    status: if !paired {
                        "pairing_required".into()
                    } else {
                        state
                            .map(|s| s.status.clone())
                            .unwrap_or_else(|| "unknown".into())
                    },
                    error: state.and_then(|s| s.error.clone()),
                    paired,
                    app_version: state
                        .map(|s| s.app_version.clone())
                        .unwrap_or(d.app_version),
                    last_seen: d.last_seen,
                    last_activity: activity,
                    unread_count: d.unread_count,
                    draft: d.draft,
                    last_message: preview,
                    remote_supported: state.is_some_and(|s| s.remote_supported),
                    remote_authorized: paired && state.is_some_and(|s| s.remote_authorized),
                    chat_supported: state.is_some_and(|s| s.chat_supported),
                })
            })
            .collect::<Result<_>>()?;
        devices.sort_by(|a, b| {
            b.last_activity
                .cmp(&a.last_activity)
                .then_with(|| a.peer.device_name.cmp(&b.peer.device_name))
        });
        drop(states);
        let interfaces = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| !i.is_loopback())
            .filter_map(|i| match i.addr {
                if_addrs::IfAddr::V4(addr) => Some(InterfaceInfo {
                    name: i.name,
                    address: addr.ip.to_string(),
                }),
                _ => None,
            })
            .collect();
        Ok(Snapshot {
            settings,
            identity: self.identity.info(),
            interfaces,
            public_ip: self.public_ip.lock().unwrap().clone(),
            peer: self.peer.lock().unwrap().clone(),
            devices,
            tasks,
            timeline_sequence,
            selection: self
                .selection
                .lock()
                .unwrap()
                .as_ref()
                .map(SelectionView::from),
            preparing: self.preparing.load(Ordering::SeqCst),
            preparation_error: self.preparation_error.lock().unwrap().clone(),
            server_error: self.server_error.lock().unwrap().clone(),
        })
    }
}
