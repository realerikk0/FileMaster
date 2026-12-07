//! Paired-device desktop sessions, gated by the local host switch and OS permissions.
pub mod auth;
mod input;
#[cfg(feature = "desktop")]
pub mod native;
pub mod operations;
mod transport;
pub mod types;

use crate::{identity::Identity, model::PeerEndpoint, storage::Store};
use anyhow::{anyhow, bail, ensure, Context, Result};
use auth::RemoteAuth;
use base64::{engine::general_purpose::STANDARD, Engine};
use input::InputOwnership;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, oneshot, watch};
use types::*;

pub(crate) use transport::router;
pub const MAX_PARTICIPANTS: usize = 4;
const ACTIVE_DURATION: Duration = Duration::from_secs(3);
#[derive(Clone)]
pub(crate) struct RemoteConnection {
    pub device_id: String,
    pub address: SocketAddr,
    // HTTP upgrades must continue consuming the original TLS connection slot.
    pub _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
}

#[cfg(not(feature = "desktop"))]
struct UnavailableDesktop;
#[cfg(not(feature = "desktop"))]
impl DesktopBackend for UnavailableDesktop {
    fn permissions(&self) -> PermissionStatus {
        PermissionStatus {
            supported: false,
            screen_recording: false,
            accessibility: false,
            session_active: false,
            error: Some("此节点不支持原生桌面控制".into()),
        }
    }
    fn request_permissions(&self) -> Result<()> {
        bail!("请在桌面应用中授权")
    }
    fn displays(&self) -> Result<Vec<RemoteDisplay>> {
        bail!("原生桌面不可用")
    }
    fn capture(&self, _: &RemoteDisplay) -> Result<CapturedFrame> {
        bail!("原生桌面不可用")
    }
    fn input(&self, _: &RemoteInput, _: &RemoteDisplay) -> Result<()> {
        bail!("原生桌面不可用")
    }
    fn release_all(&self) {}
    fn clipboard_get(&self) -> Result<String> {
        bail!("原生桌面不可用")
    }
    fn clipboard_set(&self, _: &str) -> Result<()> {
        bail!("原生桌面不可用")
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SessionGrant {
    #[serde(default)]
    generation: String,
    #[serde(default)]
    operation_version: u32,
    id: String,
    token: String,
    displays: Vec<RemoteDisplay>,
    display_id: String,
    revision: u64,
}
struct SessionData {
    displays: Vec<RemoteDisplay>,
    display_id: String,
    revision: u64,
    frames_attached: bool,
    control_attached: bool,
    heartbeat: Instant,
    last_activity: Option<Instant>,
    collaboration: bool,
    participants: Vec<RemoteParticipant>,
    notice: Option<String>,
}
pub(crate) struct Session {
    generation: String,
    operation_version: u32,
    id: String,
    token: String,
    role: &'static str,
    peer: PeerEndpoint,
    // Controller-only: preserve the authenticated HTTP pool used to create this
    // session. It is never shared with a different peer or session generation.
    operation_client: Option<reqwest::Client>,
    started_at: u64,
    data: Mutex<SessionData>,
    cancel: watch::Sender<bool>,
    latest: Mutex<Option<Vec<u8>>>,
    outbound: mpsc::Sender<ControlMessage>,
    host_rx: Mutex<Option<mpsc::Receiver<ControlMessage>>>,
    terminal_reason: Mutex<Option<String>>,
    clipboard: Mutex<HashMap<String, oneshot::Sender<Result<String>>>>,
}
impl Session {
    fn view(&self, participants: &[RemoteParticipant]) -> RemoteSessionView {
        let d = self.data.lock().unwrap();
        RemoteSessionView {
            session_generation: self.generation.clone(),
            operation_version: self.operation_version,
            id: self.id.clone(),
            role: self.role.into(),
            peer_name: self.peer.device_name.clone(),
            peer_device_id: self.peer.device_id.clone(),
            peer_address: self.peer.address.clone(),
            displays: d.displays.clone(),
            display_id: d.display_id.clone(),
            state: if d.frames_attached && d.control_attached {
                "active"
            } else {
                "connecting"
            }
            .into(),
            started_at: self.started_at,
            collaboration: self.role == "host" || d.collaboration,
            participants: if self.role == "host" {
                participants.to_vec()
            } else {
                d.participants.clone()
            },
            notice: d.notice.clone(),
        }
    }
    fn selected(&self) -> Result<(RemoteDisplay, u64)> {
        let d = self.data.lock().unwrap();
        Ok((
            d.displays
                .iter()
                .find(|x| x.id == d.display_id)
                .cloned()
                .context("显示器已断开")?,
            d.revision,
        ))
    }
}
struct ManagerState {
    enabled: bool,
    sessions: Vec<Arc<Session>>,
    error: Option<String>,
    closing: usize,
    stopping: bool,
    input_fault: bool,
}
pub struct RemoteManager {
    identity: Arc<Identity>,
    store: Arc<Store>,
    backend: Arc<dyn DesktopBackend>,
    state: Mutex<ManagerState>,
    lifecycle: tokio::sync::Mutex<()>,
    input_gate: tokio::sync::Mutex<()>,
    inputs: Mutex<InputOwnership>,
    participants: watch::Sender<Vec<RemoteParticipant>>,
    captures: tokio::sync::Mutex<HashMap<String, CachedCapture>>,
    operations: operations::OperationState,
    manual_release_revision: std::sync::atomic::AtomicU64,
    manual_recovery_required: std::sync::atomic::AtomicBool,
}
struct CachedCapture {
    display: RemoteDisplay,
    captured_at: Instant,
    captured_unix_ms: u64,
    frame: Arc<CapturedFrame>,
}
impl RemoteManager {
    pub fn new(identity: Arc<Identity>, store: Arc<Store>) -> Arc<Self> {
        #[cfg(feature = "desktop")]
        let backend = native::create();
        #[cfg(not(feature = "desktop"))]
        let backend: Arc<dyn DesktopBackend> = Arc::new(UnavailableDesktop);
        let auth = RemoteAuth::new(
            identity.device_id.clone(),
            Arc::new(auth::MemorySecretStore::default()),
        );
        Self::with_backend(identity, store, backend, auth)
    }
    pub fn with_backend(
        identity: Arc<Identity>,
        store: Arc<Store>,
        backend: Arc<dyn DesktopBackend>,
        _auth: RemoteAuth,
    ) -> Arc<Self> {
        let enabled = store
            .get::<bool>("remote:enabled")
            .ok()
            .flatten()
            .unwrap_or(false);
        let manual_recovery_required = store
            .get::<bool>("operation:manual_input_uncertain")
            .map(|v| v.unwrap_or(false))
            .unwrap_or(true);
        let operations = operations::OperationState::new(store.clone());
        Arc::new(Self {
            operations,
            manual_release_revision: std::sync::atomic::AtomicU64::new(0),
            manual_recovery_required: std::sync::atomic::AtomicBool::new(manual_recovery_required),
            identity,
            store,
            backend,
            state: Mutex::new(ManagerState {
                enabled,
                sessions: Vec::new(),
                error: None,
                closing: 0,
                stopping: false,
                input_fault: false,
            }),
            lifecycle: tokio::sync::Mutex::new(()),
            input_gate: tokio::sync::Mutex::new(()),
            inputs: Mutex::new(InputOwnership::default()),
            participants: watch::channel(Vec::new()).0,
            captures: tokio::sync::Mutex::new(HashMap::new()),
        })
    }
    fn can_host(state: &ManagerState, device_id: &str) -> Result<()> {
        ensure!(
            state.closing == 0 && !state.input_fault,
            "远控会话正在清理，请稍后重试"
        );
        ensure!(
            state.sessions.iter().all(|session| session.role == "host"),
            "本机正在控制其他电脑"
        );
        ensure!(
            !state
                .sessions
                .iter()
                .any(|session| session.peer.device_id == device_id),
            "此设备已有远控会话"
        );
        ensure!(
            state.sessions.len() < MAX_PARTICIPANTS,
            "协作人数已达上限（4 人）"
        );
        Ok(())
    }
    fn participants_locked(state: &ManagerState) -> Vec<RemoteParticipant> {
        state
            .sessions
            .iter()
            .filter(|session| session.role == "host")
            .map(|session| {
                let data = session.data.lock().unwrap();
                RemoteParticipant {
                    id: session.peer.device_id.clone(),
                    name: session.peer.device_name.clone(),
                    address: session.peer.address.clone(),
                    active: data
                        .last_activity
                        .is_some_and(|last| last.elapsed() < ACTIVE_DURATION),
                }
            })
            .collect()
    }
    fn publish_participants(&self) {
        let state = self.state.lock().unwrap();
        let participants = Self::participants_locked(&state);
        self.participants.send_if_modified(|previous| {
            if *previous == participants {
                false
            } else {
                *previous = participants;
                true
            }
        });
    }
    fn mark_activity(&self, session: &Session) {
        session.data.lock().unwrap().last_activity = Some(Instant::now());
        self.publish_participants();
    }
    async fn release_session_inputs_locked(&self, session: &Session) -> Result<()> {
        let events = self.inputs.lock().unwrap().release(&session.id);
        if events.is_empty() {
            return Ok(());
        }
        let (display, _) = session.selected()?;
        let backend = self.backend.clone();
        let result = blocking(move || {
            let mut failure = None;
            for event in events {
                if let Err(error) = backend.input(&event, &display) {
                    failure = Some(error);
                }
            }
            failure.map_or(Ok(()), Err)
        })
        .await;
        if result.is_err() {
            self.state.lock().unwrap().input_fault = true;
            self.manual_recovery_required
                .store(true, std::sync::atomic::Ordering::Release);
        } else {
            self.confirm_manual_releases()?;
        }
        result
    }
    fn confirm_manual_releases(&self) -> Result<()> {
        if !self
            .manual_recovery_required
            .load(std::sync::atomic::Ordering::Acquire)
            && !self.state.lock().unwrap().input_fault
            && self.inputs.lock().unwrap().is_empty()
        {
            self.store.put("operation:manual_input_uncertain", &false)?;
        }
        Ok(())
    }
    // Called under input_gate. A native watchdog release invalidates the input
    // state of every collaborator, so invalidate their queued frame revisions
    // before accepting further input. Existing viewers release their local keys
    // when the next frame with the new revision arrives.
    fn reconcile_manual_release(&self) -> Result<bool> {
        let revision = self.backend.manual_release_revision();
        if self
            .manual_release_revision
            .load(std::sync::atomic::Ordering::Acquire)
            == revision
        {
            return Ok(false);
        }
        let sessions: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .sessions
            .iter()
            .filter(|s| s.role == "host")
            .cloned()
            .collect();
        self.inputs.lock().unwrap().clear();
        self.backend.acknowledge_manual_release(revision);
        self.manual_release_revision
            .store(revision, std::sync::atomic::Ordering::Release);
        if let Err(error) = self.confirm_manual_releases() {
            self.state.lock().unwrap().input_fault = true;
            for affected in &sessions {
                Self::cancel_session(affected, Some("输入状态同步失败，会话已安全结束".into()));
            }
            return Err(error);
        }
        if sessions
            .iter()
            .any(|s| s.data.lock().unwrap().revision == u64::MAX)
        {
            for affected in &sessions {
                Self::cancel_session(affected, Some("输入状态同步失败，会话已安全结束".into()));
            }
            anyhow::bail!("显示器版本已用尽，会话已安全结束");
        }
        for session in &sessions {
            let message = {
                let mut data = session.data.lock().unwrap();
                data.revision = data.revision.checked_add(1).context("显示器版本已用尽")?;
                session.latest.lock().unwrap().take();
                ControlMessage::Metadata {
                    displays: data.displays.clone(),
                    display_id: data.display_id.clone(),
                    revision: data.revision,
                }
            };
            if session.outbound.try_send(message).is_err() {
                // Other sessions must not continue with old input ownership if
                // any collaborator cannot be told about the invalidation.
                for affected in &sessions {
                    Self::cancel_session(affected, Some("输入状态同步失败，会话已安全结束".into()));
                }
                anyhow::bail!("输入状态同步失败，会话已安全结束");
            }
        }
        Ok(true)
    }
    async fn inject_locked(
        &self,
        session: &Session,
        input: &RemoteInput,
        display: RemoteDisplay,
    ) -> Result<()> {
        if matches!(
            input,
            RemoteInput::Key { down: true, .. } | RemoteInput::PointerButton { down: true, .. }
        ) && self.inputs.lock().unwrap().is_empty()
        {
            self.store.put("operation:manual_input_uncertain", &true)?;
        }
        let events = self.inputs.lock().unwrap().apply(&session.id, input)?;
        let backend = self.backend.clone();
        let releasing = events.iter().any(|event| {
            matches!(
                event,
                RemoteInput::Key { down: false, .. }
                    | RemoteInput::PointerButton { down: false, .. }
            )
        });
        let result = blocking(move || {
            for event in events {
                backend.input(&event, &display)?;
            }
            Ok(())
        })
        .await;
        let unknown = result.as_ref().err().is_some_and(|error| {
            error
                .chain()
                .any(|cause| cause.to_string().starts_with("input_state_unknown:"))
        });
        if result.is_err() && (releasing || unknown) {
            self.state.lock().unwrap().input_fault = true;
            self.manual_recovery_required
                .store(true, std::sync::atomic::Ordering::Release);
            // Even pointer movement can reveal a prior native release failure;
            // retain the recovery requirement across a process restart.
            self.store.put("operation:manual_input_uncertain", &true)?;
        }
        if releasing && result.is_ok() {
            self.confirm_manual_releases()?;
        }
        result
    }
    async fn capture_shared(&self, display: RemoteDisplay) -> Result<Arc<CapturedFrame>> {
        Ok(self.capture_snapshot(display).await?.0)
    }
    async fn capture_snapshot(
        &self,
        display: RemoteDisplay,
    ) -> Result<(Arc<CapturedFrame>, u64, Instant)> {
        ensure!(
            self.backend.permissions().ready(),
            "屏幕权限被撤销或桌面已锁定"
        );
        let mut captures = self.captures.lock().await;
        if let Some(cached) = captures.get(&display.id) {
            if cached.display == display && cached.captured_at.elapsed() < Duration::from_millis(67)
            {
                return Ok((
                    cached.frame.clone(),
                    cached.captured_unix_ms,
                    cached.captured_at,
                ));
            }
        }
        let backend = self.backend.clone();
        let target = display.clone();
        let captured_at = Instant::now();
        let captured_unix_ms = operations::now_ms();
        let frame = Arc::new(blocking(move || backend.capture(&target)).await?);
        ensure!(
            frame.jpeg.len() <= MAX_FRAME_BYTES
                && frame.width > 0
                && frame.height > 0
                && frame.width <= 1920
                && frame.height <= 1080,
            "捕获画面超出限制"
        );
        if captures.len() >= MAX_PARTICIPANTS && !captures.contains_key(&display.id) {
            if let Some(oldest) = captures
                .iter()
                .min_by_key(|(_, entry)| entry.captured_at)
                .map(|(id, _)| id.clone())
            {
                captures.remove(&oldest);
            }
        }
        captures.insert(
            display.id.clone(),
            CachedCapture {
                display,
                captured_at,
                captured_unix_ms,
                frame: frame.clone(),
            },
        );
        Ok((frame, captured_unix_ms, captured_at))
    }
    pub fn status(&self) -> RemoteStatus {
        let permissions = self.backend.permissions();
        let s = self.state.lock().unwrap();
        let participants = Self::participants_locked(&s);
        let sessions: Vec<_> = s
            .sessions
            .iter()
            .map(|session| session.view(&participants))
            .collect();
        RemoteStatus {
            enabled: s.enabled && !s.stopping,
            configured: true,
            available: permissions.supported,
            permissions,
            session: sessions.first().cloned(),
            sessions,
            max_participants: MAX_PARTICIPANTS,
            error: s.error.clone(),
        }
    }
    pub async fn set_enabled(&self, enabled: bool) -> Result<()> {
        let _guard = self.lifecycle.lock().await;
        ensure!(!self.state.lock().unwrap().stopping, "远控服务正在退出");
        if !enabled {
            // Revocation must succeed even when SQLite cannot save preferences.
            // Persist only after the live session and pending proofs are revoked.
            {
                let mut state = self.state.lock().unwrap();
                state.enabled = false;
                state.error = None;
            }
            self.end(None, Some("本机远控已关闭".into())).await;
            if let Err(error) = self.store.put("remote:enabled", &false) {
                let message = "本机远控已关闭，但无法保存开关状态；重启后请重新确认";
                self.state.lock().unwrap().error = Some(message.into());
                return Err(error.context(message));
            }
            return Ok(());
        }
        if enabled {
            let permissions = self.backend.permissions();
            ensure!(
                permissions.ready(),
                "{}",
                permissions
                    .error
                    .unwrap_or_else(|| "请完成屏幕录制和辅助功能授权".into())
            );
        }
        self.store.put("remote:enabled", &enabled)?;
        {
            let mut s = self.state.lock().unwrap();
            s.enabled = enabled;
            s.error = None;
        }
        Ok(())
    }
    pub async fn request_permissions(self: &Arc<Self>) -> Result<()> {
        let backend = self.backend.clone();
        blocking(move || backend.request_permissions()).await
    }
    pub(crate) async fn create_paired_session(
        self: &Arc<Self>,
        connection: &RemoteConnection,
        device_name: Option<String>,
    ) -> Result<SessionGrant> {
        let _guard = self.lifecycle.lock().await;
        {
            let s = self.state.lock().unwrap();
            ensure!(!s.stopping && s.enabled, "远控已关闭");
            Self::can_host(&s, &connection.device_id)?;
        }
        crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &connection.device_id,
        )?;
        ensure!(self.backend.permissions().ready(), "被控桌面当前不可用");
        let backend = self.backend.clone();
        let displays = blocking(move || backend.displays()).await?;
        validate_displays(&displays)?;
        let display_id = displays
            .iter()
            .find(|d| d.is_primary)
            .unwrap_or(&displays[0])
            .id
            .clone();
        let mut peer = self
            .store
            .list::<PeerEndpoint>("known:")?
            .into_iter()
            .find(|x| x.device_id == connection.device_id)
            .unwrap_or(PeerEndpoint {
                address: connection.address.ip().to_string(),
                device_id: connection.device_id.clone(),
                fingerprint: connection.device_id.clone(),
                device_name: "远程设备".into(),
            });
        peer.address = connection.address.ip().to_string();
        if let Some(name) = device_name {
            peer.device_name = sanitize_name(&name);
        }
        peer.device_name = sanitize_name(&peer.device_name);
        let mut token = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut token);
        let grant = SessionGrant {
            generation: uuid::Uuid::new_v4().to_string(),
            operation_version: 1,
            id: uuid::Uuid::new_v4().to_string(),
            token: hex::encode(token),
            displays,
            display_id,
            revision: 1,
        };
        crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &connection.device_id,
        )?;
        let (session, rx) = self.install_session("host", peer, &grant, None)?;
        *session.host_rx.lock().unwrap() = Some(rx);
        self.watchdog(session);
        Ok(grant)
    }
    fn install_session(
        &self,
        role: &'static str,
        peer: PeerEndpoint,
        g: &SessionGrant,
        operation_client: Option<reqwest::Client>,
    ) -> Result<(Arc<Session>, mpsc::Receiver<ControlMessage>)> {
        ensure!(
            (role == "controller") == operation_client.is_some(),
            "invalid session HTTP client ownership"
        );
        let mut s = self.state.lock().unwrap();
        ensure!(!s.stopping, "远控服务正在退出");
        if role == "host" {
            Self::can_host(&s, &peer.device_id)?;
        } else {
            ensure!(s.sessions.is_empty() && s.closing == 0, "本机已有远控会话");
        }
        let (cancel, _) = watch::channel(false);
        let (tx, rx) = mpsc::channel(128);
        let session = Arc::new(Session {
            generation: g.generation.clone(),
            operation_version: g.operation_version,
            id: g.id.clone(),
            token: g.token.clone(),
            role,
            peer,
            operation_client,
            started_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            data: Mutex::new(SessionData {
                displays: g.displays.clone(),
                display_id: g.display_id.clone(),
                revision: g.revision,
                frames_attached: false,
                control_attached: false,
                heartbeat: Instant::now(),
                last_activity: None,
                collaboration: false,
                participants: Vec::new(),
                notice: None,
            }),
            cancel,
            latest: Mutex::new(None),
            outbound: tx,
            host_rx: Mutex::new(None),
            terminal_reason: Mutex::new(None),
            clipboard: Mutex::new(HashMap::new()),
        });
        s.sessions.push(session.clone());
        s.error = None;
        drop(s);
        self.publish_participants();
        Ok((session, rx))
    }
    fn session(&self, id: &str) -> Result<Arc<Session>> {
        self.state
            .lock()
            .unwrap()
            .sessions
            .iter()
            .find(|x| x.id == id)
            .cloned()
            .context("远控会话已结束")
    }
    fn active(&self, session: &Session) -> bool {
        self.session(&session.id).is_ok()
            && !*session.cancel.borrow()
            && crate::pairing::ensure_remote_authorized(
                &self.store,
                &self.identity.device_id,
                &session.peer.device_id,
            )
            .is_ok()
    }
    pub async fn revoke_peer(&self, peer_id: &str) {
        let _guard = self.lifecycle.lock().await;
        let ids: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .sessions
            .iter()
            .filter(|s| s.peer.device_id == peer_id)
            .map(|s| s.id.clone())
            .collect();
        for id in ids {
            self.end(Some(&id), Some("设备配对已解除".into())).await;
        }
    }
    pub async fn end(&self, id: Option<&str>, reason: Option<String>) {
        let old = {
            let mut state = self.state.lock().unwrap();
            let mut removed = Vec::new();
            state.sessions.retain(|session| {
                if id.is_none_or(|id| id == session.id) {
                    removed.push(session.clone());
                    false
                } else {
                    true
                }
            });
            if removed.is_empty() {
                return;
            }
            state.closing += 1;
            state.error = reason.clone();
            removed
        };
        for session in &old {
            self.revoke_automation(Some(&session.id), "disconnected");
            self.operations.ledger.event(&session.id, "disconnected");
            Self::cancel_session(session, reason.clone());
        }
        self.publish_participants();
        if old.iter().any(|session| session.role == "host") {
            let _gate = self.input_gate.lock().await;
            let mut release_failed = false;
            for session in &old {
                if session.role == "host"
                    && self.release_session_inputs_locked(session).await.is_err()
                {
                    release_failed = true;
                }
            }
            // A failed native release cannot safely preserve another participant's
            // held inputs. Cancel all remaining hosts, then force native cleanup.
            let any_hosts = if release_failed || self.state.lock().unwrap().input_fault {
                let remaining = {
                    let mut state = self.state.lock().unwrap();
                    std::mem::take(&mut state.sessions)
                };
                for session in remaining {
                    Self::cancel_session(
                        &session,
                        Some("原生输入释放失败，协作会话已安全结束".into()),
                    );
                }
                self.publish_participants();
                false
            } else {
                self.state
                    .lock()
                    .unwrap()
                    .sessions
                    .iter()
                    .any(|session| session.role == "host")
            };
            if !any_hosts {
                self.inputs.lock().unwrap().clear();
                self.captures.lock().await.clear();
                let backend = self.backend.clone();
                let _ = blocking(move || {
                    backend.release_all();
                    Ok(())
                })
                .await;
                self.state.lock().unwrap().input_fault = false;
            }
        }
        self.state.lock().unwrap().closing -= 1;
    }
    fn cancel_session(session: &Session, reason: Option<String>) {
        *session.terminal_reason.lock().unwrap() = reason.clone();
        let _ = session
            .outbound
            .try_send(
                reason.map_or(ControlMessage::End, |message| ControlMessage::Error {
                    message,
                }),
            );
        session.cancel.send_replace(true);
        session.clipboard.lock().unwrap().clear();
        session.latest.lock().unwrap().take();
    }
    /// Stop admission before waiting for an in-flight connect/authentication.
    /// The stored unattended-access preference survives normal process exit.
    pub async fn shutdown_async(&self) {
        self.state.lock().unwrap().stopping = true;
        self.end(None, Some("对方已退出 FileMaster".into())).await;
        // An OS credential prompt may hold lifecycle for an arbitrary time.
        // Cancel the live desktop before waiting for that local operation.
        let _guard = self.lifecycle.lock().await;
        self.end(None, Some("对方已退出 FileMaster".into())).await;
        let _gate = self.input_gate.lock().await;
        let backend = self.backend.clone();
        let _ = blocking(move || {
            backend.release_all();
            Ok(())
        })
        .await;
    }
    /// Last-resort synchronous cleanup for process teardown and test guards.
    pub fn shutdown(&self) {
        let sessions = {
            let mut state = self.state.lock().unwrap();
            state.stopping = true;
            std::mem::take(&mut state.sessions)
        };
        for session in sessions {
            Self::cancel_session(&session, Some("对方已退出 FileMaster".into()));
        }
        self.publish_participants();
        self.inputs.lock().unwrap().clear();
        self.backend.release_all();
    }
    fn watchdog(self: &Arc<Self>, session: Arc<Session>) {
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut cancelled = session.cancel.subscribe();
            loop {
                tokio::select! { _=cancelled.wait_for(|closed| *closed)=>break, _=tokio::time::sleep(Duration::from_secs(1))=>{} }
                let Some(manager) = manager.upgrade() else {
                    break;
                };
                let expired =
                    session.data.lock().unwrap().heartbeat.elapsed() > Duration::from_secs(10);
                let unavailable = session.role == "host" && !manager.backend.permissions().ready();
                manager.publish_participants();
                if session.role == "host" && session.operation_version >= 1 && !unavailable {
                    let backend = manager.backend.clone();
                    if let Ok(Ok(observed)) = tokio::time::timeout(
                        Duration::from_millis(500),
                        blocking(move || backend.operation("window_state", &serde_json::json!({}))),
                    )
                    .await
                    {
                        manager.observe_focus(&session.id, &observed);
                    }
                }
                let revoked = crate::pairing::ensure_remote_authorized(
                    &manager.store,
                    &manager.identity.device_id,
                    &session.peer.device_id,
                )
                .is_err();
                if expired || unavailable || revoked {
                    manager
                        .end(
                            if unavailable { None } else { Some(&session.id) },
                            Some(
                                if revoked {
                                    "设备配对已解除"
                                } else if expired {
                                    "远控连接超时"
                                } else {
                                    "屏幕权限被撤销或桌面已锁定"
                                }
                                .into(),
                            ),
                        )
                        .await;
                    break;
                }
            }
        });
    }
    pub async fn connect(self: &Arc<Self>, peer: PeerEndpoint) -> Result<String> {
        crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &peer.device_id,
        )?;
        let _guard = self.lifecycle.lock().await;
        {
            let state = self.state.lock().unwrap();
            ensure!(!state.stopping, "远控服务正在退出");
            ensure!(
                state.sessions.is_empty() && state.closing == 0,
                "本机已有远控会话"
            );
        }
        let client = self.client(&peer)?;
        let grant: SessionGrant = read_json(
            client
                .post(format!("https://{}/v2/remote/sessions", peer.address))
                .header(
                    "x-filemaster-device-name",
                    STANDARD.encode(sanitize_name(&self.store.settings()?.device_name)),
                )
                .json(&serde_json::json!({}))
                .send()
                .await?,
        )
        .await?;
        ensure!(
            uuid::Uuid::parse_str(&grant.id).is_ok()
                && grant.token.len() == 64
                && hex::decode(&grant.token).is_ok(),
            "远端会话响应无效"
        );
        validate_displays(&grant.displays)?;
        ensure!(
            grant.displays.iter().any(|d| d.id == grant.display_id),
            "远端显示器无效"
        );
        crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &peer.device_id,
        )?;
        let (session, rx) =
            match self.install_session("controller", peer.clone(), &grant, Some(client.clone())) {
                Ok(installed) => installed,
                Err(error) => {
                    let _ = client
                        .post(format!(
                            "https://{}/v2/remote/sessions/{}/end",
                            peer.address, grant.id
                        ))
                        .timeout(Duration::from_secs(2))
                        .bearer_auth(&grant.token)
                        .send()
                        .await;
                    return Err(error);
                }
            };
        // Both streams must be established before the viewer is reported ready.
        match self.open_streams(session.clone(), rx).await {
            Ok(()) => {
                self.watchdog(session.clone());
                Ok(session.id.clone())
            }
            Err(error) => {
                let _ = client
                    .post(format!(
                        "https://{}/v2/remote/sessions/{}/end",
                        session.peer.address, session.id
                    ))
                    .bearer_auth(&session.token)
                    .send()
                    .await;
                self.end(Some(&session.id), Some(format!("连接远控失败：{error:#}")))
                    .await;
                Err(error)
            }
        }
    }
    fn client(&self, peer: &PeerEndpoint) -> Result<reqwest::Client> {
        crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &peer.device_id,
        )?;
        Ok(reqwest::Client::builder()
            .use_preconfigured_tls(
                self.identity
                    .client_config(Some(peer.device_id.clone()), Arc::new(Mutex::new(None)))?,
            )
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            // An uncertain operation result must be queried, never replayed by
            // an HTTP retry policy. Connection pooling does not change that rule.
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()?)
    }
    pub async fn disconnect(&self, id: Option<&str>) {
        let session = self
            .state
            .lock()
            .unwrap()
            .sessions
            .iter()
            .find(|s| s.role == "controller" && id.is_none_or(|x| x == s.id))
            .cloned();
        self.end(id, None).await;
        if let Some(s) = session.filter(|s| s.role == "controller") {
            if let Ok(client) = self.client(&s.peer) {
                let _ = client
                    .post(format!(
                        "https://{}/v2/remote/sessions/{}/end",
                        s.peer.address, s.id
                    ))
                    .timeout(Duration::from_secs(2))
                    .bearer_auth(&s.token)
                    .send()
                    .await;
            }
        }
    }
    pub async fn input(&self, id: &str, input: RemoteInput, revision: Option<u64>) -> Result<()> {
        input.validate()?;
        let session = self.session(id)?;
        ensure!(self.active(&session), "设备配对已解除或会话已结束");
        ensure!(session.role == "controller", "此会话不是控制端");
        let current = {
            let mut data = session.data.lock().unwrap();
            if matches!(input, RemoteInput::Paste) {
                data.notice = None;
            }
            data.revision
        };
        // Events carry the revision of the frame the user actually saw, even
        // while queued in the viewer. Never relabel an old click as current.
        if !matches!(input, RemoteInput::ReleaseAll) && revision != Some(current) {
            ensure!(
                !matches!(input, RemoteInput::Paste),
                "显示器布局已变化，请等待新画面后重新粘贴"
            );
            return Ok(());
        }
        let revision = revision.unwrap_or(current);
        let pointer = matches!(input, RemoteInput::PointerMove { .. });
        if session
            .outbound
            .try_send(ControlMessage::Input { input, revision })
            .is_err()
            && !pointer
        {
            self.end(Some(id), Some("输入队列拥堵，会话已安全断开".into()))
                .await;
            bail!("输入队列拥堵，请重新连接");
        }
        Ok(())
    }
    pub async fn select_display(&self, id: &str, display_id: String) -> Result<()> {
        let session = self.session(id)?;
        ensure!(self.active(&session), "设备配对已解除或会话已结束");
        ensure!(session.role == "controller", "此会话不是控制端");
        ensure!(
            session
                .data
                .lock()
                .unwrap()
                .displays
                .iter()
                .any(|d| d.id == display_id),
            "显示器不存在"
        );
        let before_revision = {
            let data = session.data.lock().unwrap();
            if data.display_id == display_id {
                return Ok(());
            }
            data.revision
        };
        session
            .outbound
            .try_send(ControlMessage::SelectDisplay {
                id: display_id.clone(),
            })
            .context("远控控制队列拥堵")?;
        let acknowledged = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                ensure!(self.active(&session), "远控会话已结束");
                {
                    let data = session.data.lock().unwrap();
                    if data.display_id == display_id {
                        return Ok::<_, anyhow::Error>(());
                    }
                    if data.revision > before_revision
                        && !data.displays.iter().any(|display| display.id == display_id)
                    {
                        bail!("所选显示器已断开，已切换到可用显示器");
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if acknowledged.is_err() {
            self.end(Some(id), Some("切换显示器超时".into())).await;
        }
        acknowledged.context("切换显示器超时")?
    }
    pub fn frame(&self, id: &str) -> Result<Vec<u8>> {
        let session = self.session(id)?;
        ensure!(self.active(&session), "设备配对已解除或会话已结束");
        ensure!(session.role == "controller", "此会话没有远端画面");
        let frame = session.latest.lock().unwrap().clone().unwrap_or_default();
        Ok(frame)
    }
    pub async fn clipboard(&self, id: &str, text: Option<String>) -> Result<String> {
        if let Some(text) = &text {
            ensure!(
                text.len() <= MAX_CLIPBOARD_BYTES,
                "剪贴板文字不能超过64 KiB"
            );
        }
        let session = self.session(id)?;
        ensure!(self.active(&session), "设备配对已解除或会话已结束");
        ensure!(session.role == "controller", "此会话不是控制端");
        let request_id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = session.clipboard.lock().unwrap();
            ensure!(pending.len() < 4, "剪贴板操作正在进行");
            pending.insert(request_id.clone(), tx);
        }
        let message = if let Some(text) = text {
            ControlMessage::ClipboardSet {
                request_id: request_id.clone(),
                text,
            }
        } else {
            ControlMessage::ClipboardGet {
                request_id: request_id.clone(),
            }
        };
        if session.outbound.try_send(message).is_err() {
            session.clipboard.lock().unwrap().remove(&request_id);
            bail!("远控控制队列拥堵");
        }
        let result = tokio::time::timeout(Duration::from_secs(8), rx).await;
        session.clipboard.lock().unwrap().remove(&request_id);
        result
            .context("剪贴板请求超时")?
            .context("远控连接已断开")?
    }
    /// Called with input_gate held: layout changes and input injection share
    /// one ordering boundary. Publish metadata before permitting new input.
    async fn refresh_displays_locked(
        &self,
        session: &Session,
        requested: Option<&str>,
    ) -> Result<bool> {
        ensure!(self.active(session), "会话已结束");
        let backend = self.backend.clone();
        let displays = blocking(move || backend.displays()).await?;
        validate_displays(&displays)?;
        ensure!(self.active(session), "会话已结束");
        let selected = {
            let d = session.data.lock().unwrap();
            requested
                .filter(|id| displays.iter().any(|display| display.id == *id))
                .or_else(|| {
                    displays
                        .iter()
                        .find(|display| display.id == d.display_id)
                        .map(|display| display.id.as_str())
                })
                .unwrap_or_else(|| {
                    displays
                        .iter()
                        .find(|display| display.is_primary)
                        .unwrap_or(&displays[0])
                        .id
                        .as_str()
                })
                .to_owned()
        };
        {
            let data = session.data.lock().unwrap();
            if data.displays == displays && data.display_id == selected {
                return Ok(false);
            }
        }
        self.release_session_inputs_locked(session).await?;
        ensure!(self.active(session), "会话已结束");
        let message = {
            let mut d = session.data.lock().unwrap();
            d.revision = d.revision.checked_add(1).context("显示器版本已用尽")?;
            d.displays = displays.clone();
            d.display_id = selected.clone();
            session.latest.lock().unwrap().take();
            ControlMessage::Metadata {
                displays,
                display_id: selected,
                revision: d.revision,
            }
        };
        self.operations.ledger.event(&session.id, "display_changed");
        // Never discard layout messages. A saturated channel must close the
        // session safely rather than leave either endpoint using stale geometry.
        session
            .outbound
            .try_send(message)
            .context("显示器信息队列拥堵，会话已安全结束")?;
        Ok(true)
    }
    async fn refresh_displays(&self, session: &Session) -> Result<bool> {
        let _gate = self.input_gate.lock().await;
        self.refresh_displays_locked(session, None).await
    }
    async fn host_control(
        &self,
        session: &Session,
        message: ControlMessage,
    ) -> Result<Option<ControlMessage>> {
        ensure!(self.active(session), "会话已结束");
        match message {
            ControlMessage::Heartbeat => {
                session.data.lock().unwrap().heartbeat = Instant::now();
                Ok(Some(ControlMessage::Pong))
            }
            ControlMessage::Input { input, revision } => {
                input.validate()?;
                if !matches!(input, RemoteInput::ReleaseAll) {
                    self.revoke_automation(None, "human_takeover");
                }
                let _gate = self.input_gate.lock().await;
                self.reconcile_manual_release()?;
                ensure!(self.active(session), "会话已结束");
                if !matches!(input, RemoteInput::ReleaseAll) {
                    self.refresh_displays_locked(session, None).await?;
                }
                let (display, current) = session.selected()?;
                if current != revision && !matches!(input, RemoteInput::ReleaseAll) {
                    return Ok(None);
                }
                ensure!(
                    self.backend.permissions().ready(),
                    "屏幕权限被撤销或桌面已锁定"
                );
                ensure!(!self.state.lock().unwrap().input_fault, "原生输入正在清理");
                ensure!(
                    !self
                        .manual_recovery_required
                        .load(std::sync::atomic::Ordering::Acquire)
                        && !self
                            .store
                            .get::<bool>("operation:input_uncertain")?
                            .unwrap_or(false),
                    "input_state_unknown: 请在被控端人工确认键鼠恢复"
                );
                if matches!(input, RemoteInput::ReleaseAll) {
                    self.release_session_inputs_locked(session).await?;
                    return Ok(None);
                }
                if matches!(input, RemoteInput::Paste) {
                    if self.inputs.lock().unwrap().has_other_owners(&session.id) {
                        let message = "其他协作者正在按键或拖动，请稍后粘贴".to_owned();
                        let mut data = session.data.lock().unwrap();
                        data.notice = Some(message.clone());
                        return Ok(data
                            .collaboration
                            .then_some(ControlMessage::Notice { message }));
                    }
                    session.data.lock().unwrap().notice = None;
                    self.release_session_inputs_locked(session).await?;
                    let modifier = if cfg!(target_os = "macos") {
                        "MetaLeft"
                    } else {
                        "ControlLeft"
                    };
                    let mut result = Ok(());
                    for (code, down) in [
                        (modifier, true),
                        ("KeyV", true),
                        ("KeyV", false),
                        (modifier, false),
                    ] {
                        if let Err(error) = self
                            .inject_locked(
                                session,
                                &RemoteInput::Key {
                                    code: code.into(),
                                    down,
                                },
                                display.clone(),
                            )
                            .await
                        {
                            result = Err(error);
                            break;
                        }
                    }
                    self.release_session_inputs_locked(session).await?;
                    result?;
                    self.mark_activity(session);
                    return Ok(None);
                }
                if let Err(error) = self.inject_locked(session, &input, display).await {
                    // An uncertain or failed release must not be hidden by a
                    // concurrent display change.
                    if self.state.lock().unwrap().input_fault {
                        return Err(error);
                    }
                    // A confirmed watchdog release is recoverable. Its revision
                    // invalidates all queued inputs before this session continues.
                    if error.to_string().starts_with("control_busy:")
                        && self.backend.manual_release_revision()
                            != self
                                .manual_release_revision
                                .load(std::sync::atomic::Ordering::Acquire)
                        && !self.state.lock().unwrap().input_fault
                    {
                        self.reconcile_manual_release()?;
                        return Ok(None);
                    }
                    // Native APIs also recheck geometry. Recover the affected
                    // participant's mapping before permitting another input.
                    if !self.refresh_displays_locked(session, None).await? {
                        return Err(error);
                    }
                } else if !matches!(input, RemoteInput::ReleaseAll) {
                    self.mark_activity(session);
                }
                Ok(None)
            }
            ControlMessage::SelectDisplay { id } => {
                let _gate = self.input_gate.lock().await;
                self.reconcile_manual_release()?;
                ensure!(self.active(session), "会话已结束");
                self.refresh_displays_locked(session, Some(&id)).await?;
                Ok(None)
            }
            ControlMessage::ClipboardGet { request_id } => {
                ensure!(request_id.len() <= 64, "请求标识无效");
                let _gate = self.input_gate.lock().await;
                self.reconcile_manual_release()?;
                ensure!(self.active(session), "会话已结束");
                let backend = self.backend.clone();
                let result = blocking(move || backend.clipboard_get())
                    .await
                    .and_then(|s| {
                        ensure!(s.len() <= MAX_CLIPBOARD_BYTES, "剪贴板文字不能超过64 KiB");
                        Ok(s)
                    });
                Ok(Some(clipboard_reply(request_id, result)))
            }
            ControlMessage::ClipboardSet { request_id, text } => {
                ensure!(
                    request_id.len() <= 64 && text.len() <= MAX_CLIPBOARD_BYTES,
                    "剪贴板请求过大"
                );
                let _gate = self.input_gate.lock().await;
                self.reconcile_manual_release()?;
                ensure!(self.active(session), "会话已结束");
                let backend = self.backend.clone();
                let result = blocking(move || backend.clipboard_set(&text))
                    .await
                    .map(|_| String::new());
                if result.is_ok() {
                    self.mark_activity(session);
                }
                Ok(Some(clipboard_reply(request_id, result)))
            }
            ControlMessage::End => bail!("对方已结束会话"),
            _ => bail!("控制消息方向无效"),
        }
    }
    fn controller_message(&self, session: &Session, message: ControlMessage) -> Result<()> {
        match message {
            ControlMessage::Pong => session.data.lock().unwrap().heartbeat = Instant::now(),
            ControlMessage::Collaboration { participants } => {
                ensure!(participants.len() <= MAX_PARTICIPANTS, "协作成员数量无效");
                let mut ids = std::collections::HashSet::new();
                for participant in &participants {
                    ensure!(
                        !participant.id.is_empty()
                            && participant.id.len() <= 128
                            && participant.name.len() <= 256
                            && participant.address.parse::<IpAddr>().is_ok()
                            && ids.insert(&participant.id),
                        "协作成员信息无效"
                    );
                }
                let mut data = session.data.lock().unwrap();
                data.collaboration = true;
                data.participants = participants;
            }
            ControlMessage::Notice { message } => {
                ensure!(message.len() <= 1024, "协作提示过长");
                session.data.lock().unwrap().notice = Some(message);
            }
            ControlMessage::Metadata {
                displays,
                display_id,
                revision,
            } => {
                validate_displays(&displays)?;
                ensure!(
                    displays.iter().any(|d| d.id == display_id),
                    "显示器信息无效"
                );
                let mut d = session.data.lock().unwrap();
                if revision == d.revision {
                    ensure!(
                        displays == d.displays && display_id == d.display_id,
                        "相同显示器版本内容不一致"
                    );
                } else {
                    ensure!(revision > d.revision, "显示器版本无效");
                    d.displays = displays;
                    d.display_id = display_id;
                    d.revision = revision;
                    session.latest.lock().unwrap().take();
                }
            }
            ControlMessage::ClipboardReply {
                request_id,
                text,
                error,
            } => {
                ensure!(
                    text.as_ref().is_none_or(|s| s.len() <= MAX_CLIPBOARD_BYTES),
                    "剪贴板文字过大"
                );
                if let Some(tx) = session.clipboard.lock().unwrap().remove(&request_id) {
                    let _ = tx.send(if let Some(error) = error {
                        Err(anyhow!(error))
                    } else {
                        Ok(text.unwrap_or_default())
                    });
                }
            }
            ControlMessage::End => bail!("对方已结束会话"),
            ControlMessage::Error { message } => bail!("{message}"),
            _ => bail!("控制消息方向无效"),
        }
        Ok(())
    }
}
fn sanitize_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(*ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "远程设备".into()
    } else {
        name.into()
    }
}
fn clipboard_reply(request_id: String, result: Result<String>) -> ControlMessage {
    match result {
        Ok(text) => ControlMessage::ClipboardReply {
            request_id,
            text: Some(text),
            error: None,
        },
        Err(e) => ControlMessage::ClipboardReply {
            request_id,
            text: None,
            error: Some(e.to_string()),
        },
    }
}
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .context("原生桌面任务失败")?
}
fn validate_displays(displays: &[RemoteDisplay]) -> Result<()> {
    ensure!(
        !displays.is_empty() && displays.len() <= 32,
        "显示器数量无效"
    );
    let mut seen = std::collections::HashSet::new();
    for d in displays {
        ensure!(
            !d.id.is_empty()
                && d.id.len() <= 128
                && d.name.len() <= 256
                && d.width > 0
                && d.height > 0
                && d.width <= 32768
                && d.height <= 32768
                && d.scale_factor.is_finite()
                && d.scale_factor > 0.0
                && seen.insert(&d.id),
            "显示器参数无效"
        );
    }
    Ok(())
}
async fn read_json<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let status = response.status();
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(body.len() + chunk.len() <= 128 * 1024, "远端响应过大");
        body.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        bail!("{}", String::from_utf8_lossy(&body));
    }
    Ok(serde_json::from_slice(&body)?)
}
