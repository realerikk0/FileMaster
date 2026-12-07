use super::*;
use axum::{
    extract::{
        ws::{Message, WebSocket},
        DefaultBodyLimit, Path, State, WebSocketUpgrade,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Extension, Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig},
    WebSocketStream,
};

type ApiError = (StatusCode, String);
fn api_error(e: anyhow::Error) -> ApiError {
    (StatusCode::BAD_REQUEST, e.to_string())
}
pub(crate) fn router(manager: Arc<RemoteManager>) -> Router {
    Router::new()
        .route("/v2/remote/sessions", post(create))
        .route("/v2/remote/sessions/{id}/end", post(end))
        .route("/v2/remote/sessions/{id}/operation", post(operation))
        .route(
            "/v2/remote/sessions/{id}/frames",
            axum::routing::get(frames),
        )
        .route(
            "/v2/remote/sessions/{id}/control",
            axum::routing::get(control),
        )
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(axum::middleware::from_fn(body_timeout))
        .with_state(manager)
}
async fn body_timeout(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let (parts, body) = request.into_parts();
    let body = match tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(body, 512 * 1024),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                [("connection", "close")],
                "远控请求超时或过大",
            )
                .into_response()
        }
    };
    next.run(axum::extract::Request::from_parts(
        parts,
        axum::body::Body::from(body),
    ))
    .await
}
async fn create(
    State(manager): State<Arc<RemoteManager>>,
    Extension(connection): Extension<RemoteConnection>,
    headers: HeaderMap,
) -> Result<Json<SessionGrant>, ApiError> {
    if headers.contains_key("origin") {
        return Err((StatusCode::FORBIDDEN, "来源无效".into()));
    }
    let device_name = headers
        .get("x-filemaster-device-name")
        .map(|header| -> Result<String, ApiError> {
            let encoded = header
                .to_str()
                .map_err(|_| api_error(anyhow!("设备名称无效")))?;
            if encoded.len() > 344 {
                return Err(api_error(anyhow!("设备名称过长")));
            }
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| api_error(anyhow!("设备名称无效")))?;
            if bytes.len() > 256 {
                return Err(api_error(anyhow!("设备名称过长")));
            }
            String::from_utf8(bytes).map_err(|_| api_error(anyhow!("设备名称无效")))
        })
        .transpose()?;
    manager
        .create_paired_session(&connection, device_name)
        .await
        .map(Json)
        .map_err(api_error)
}
fn authorized(
    manager: &RemoteManager,
    connection: &RemoteConnection,
    id: &str,
    headers: &HeaderMap,
) -> Result<Arc<Session>, ApiError> {
    let session = manager
        .session(id)
        .map_err(|_| (StatusCode::UNAUTHORIZED, "远控会话无效".into()))?;
    let token = headers
        .get("authorization")
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    if session.role != "host"
        || session.peer.device_id != connection.device_id
        || token != Some(session.token.as_str())
        || headers.contains_key("origin")
        || !manager.active(&session)
    {
        return Err((StatusCode::UNAUTHORIZED, "远控授权无效".into()));
    }
    Ok(session)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationRequest {
    action: String,
    args: serde_json::Value,
    principal: String,
}
async fn operation(
    State(manager): State<Arc<RemoteManager>>,
    Extension(connection): Extension<RemoteConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<OperationRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let session = authorized(&manager, &connection, &id, &headers)?;
    manager
        .host_operation(session, request.action, request.args, request.principal)
        .await
        .map(Json)
        .map_err(api_error)
}
async fn end(
    State(manager): State<Arc<RemoteManager>>,
    Extension(connection): Extension<RemoteConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    authorized(&manager, &connection, &id, &headers)?;
    manager.end(Some(&id), Some("对方已断开远控".into())).await;
    Ok(StatusCode::NO_CONTENT)
}
async fn frames(
    State(manager): State<Arc<RemoteManager>>,
    Extension(connection): Extension<RemoteConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let session = authorized(&manager, &connection, &id, &headers)?;
    {
        let mut data = session.data.lock().unwrap();
        if data.frames_attached {
            return Err((StatusCode::CONFLICT, "画面流已连接".into()));
        }
        data.frames_attached = true;
    }
    Ok(ws
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| async move {
            let _connection = connection;
            let result = manager.host_frames(&session, socket).await;
            manager
                .end(
                    if manager.backend.permissions().ready() {
                        Some(&session.id)
                    } else {
                        None
                    },
                    result.err().map(|e| format!("远控画面已断开：{e}")),
                )
                .await;
        }))
}
async fn control(
    State(manager): State<Arc<RemoteManager>>,
    Extension(connection): Extension<RemoteConnection>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let session = authorized(&manager, &connection, &id, &headers)?;
    // Drain only before attachment while holding the same gate used by layout
    // publishers, then send the current snapshot before subsequent revisions.
    let (mut outbound, initial) = {
        let _gate = manager.input_gate.lock().await;
        if !manager.active(&session) {
            return Err((StatusCode::UNAUTHORIZED, "远控会话已结束".into()));
        }
        let mut data = session.data.lock().unwrap();
        if data.control_attached {
            return Err((StatusCode::CONFLICT, "控制流已连接".into()));
        }
        let mut rx = session
            .host_rx
            .lock()
            .unwrap()
            .take()
            .ok_or((StatusCode::CONFLICT, "控制流不可用".into()))?;
        while rx.try_recv().is_ok() {}
        data.control_attached = true;
        data.collaboration = headers
            .get("x-filemaster-collaboration")
            .is_some_and(|value| value == "1");
        (
            rx,
            ControlMessage::Metadata {
                displays: data.displays.clone(),
                display_id: data.display_id.clone(),
                revision: data.revision,
            },
        )
    };
    Ok(ws.max_message_size(128*1024).max_frame_size(128*1024).on_upgrade(move|mut socket|async move {
        let _connection=connection;
        let mut cancelled=session.cancel.subscribe();let mut count=0;let mut window=Instant::now();
        let collaboration = session.data.lock().unwrap().collaboration;
        let mut participants = manager.participants.subscribe();
        let result:Result<()>=async {
            tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(serde_json::to_string(&initial)?.into()))).await??;
            if collaboration {
                let snapshot = participants.borrow_and_update().clone();
                let message = ControlMessage::Collaboration { participants: snapshot };
                tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(serde_json::to_string(&message)?.into()))).await??;
            }
            loop {
                let incoming=tokio::select! {
                    biased;
                    _=async{let _=cancelled.wait_for(|closed| *closed).await;}=>break,
                    outgoing=outbound.recv()=>{
                        let Some(message)=outgoing else{break;};
                        tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(serde_json::to_string(&message)?.into()))).await??;
                        continue;
                    },
                    changed=participants.changed(), if collaboration=>{
                        changed.context("协作状态流已结束")?;
                        let snapshot = participants.borrow_and_update().clone();
                        let message = ControlMessage::Collaboration { participants: snapshot };
                        tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(serde_json::to_string(&message)?.into()))).await??;
                        continue;
                    },
                    incoming=socket.recv()=>incoming
                };
                let Some(incoming)=incoming else{break;};
                if window.elapsed()>=Duration::from_secs(1){count=0;window=Instant::now();}
                count+=1;ensure!(count<=500,"控制消息过于频繁");
                match incoming? {
                    Message::Text(text)=>{
                        let message:ControlMessage=serde_json::from_str(&text)?;
                        if let Some(reply)=manager.host_control(&session,message).await? {
                            tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Text(serde_json::to_string(&reply)?.into()))).await??;
                        }
                    }
                    Message::Close(_)=>break,
                    Message::Ping(_)|Message::Pong(_)=>{},
                    _=>bail!("控制消息格式无效"),
                }
            }Ok(())
        }.await;
        let all = manager.state.lock().unwrap().input_fault || !manager.backend.permissions().ready();
        manager.end(if all { None } else { Some(&session.id) },result.err().map(|e|format!("远控连接已结束：{e}"))).await;
        // Cancellation does not rely on a queued End being selected first.
        // Always attempt the stored terminal reason before closing the socket.
        let terminal=session.terminal_reason.lock().unwrap().clone().map_or(ControlMessage::End,|message|ControlMessage::Error{message});
        if let Ok(text)=serde_json::to_string(&terminal) {
            let _=tokio::time::timeout(Duration::from_millis(250),socket.send(Message::Text(text.into()))).await;
        }
    }))
}
type ClientSocket = WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

#[derive(Clone, Copy)]
enum StreamRole {
    Frames,
    Control,
}
impl StreamRole {
    fn name(self) -> &'static str {
        match self {
            Self::Frames => "frames",
            Self::Control => "control",
        }
    }
}

struct HandshakeProgress {
    started: Instant,
    stage_started: Instant,
    stage: &'static str,
    tcp_ms: Option<u128>,
    tls_ms: Option<u128>,
}
impl HandshakeProgress {
    fn new() -> Self {
        let started = Instant::now();
        Self {
            started,
            stage_started: started,
            stage: "tcp",
            tcp_ms: None,
            tls_ms: None,
        }
    }
    fn advance(&mut self, stage: &'static str) {
        let elapsed = self.stage_started.elapsed().as_millis();
        match self.stage {
            "tcp" => self.tcp_ms = Some(elapsed),
            "tls" => self.tls_ms = Some(elapsed),
            _ => (),
        }
        self.stage = stage;
        self.stage_started = Instant::now();
    }
    fn failure(&self, role: StreamRole, kind: &'static str) -> anyhow::Error {
        // Never chain the original socket/TLS/HTTP error: an upgrade rejection
        // can include response headers, a URL or a credential-bearing request.
        anyhow!(
            "remote_stream_setup: stream={} stage={} kind={} elapsed_ms={} stage_ms={} tcp_ms={} tls_ms={}",
            role.name(), self.stage, kind, self.started.elapsed().as_millis(),
            self.stage_started.elapsed().as_millis(),
            self.tcp_ms.map_or_else(|| "none".into(), |n| n.to_string()),
            self.tls_ms.map_or_else(|| "none".into(), |n| n.to_string()),
        )
    }
}

async fn client_socket(
    identity: &Identity,
    peer: &PeerEndpoint,
    session_id: &str,
    token: &str,
    role: StreamRole,
) -> Result<ClientSocket> {
    let mut progress = HandshakeProgress::new();
    // One total five-second budget, including all three phases. Stage reporting
    // must never reset this deadline or turn failures into retries.
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let address: SocketAddr = peer
            .address
            .parse()
            .map_err(|_| progress.failure(role, "invalid_target"))?;
        if !matches!(address.ip(), IpAddr::V4(_)) {
            return Err(progress.failure(role, "invalid_target"));
        }
        let stream = tokio::net::TcpStream::connect(address)
            .await
            .map_err(|_| progress.failure(role, "failed"))?;
        stream
            .set_nodelay(true)
            .map_err(|_| progress.failure(role, "failed"))?;
        progress.advance("tls");
        let config = identity
            .client_config(Some(peer.device_id.clone()), Arc::new(Mutex::new(None)))
            .map_err(|_| progress.failure(role, "configuration_failed"))?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let tls = connector
            .connect(
                rustls::pki_types::ServerName::IpAddress(address.ip().into()),
                stream,
            )
            .await
            .map_err(|_| progress.failure(role, "failed"))?;
        progress.advance("http_upgrade");
        let mut request = format!(
            "wss://{}/v2/remote/sessions/{}/{}",
            peer.address,
            session_id,
            role.name(),
        )
        .into_client_request()
        .map_err(|_| progress.failure(role, "request_invalid"))?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| progress.failure(role, "request_invalid"))?,
        );
        if matches!(role, StreamRole::Control) {
            request.headers_mut().insert(
                "x-filemaster-collaboration",
                "1".parse()
                    .map_err(|_| progress.failure(role, "request_invalid"))?,
            );
        }
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(if matches!(role, StreamRole::Frames) {
            MAX_FRAME_BYTES + 16
        } else {
            128 * 1024
        });
        config.max_frame_size = config.max_message_size;
        tokio_tungstenite::client_async_with_config(request, tls, Some(config))
            .await
            .map(|(socket, _)| socket)
            .map_err(|_| progress.failure(role, "failed"))
    })
    .await;
    result.unwrap_or_else(|_| Err(progress.failure(role, "timeout")))
}

impl RemoteManager {
    async fn host_frames(&self, session: &Session, mut socket: WebSocket) -> Result<()> {
        let mut cancelled = session.cancel.subscribe();
        let mut tick = tokio::time::interval(Duration::from_millis(67));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut refresh = Instant::now();
        loop {
            tokio::select! {
                _=cancelled.wait_for(|closed| *closed)=>break,
                incoming=socket.recv()=>match incoming {Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,_=>break},
                _=tick.tick()=>{}
            }
            ensure!(self.active(session), "会话已结束");
            if refresh.elapsed() >= Duration::from_secs(2) {
                self.refresh_displays(session).await?;
                refresh = Instant::now();
            }
            let (display, revision) = session.selected()?;
            let capture = self.capture_shared(display).await;
            let frame = match capture {
                Ok(frame) => frame,
                Err(error) => {
                    // A monitor can disappear between enumeration and capture.
                    // Switching displays also invalidates in-flight native work.
                    // An already-published recovery must not be undone by an
                    // old capture error. Serialize this check with its publisher.
                    let _gate = self.input_gate.lock().await;
                    if !self.active(session) {
                        break;
                    }
                    let changed = revision != session.data.lock().unwrap().revision;
                    if changed || self.refresh_displays_locked(session, None).await? {
                        refresh = Instant::now();
                        continue;
                    }
                    return Err(error);
                }
            };
            ensure!(
                frame.jpeg.len() <= MAX_FRAME_BYTES
                    && frame.width > 0
                    && frame.height > 0
                    && frame.width <= 1920
                    && frame.height <= 1080,
                "捕获画面超出限制"
            );
            if !self.active(session) {
                break;
            }
            if revision != session.data.lock().unwrap().revision {
                continue;
            }
            let mut bytes = Vec::with_capacity(16 + frame.jpeg.len());
            bytes.extend_from_slice(&revision.to_be_bytes());
            bytes.extend_from_slice(&frame.width.to_be_bytes());
            bytes.extend_from_slice(&frame.height.to_be_bytes());
            bytes.extend_from_slice(&frame.jpeg);
            tokio::select! {
                _=cancelled.wait_for(|closed| *closed)=>break,
                result=tokio::time::timeout(Duration::from_secs(5),socket.send(Message::Binary(bytes.into())))=>{result.context("画面发送超时")??;}
            }
        }
        Ok(())
    }
    async fn websocket(&self, session: &Session, role: StreamRole) -> Result<ClientSocket> {
        client_socket(
            &self.identity,
            &session.peer,
            &session.id,
            &session.token,
            role,
        )
        .await
    }
    pub(super) async fn open_streams(
        self: &Arc<Self>,
        session: Arc<Session>,
        mut rx: mpsc::Receiver<ControlMessage>,
    ) -> Result<()> {
        let frame_socket = self.websocket(&session, StreamRole::Frames).await?;
        let control_socket = self.websocket(&session, StreamRole::Control).await?;
        {
            let mut data = session.data.lock().unwrap();
            data.frames_attached = true;
            data.control_attached = true;
        }
        let manager = self.clone();
        let frame_session = session.clone();
        tokio::spawn(async move {
            let mut socket = frame_socket;
            let session = frame_session;
            let mut cancelled = session.cancel.subscribe();
            let result:Result<()>=async {
                loop {
                    let incoming=tokio::select! {_=cancelled.wait_for(|closed| *closed)=>break,incoming=socket.next()=>incoming};
                    let Some(incoming)=incoming else{break;};
                    match incoming? {
                        tungstenite::Message::Binary(bytes)=>{
                            ensure!(bytes.len()>16&&bytes.len()<=MAX_FRAME_BYTES+16,"画面长度无效");
                            let revision=u64::from_be_bytes(bytes[..8].try_into()?);
                            let width=u32::from_be_bytes(bytes[8..12].try_into()?);let height=u32::from_be_bytes(bytes[12..16].try_into()?);
                            ensure!(width>0&&height>0&&width<=1920&&height<=1080,"画面尺寸无效");
                            ensure!(jpeg_dimensions(&bytes[16..])==Some((width,height)),"JPEG尺寸与画面信息不符");
                            let data=session.data.lock().unwrap();
                            if revision==data.revision {*session.latest.lock().unwrap()=Some(bytes.to_vec());}
                        }
                        tungstenite::Message::Close(_)=>break,
                        tungstenite::Message::Ping(_)|tungstenite::Message::Pong(_)=>{},
                        _=>bail!("画面消息格式无效"),
                    }
                }Ok(())
            }.await;
            if manager.active(&session) {
                let _ = tokio::time::timeout(
                    Duration::from_millis(500),
                    cancelled.wait_for(|closed| *closed),
                )
                .await;
            }
            manager
                .end(
                    Some(&session.id),
                    result.err().map(|e| format!("远控画面已断开：{e}")),
                )
                .await;
        });
        let manager = self.clone();
        tokio::spawn(async move {
            let (mut writer, mut reader) = control_socket.split();
            let mut cancelled = session.cancel.subscribe();
            let mut heartbeat = tokio::time::interval(Duration::from_secs(2));
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let result:Result<()>=async {
                loop {
                    let outgoing=tokio::select! {
                        _=cancelled.wait_for(|closed| *closed)=>break,
                        _=heartbeat.tick()=>Some(ControlMessage::Heartbeat),
                        outgoing=rx.recv()=>outgoing,
                        incoming=reader.next()=>{
                            match incoming {Some(Ok(tungstenite::Message::Text(text)))=>manager.controller_message(&session,serde_json::from_str(&text)?)?,Some(Ok(tungstenite::Message::Ping(_)|tungstenite::Message::Pong(_)))=>{},Some(Err(e))=>return Err(e.into()),_=>break}continue;
                        }
                    };
                    let Some(outgoing)=outgoing else{break;};
                    tokio::time::timeout(Duration::from_secs(5),writer.send(tungstenite::Message::Text(serde_json::to_string(&outgoing)?.into()))).await??;
                }Ok(())
            }.await;
            manager
                .end(
                    Some(&session.id),
                    result.err().map(|e| format!("远控连接已结束：{e}")),
                )
                .await;
        });
        Ok(())
    }
}
// Inspect the JPEG SOF before passing untrusted compressed data to the WebView.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut p = 2;
    while p < bytes.len() {
        if *bytes.get(p)? != 0xff {
            return None;
        }
        while *bytes.get(p)? == 0xff {
            p += 1;
        }
        let marker = *bytes.get(p)?;
        p += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let len = u16::from_be_bytes([*bytes.get(p)?, *bytes.get(p + 1)?]) as usize;
        if len < 2 || p.checked_add(len)? > bytes.len() {
            return None;
        }
        if [0xc0, 0xc1, 0xc2].contains(&marker) {
            if len < 8 {
                return None;
            }
            return Some((
                u16::from_be_bytes([bytes[p + 5], bytes[p + 6]]) as u32,
                u16::from_be_bytes([bytes[p + 3], bytes[p + 4]]) as u32,
            ));
        }
        p += len;
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn peer(address: SocketAddr, identity: &Identity) -> PeerEndpoint {
        PeerEndpoint {
            address: address.to_string(),
            device_id: identity.device_id.clone(),
            fingerprint: identity.device_id.clone(),
            device_name: "isolated handshake target".into(),
        }
    }
    async fn read_upgrade_request<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> Vec<u8> {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            assert!(bytes.len() < 8192, "test upgrade headers exceeded limit");
            bytes.push(stream.read_u8().await.unwrap());
        }
        bytes
    }
    fn elapsed_field(error: &str, field: &str) -> u128 {
        error
            .split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{field}=")))
            .unwrap()
            .parse()
            .unwrap()
    }
    fn assert_safe(error: &anyhow::Error, peer: &PeerEndpoint, token: &str) {
        let chain = format!("{error:#}");
        for secret in [
            &peer.address,
            &peer.device_id,
            token,
            "private-session",
            "secret-response",
        ] {
            assert!(
                !chain.contains(secret),
                "handshake error exposed private context"
            );
        }
        assert_eq!(
            error.chain().count(),
            1,
            "original transport errors must not be chained"
        );
    }

    #[tokio::test]
    async fn stalled_tls_reports_frames_phase_and_closes_the_socket_at_five_seconds() {
        let controller_dir = tempfile::tempdir().unwrap();
        let host_dir = tempfile::tempdir().unwrap();
        let controller = Identity::load_or_create(controller_dir.path()).unwrap();
        let host = Identity::load_or_create(host_dir.path()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = peer(listener.local_addr().unwrap(), &host);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut client_hello = Vec::new();
            // Read but never answer TLS. Completion proves the timed-out client
            // dropped its TCP connection instead of leaving a handshake alive.
            socket.read_to_end(&mut client_hello).await.unwrap();
            assert!(!client_hello.is_empty());
        });
        let error = client_socket(
            &controller,
            &target,
            "private-session",
            "private-token",
            StreamRole::Frames,
        )
        .await
        .err()
        .expect("stalled TLS must fail");
        let message = error.to_string();
        assert!(
            message.contains("stream=frames stage=tls kind=timeout"),
            "{message}"
        );
        assert!(
            (4900..6500).contains(&elapsed_field(&message, "elapsed_ms")),
            "{message}"
        );
        assert_safe(&error, &target, "private-token");
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn stalled_upgrade_reports_control_phase_without_resetting_the_total_deadline() {
        let controller_dir = tempfile::tempdir().unwrap();
        let host_dir = tempfile::tempdir().unwrap();
        let controller = Identity::load_or_create(controller_dir.path()).unwrap();
        let host = Identity::load_or_create(host_dir.path()).unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(host.server_config().unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = peer(listener.local_addr().unwrap(), &host);
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            // Spend part of the existing total budget in a real TLS handshake.
            tokio::time::sleep(Duration::from_secs(2)).await;
            let mut tls = acceptor.accept(socket).await.unwrap();
            let request = read_upgrade_request(&mut tls).await;
            let text = std::str::from_utf8(&request).unwrap().to_ascii_lowercase();
            assert!(
                text.starts_with("get /v2/remote/sessions/private-session/control http/1.1\r\n")
            );
            assert!(text.contains("authorization: bearer private-token\r\n"));
            assert!(text.contains("x-filemaster-collaboration: 1\r\n"));
            let mut extra = Vec::new();
            match tls.read_to_end(&mut extra).await {
                Ok(_) => (),
                Err(error) => assert!(matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                )),
            }
            assert!(extra.is_empty());
        });
        let error = client_socket(
            &controller,
            &target,
            "private-session",
            "private-token",
            StreamRole::Control,
        )
        .await
        .err()
        .expect("stalled upgrade must fail");
        let message = error.to_string();
        assert!(
            message.contains("stream=control stage=http_upgrade kind=timeout"),
            "{message}"
        );
        assert!(
            (4900..6500).contains(&elapsed_field(&message, "elapsed_ms")),
            "{message}"
        );
        assert!(elapsed_field(&message, "tls_ms") >= 1900, "{message}");
        assert!(
            elapsed_field(&message, "stage_ms") < 4500,
            "deadline reset: {message}"
        );
        assert_safe(&error, &target, "private-token");
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn failed_upgrade_and_wrong_certificate_pin_are_sanitized_without_retry() {
        let controller_dir = tempfile::tempdir().unwrap();
        let host_dir = tempfile::tempdir().unwrap();
        let controller = Identity::load_or_create(controller_dir.path()).unwrap();
        let host = Identity::load_or_create(host_dir.path()).unwrap();
        for wrong_pin in [false, true] {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(host.server_config().unwrap()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut target = peer(listener.local_addr().unwrap(), &host);
            if wrong_pin {
                target.device_id = controller.device_id.clone();
            }
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let accepted = acceptor.accept(socket).await;
                if wrong_pin {
                    assert!(accepted.is_err(), "mismatched pin must reject TLS");
                } else {
                    let mut tls = accepted.unwrap();
                    read_upgrade_request(&mut tls).await;
                    tls.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nX-Private: secret-response\r\nConnection: close\r\n\r\n").await.unwrap();
                    tls.flush().await.unwrap();
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(150), listener.accept())
                        .await
                        .is_err(),
                    "handshake must not retry"
                );
            });
            let error = client_socket(
                &controller,
                &target,
                "private-session",
                "private-token",
                StreamRole::Control,
            )
            .await
            .err()
            .expect("handshake rejection must fail");
            let expected = if wrong_pin {
                "stage=tls kind=failed"
            } else {
                "stage=http_upgrade kind=failed"
            };
            assert!(error.to_string().contains(expected), "{error}");
            assert_safe(&error, &target, "private-token");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn refused_tcp_connection_is_distinct_from_tls_and_upgrade_failures() {
        let controller_dir = tempfile::tempdir().unwrap();
        let controller = Identity::load_or_create(controller_dir.path()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = peer(listener.local_addr().unwrap(), &controller);
        drop(listener);
        let error = client_socket(
            &controller,
            &target,
            "private-session",
            "private-token",
            StreamRole::Frames,
        )
        .await
        .err()
        .expect("closed TCP port must fail");
        assert!(
            error
                .to_string()
                .contains("stream=frames stage=tcp kind=failed"),
            "{error}"
        );
        assert_safe(&error, &target, "private-token");
    }

    #[test]
    fn rejects_malformed_and_oversized_frame_headers() {
        assert_eq!(jpeg_dimensions(&[]), None);
        assert_eq!(jpeg_dimensions(&[0xff, 0xd8, 0xff, 0xc0, 0, 0]), None);
        assert_eq!(
            jpeg_dimensions(&[0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 0, 2, 0, 3, 1]),
            Some((3, 2))
        );
    }
}
