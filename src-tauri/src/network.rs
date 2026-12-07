//! HTTPS peer protocol with automatic endpoint exchange. Every connection proves
//! certificate ownership; existing transfer access is bound to that identity.
use crate::{
    identity::{fingerprint, Identity},
    model::{
        PeerEndpoint, PeerHello, TransferManifest, TransferOptions, TransferRecord, TransferState,
        CHUNK_SIZE, PROTOCOL_VERSION,
    },
    receiver::Receiver,
    storage::Store,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const MIN_VERSION: &str = "0.5.0";
const DEFAULT_PORT: u16 = 39871;
const MAX_KNOWN_PEERS: usize = 256;
const MAX_CACHED_CLIENTS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerView {
    pub peer: PeerEndpoint,
    pub status: String,
    pub error: Option<String>,
    #[serde(default)]
    pub remote_supported: bool,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub remote_authorized: bool,
    #[serde(default)]
    pub chat_supported: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkAck {
    pub completed_bytes: u64,
    pub state: TransferState,
}
#[derive(Debug)]
pub struct RemoteFailure {
    pub status: u16,
    pub code: Option<String>,
    pub message: String,
}
impl std::fmt::Display for RemoteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "对方返回 {}：{}", self.status, self.message)
    }
}
impl std::error::Error for RemoteFailure {}
#[derive(Serialize, Deserialize)]
struct KnownEndpoint {
    #[serde(flatten)]
    peer: PeerEndpoint,
    #[serde(default)]
    seen_at: u64,
}
struct CachedClient {
    address: String,
    client: reqwest::Client,
    checked: Instant,
}
#[derive(Clone)]
struct AuthenticatedConnection {
    device_id: String,
    address: SocketAddr,
}
#[derive(Serialize, Deserialize)]
struct HelloMessage {
    hello: PeerHello,
    listen_port: u16,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    remote_authorized: bool,
}
#[derive(Serialize, Deserialize)]
struct CreateTransfer {
    sender: HelloMessage,
    manifest: TransferManifest,
    #[serde(default)]
    options: TransferOptions,
}
#[derive(Serialize, Deserialize)]
struct Control {
    action: String,
}

#[derive(Serialize, Deserialize)]
struct PairFinishRequest {
    sender: HelloMessage,
    proof: crate::pairing::PairFinish,
}
#[derive(Serialize, Deserialize)]
struct TextRequest {
    sender: HelloMessage,
    id: String,
    text: String,
}
#[derive(Serialize, Deserialize)]
struct TextAck {
    id: String,
}

pub struct Network {
    pub pairing: Arc<crate::pairing::Pairing>,
    identity: Arc<Identity>,
    store: Arc<Store>,
    receiver: Arc<Receiver>,
    clients: Mutex<HashMap<String, CachedClient>>,
    known_edit: Mutex<()>,
    chunk_slots: Arc<Semaphore>,
    active_port: std::sync::atomic::AtomicU16,
    remote: Arc<crate::remote::RemoteManager>,
}
impl Network {
    pub fn new(identity: Arc<Identity>, store: Arc<Store>, receiver: Arc<Receiver>) -> Self {
        let remote = crate::remote::RemoteManager::new(identity.clone(), store.clone());
        Self::with_remote(identity, store, receiver, remote)
    }
    pub fn with_remote(
        identity: Arc<Identity>,
        store: Arc<Store>,
        receiver: Arc<Receiver>,
        remote: Arc<crate::remote::RemoteManager>,
    ) -> Self {
        let active_port = store
            .settings()
            .map(|s| s.listen_port)
            .unwrap_or(DEFAULT_PORT);
        let pairing = crate::pairing::Pairing::new(store.clone(), identity.clone());
        Self {
            pairing,
            identity,
            remote,
            store,
            receiver,
            clients: Mutex::new(HashMap::new()),
            known_edit: Mutex::new(()),
            chunk_slots: Arc::new(Semaphore::new(4)),
            active_port: std::sync::atomic::AtomicU16::new(active_port),
        }
    }
    pub fn hello(&self) -> Result<PeerHello> {
        let settings = self.store.settings()?;
        Ok(PeerHello {
            product: "FileMaster".into(),
            device_id: self.identity.device_id.clone(),
            device_name: settings.device_name,
            app_version: APP_VERSION.into(),
            min_peer_version: MIN_VERSION.into(),
            protocol_versions: vec![PROTOCOL_VERSION],
            capabilities: vec![
                "resume-sha256".into(),
                "verified-transfer-v1".into(),
                "directories".into(),
                "mutual-tls".into(),
                "device-pairing-v1".into(),
                "chat-text-v1".into(),
                "remote-control-paired-v1".into(),
                "remote-control-collaboration-v1".into(),
            ],
            receive_enabled: true,
        })
    }
    /// Endpoint metadata is only a routing cache, never an approval list.
    pub fn known_peers(&self) -> Result<Vec<PeerEndpoint>> {
        self.store.list("known:")
    }
    fn remember(&self, peer: &PeerEndpoint) -> Result<()> {
        let _guard = self
            .known_edit
            .lock()
            .map_err(|_| anyhow!("端点缓存锁异常"))?;
        let mut known: Vec<KnownEndpoint> = self.store.list("known:")?;
        known.retain(|entry| entry.peer.device_id != peer.device_id);
        known.sort_by_key(|entry| entry.seen_at);
        let discard = known.len().saturating_sub(MAX_KNOWN_PEERS - 1);
        for entry in known.iter().take(discard) {
            self.store
                .remove(&format!("known:{}", entry.peer.device_id))?;
        }
        self.store.put(
            &format!("known:{}", peer.device_id),
            &KnownEndpoint {
                peer: peer.clone(),
                seen_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as u64,
            },
        )
    }
    fn cache_client(&self, peer_id: &str, address: String, client: reqwest::Client) -> Result<()> {
        let mut clients = self.clients.lock().map_err(|_| anyhow!("连接缓存锁异常"))?;
        if !clients.contains_key(peer_id) && clients.len() >= MAX_CACHED_CLIENTS {
            if let Some(oldest) = clients
                .iter()
                .min_by_key(|(_, entry)| entry.checked)
                .map(|(id, _)| id.clone())
            {
                clients.remove(&oldest);
            }
        }
        clients.insert(
            peer_id.to_owned(),
            CachedClient {
                address,
                client,
                checked: Instant::now(),
            },
        );
        Ok(())
    }
    fn hello_message(&self) -> Result<HelloMessage> {
        Ok(HelloMessage {
            hello: self.hello()?,
            listen_port: self.active_port.load(std::sync::atomic::Ordering::Relaxed),
            paired: false,
            remote_authorized: false,
        })
    }
    fn observe_endpoint(
        &self,
        connection: &AuthenticatedConnection,
        message: HelloMessage,
    ) -> Result<PeerEndpoint> {
        compatible(&message.hello)?;
        ensure!(
            message.hello.device_id == connection.device_id && message.listen_port != 0,
            "设备身份与 TLS 证书不一致或端口无效"
        );
        ensure!(
            connection.device_id != self.identity.device_id,
            "不能连接本机自身"
        );
        let peer = PeerEndpoint {
            address: SocketAddr::new(connection.address.ip(), message.listen_port).to_string(),
            device_id: connection.device_id.clone(),
            fingerprint: connection.device_id.clone(),
            device_name: message.hello.device_name,
        };
        if self.pairing.is_paired(&peer.device_id) {
            self.remember(&peer)?;
            self.store
                .remember_device(&peer, &message.hello.app_version)?;
        }
        Ok(peer)
    }
    fn client(
        &self,
        pin: Option<String>,
        observed: Arc<Mutex<Option<String>>>,
    ) -> Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .use_preconfigured_tls(self.identity.client_config(pin, observed)?)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(300))
            .build()?)
    }
    async fn exchange_hello(
        &self,
        client: &reqwest::Client,
        address: &str,
    ) -> Result<HelloMessage> {
        // Keep GET /v1/hello as a version-negotiation entry point so v0.1 peers
        // produce an explicit incompatibility error before any v2 operation.
        let hello: PeerHello = decode(
            client
                .get(format!("https://{address}/v1/hello"))
                .timeout(Duration::from_secs(10))
                .send()
                .await?,
        )
        .await?;
        compatible(&hello)?;
        let reply: HelloMessage = decode(
            client
                .post(format!("https://{address}/v2/hello"))
                .timeout(Duration::from_secs(10))
                .json(&self.hello_message()?)
                .send()
                .await?,
        )
        .await?;
        compatible(&reply.hello)?;
        ensure!(reply.listen_port != 0, "对方监听端口无效");
        ensure!(
            reply.hello.device_id == hello.device_id,
            "对方握手身份不一致"
        );
        Ok(reply)
    }
    pub async fn connect(&self, address: &str) -> Result<PeerView> {
        self.connect_with_pin(address, None).await
    }
    /// Automatic checks must preserve the identity the user already selected.
    /// Only a new manual connect is allowed to discover a different identity.
    pub async fn reconnect(&self, peer: &PeerEndpoint) -> Result<PeerView> {
        self.connect_with_pin(&peer.address, Some(peer.device_id.clone()))
            .await
    }
    async fn connect_with_pin(&self, address: &str, pin: Option<String>) -> Result<PeerView> {
        let address = parse_address(address)?.to_string();
        let observed = Arc::new(Mutex::new(None));
        let client = self.client(pin, observed.clone())?;
        let hello: PeerHello = decode(
            client
                .get(format!("https://{address}/v1/hello"))
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .context(
                    "无法连接：请确认对方 FileMaster 已运行、IP/端口正确，且防火墙允许局域网入站",
                )?,
        )
        .await?;
        let id = observed
            .lock()
            .map_err(|_| anyhow!("证书状态异常"))?
            .clone()
            .context("对方未提供设备证书")?;
        ensure!(hello.device_id == id, "握手身份与 TLS 证书不一致");
        ensure!(id != self.identity.device_id, "不能连接本机自身");
        let mut peer = PeerEndpoint {
            address: address.clone(),
            device_id: id.clone(),
            fingerprint: id.clone(),
            device_name: hello.device_name.clone(),
        };
        if let Err(error) = compatible(&hello) {
            return Ok(PeerView {
                peer,
                status: "incompatible".into(),
                error: Some(error.to_string()),
                remote_supported: false,
                app_version: hello.app_version.clone(),
                paired: false,
                remote_authorized: false,
                chat_supported: false,
            });
        }
        // Subsequent traffic stays bound to the certificate observed during
        // this connection attempt, including after sockets are recreated.
        let pinned = self.client(Some(id), Arc::new(Mutex::new(None)))?;
        let reply = self.exchange_hello(&pinned, &address).await?;
        ensure!(
            reply.hello.device_id == peer.device_id,
            "握手身份与 TLS 证书不一致"
        );
        let mut reply = reply;
        peer.device_name = reply.hello.device_name.clone();
        // Recover only a locally authenticated, persisted pending confirmation.
        if let Some(pending) = self.pairing.pending(&peer.device_id)? {
            if let Ok(receipt) = decode::<crate::pairing::PairReceipt>(
                pinned
                    .post(format!("https://{address}/v2/pairing/finish"))
                    .json(&PairFinishRequest {
                        sender: self.hello_message()?,
                        proof: pending.finish,
                    })
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await?,
            )
            .await
            {
                self.pairing.confirm(&peer, receipt).await?;
                reply = self.exchange_hello(&pinned, &address).await?;
            }
        }
        let local_paired = self.pairing.is_paired(&peer.device_id);
        if local_paired {
            self.remember(&peer)?;
            self.store
                .remember_device(&peer, &reply.hello.app_version)?;
        }
        self.cache_client(&peer.device_id, address, pinned)?;
        let paired = local_paired && reply.paired;
        let remote_authorized =
            paired && self.pairing.is_remote_authorized(&peer.device_id) && reply.remote_authorized;
        Ok(PeerView {
            peer,
            status: if paired { "ready" } else { "pairing_required" }.into(),
            error: (!paired).then(|| "需要验证设备，请输入对方生成的六位验证码".into()),
            remote_supported: reply
                .hello
                .capabilities
                .iter()
                .any(|c| c == "remote-control-paired-v1"),
            chat_supported: reply.hello.capabilities.iter().any(|c| c == "chat-text-v1"),
            app_version: reply.hello.app_version,
            paired,
            remote_authorized,
        })
    }
    pub async fn pair(&self, address: &str, code: &str) -> Result<PeerView> {
        let revision = self.pairing.revision();
        let view = self.connect(address).await?;
        ensure!(
            view.status != "incompatible",
            "对方版本不兼容，请双方升级到 0.5.0"
        );
        if view.remote_authorized {
            return Ok(view);
        }
        let peer = view.peer;
        let client = self.client(Some(peer.device_id.clone()), Arc::new(Mutex::new(None)))?;
        let code = zeroize::Zeroizing::new(code.to_owned());
        let (state, start) = crate::pairing::client_start(&code)?;
        let challenge: crate::pairing::PairChallenge = decode(
            client
                .post(format!("https://{}/v2/pairing/start", peer.address))
                .json(&start)
                .timeout(Duration::from_secs(10))
                .send()
                .await?,
        )
        .await?;
        let proof = crate::pairing::client_finish(
            state,
            &code,
            &challenge,
            &self.identity.device_id,
            &peer.device_id,
        )?;
        self.pairing
            .save_pending(peer.clone(), proof.clone(), revision)
            .await?;
        let receipt = decode(
            client
                .post(format!("https://{}/v2/pairing/finish", peer.address))
                .json(&PairFinishRequest {
                    sender: self.hello_message()?,
                    proof,
                })
                .timeout(Duration::from_secs(10))
                .send()
                .await?,
        )
        .await?;
        self.pairing.confirm(&peer, receipt).await?;
        self.reconnect(&peer).await
    }
    pub async fn send_text(&self, peer: &PeerEndpoint, id: &str, text: &str) -> Result<()> {
        ensure!(
            uuid::Uuid::parse_str(id).is_ok() && !text.trim().is_empty() && text.len() <= 64 * 1024,
            "文字不能为空且不能超过 64 KiB"
        );
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        let ack: TextAck = decode(
            client
                .post(format!("https://{}/v2/chat/messages", peer.address))
                .json(&TextRequest {
                    sender: self.hello_message()?,
                    id: id.into(),
                    text: text.into(),
                })
                .timeout(Duration::from_secs(10))
                .send()
                .await?,
        )
        .await?;
        ensure!(ack.id == id, "消息确认标识不符");
        Ok(())
    }

    async fn protocol_client(&self, peer: &PeerEndpoint) -> Result<reqwest::Client> {
        self.pairing.ensure(&peer.device_id)?;
        let address = parse_address(&peer.address)?.to_string();
        if let Some(cached) = self
            .clients
            .lock()
            .map_err(|_| anyhow!("连接缓存锁异常"))?
            .get(&peer.device_id)
        {
            if cached.address == address && cached.checked.elapsed() < Duration::from_secs(5) {
                return Ok(cached.client.clone());
            }
        }
        let client = self.client(Some(peer.device_id.clone()), Arc::new(Mutex::new(None)))?;
        let reply = self.exchange_hello(&client, &address).await?;
        ensure!(
            reply.hello.device_id == peer.device_id,
            "握手身份与 TLS 证书不一致"
        );
        self.remember(&PeerEndpoint {
            address: address.clone(),
            device_name: reply.hello.device_name,
            ..peer.clone()
        })?;
        self.cache_client(&peer.device_id, address, client.clone())?;
        Ok(client)
    }
    pub async fn send_create(
        &self,
        peer: &PeerEndpoint,
        manifest: &TransferManifest,
    ) -> Result<TransferRecord> {
        self.send_create_with_dispatch(peer, manifest, || Ok(()))
            .await
    }

    pub(crate) async fn send_create_with_dispatch(
        &self,
        peer: &PeerEndpoint,
        manifest: &TransferManifest,
        before_dispatch: impl FnOnce() -> Result<()> + Send,
    ) -> Result<TransferRecord> {
        self.send_create_options_with_dispatch(
            peer,
            manifest,
            &TransferOptions::default(),
            before_dispatch,
        )
        .await
    }

    pub(crate) async fn send_create_options_with_dispatch(
        &self,
        peer: &PeerEndpoint,
        manifest: &TransferManifest,
        options: &TransferOptions,
        before_dispatch: impl FnOnce() -> Result<()> + Send,
    ) -> Result<TransferRecord> {
        let body = serde_json::to_vec(&CreateTransfer {
            sender: self.hello_message()?,
            manifest: manifest.clone(),
            options: options.clone(),
        })?;
        ensure!(
            body.len() <= CHUNK_SIZE as usize,
            "文件清单与端点信息超过 8 MiB，请拆分为较小批次发送"
        );
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        let route = if options == &TransferOptions::default() {
            "/v2/transfers"
        } else {
            "/v2/transfers/verified"
        };
        let request = client
            .post(format!("https://{}{route}", peer.address))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .build()?;
        // Only record an uncertain create after all local preparation succeeds.
        // Once execution starts, a network error cannot prove the peer did not
        // receive the request, so the caller must retain its cancellation intent.
        before_dispatch()?;
        let response = client.execute(request).await?;
        ensure!(
            options == &TransferOptions::default() || response.status() != StatusCode::NOT_FOUND,
            "unsupported: receiver does not implement verified-transfer-v1"
        );
        decode(response).await
    }
    pub async fn send_status(&self, peer: &PeerEndpoint, id: &str) -> Result<TransferRecord> {
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        decode(
            client
                .get(format!(
                    "https://{}/v2/transfers/{}",
                    peer.address,
                    safe_id(id)?
                ))
                .send()
                .await?,
        )
        .await
    }
    pub async fn send_chunk(
        &self,
        peer: &PeerEndpoint,
        id: &str,
        file_id: &str,
        index: u64,
        bytes: Vec<u8>,
    ) -> Result<ChunkAck> {
        ensure!(bytes.len() <= CHUNK_SIZE as usize, "分块超过协议上限");
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        decode(
            client
                .put(format!(
                    "https://{}/v2/transfers/{}/chunks/{}/{}",
                    peer.address,
                    safe_id(id)?,
                    safe_id(file_id)?,
                    index
                ))
                .body(bytes)
                .send()
                .await?,
        )
        .await
    }
    pub async fn send_complete(&self, peer: &PeerEndpoint, id: &str) -> Result<TransferRecord> {
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        decode(
            client
                .post(format!(
                    "https://{}/v2/transfers/{}/complete",
                    peer.address,
                    safe_id(id)?
                ))
                .timeout(Duration::from_secs(3600))
                .send()
                .await?,
        )
        .await
    }
    pub async fn send_control(
        &self,
        peer: &PeerEndpoint,
        id: &str,
        action: &str,
    ) -> Result<TransferRecord> {
        let _gate = self.pairing.authorize(&peer.device_id).await?;
        let client = self.protocol_client(peer).await?;
        let endpoint = if action == "repair" {
            "reconcile"
        } else {
            "control"
        };
        let response = client
            .post(format!(
                "https://{}/v2/transfers/{}/{endpoint}",
                peer.address,
                safe_id(id)?
            ))
            .json(&Control {
                action: action.into(),
            })
            .send()
            .await?;
        if action == "repair" && response.status() == reqwest::StatusCode::NOT_FOUND {
            // A pre-receipt peer reconciles during GET; keep human-transfer
            // compatibility without letting automation use the old semantics.
            return decode(
                client
                    .get(format!(
                        "https://{}/v2/transfers/{}",
                        peer.address,
                        safe_id(id)?
                    ))
                    .send()
                    .await?,
            )
            .await;
        }
        decode(response).await
    }

    pub async fn serve(self: Arc<Self>, bind: SocketAddr) -> Result<()> {
        ensure!(bind.is_ipv4(), "首版仅支持 IPv4");
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .context("监听端口失败，可能已被占用；请修改设置端口后重启")?;
        self.active_port.store(
            listener.local_addr()?.port(),
            std::sync::atomic::Ordering::Relaxed,
        );
        self.pairing.ensure_initialized()?;
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(self.identity.server_config()?));
        let chunks = Router::new()
            .route(
                "/v2/transfers/{id}/chunks/{file_id}/{index}",
                put(chunk_handler),
            )
            .layer(middleware::from_fn_with_state(self.clone(), limit_chunks));
        let metadata = Router::new()
            .route("/v2/transfers", post(create_handler))
            .route("/v2/transfers/verified", post(create_handler))
            .route("/v2/transfers/{id}/control", post(control_handler))
            .route("/v2/transfers/{id}/reconcile", post(control_handler))
            .layer(middleware::from_fn(metadata_body_timeout));
        let transfers = Router::new()
            .route("/v2/transfers/{id}", get(status_handler))
            .route("/v2/transfers/{id}/complete", post(complete_handler))
            .merge(metadata)
            .merge(chunks)
            .route(
                "/v2/chat/messages",
                post(text_handler)
                    .layer(DefaultBodyLimit::max(512 * 1024))
                    .layer(middleware::from_fn(metadata_body_timeout)),
            )
            .layer(middleware::from_fn_with_state(
                self.clone(),
                require_pairing,
            ));
        let discovery = Router::new()
            .route("/v2/pairing/start", post(pair_start_handler))
            .route("/v2/pairing/finish", post(pair_finish_handler))
            .route("/v1/hello", get(hello_handler))
            .route("/v2/hello", get(hello_handler).post(exchange_hello_handler))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(middleware::from_fn(discovery_timeout));
        let app = discovery
            .merge(transfers)
            .layer(DefaultBodyLimit::max(CHUNK_SIZE as usize))
            .with_state(self.clone())
            .merge(crate::remote::router(self.remote.clone()));
        let connections = Arc::new(Semaphore::new(128));
        loop {
            let (socket, address) = listener.accept().await?;
            let Ok(permit) = connections.clone().try_acquire_owned() else {
                continue;
            };
            let acceptor = acceptor.clone();
            let app = app.clone();
            tokio::spawn(async move {
                let permit = Arc::new(permit);
                let Ok(Ok(tls)) =
                    tokio::time::timeout(Duration::from_secs(10), acceptor.accept(socket)).await
                else {
                    return;
                };
                let Some(certificate) = tls.get_ref().1.peer_certificates().and_then(|c| c.first())
                else {
                    return;
                };
                let connection = AuthenticatedConnection {
                    device_id: fingerprint(certificate.as_ref()),
                    address,
                };
                let remote_connection = crate::remote::RemoteConnection {
                    device_id: connection.device_id.clone(),
                    address,
                    _permit: permit,
                };
                let service = TowerToHyperService::new(
                    app.layer(Extension(connection))
                        .layer(Extension(remote_connection)),
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(10))
                    .serve_connection(TokioIo::new(tls), service)
                    .with_upgrades()
                    .await;
            });
        }
    }
}

fn parse_address(input: &str) -> Result<SocketAddr> {
    let input = input.trim();
    let address = if let Ok(ip) = input.parse::<Ipv4Addr>() {
        SocketAddr::new(IpAddr::V4(ip), DEFAULT_PORT)
    } else {
        input
            .parse::<SocketAddr>()
            .context("请输入 IPv4 地址或 IPv4:端口")?
    };
    let IpAddr::V4(ip) = address.ip() else {
        bail!("首版仅支持 IPv4");
    };
    ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast() && address.port() != 0,
        "无效的 IPv4 地址或端口"
    );
    Ok(address)
}
fn safe_id(id: &str) -> Result<&str> {
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "任务或文件 ID 无效"
    );
    Ok(id)
}
fn compatible(hello: &PeerHello) -> Result<()> {
    ensure!(hello.product == "FileMaster", "对方不是 FileMaster");
    ensure!(
        hello.protocol_versions.contains(&PROTOCOL_VERSION),
        "协议不兼容：请双方升级到 FileMaster 0.5.0 或更新版本"
    );
    let remote = semver::Version::parse(&hello.app_version).context("对方应用版本无效")?;
    let min = semver::Version::parse(&hello.min_peer_version).context("对方最低版本要求无效")?;
    ensure!(
        remote >= semver::Version::parse(MIN_VERSION)?
            && semver::Version::parse(APP_VERSION)? >= min,
        "应用版本不兼容，请升级 FileMaster"
    );
    ensure!(
        hello.device_name.chars().count() <= 80 && hello.device_id.len() == 64,
        "对方设备信息无效"
    );
    for required in [
        "resume-sha256",
        "directories",
        "mutual-tls",
        "device-pairing-v1",
    ] {
        ensure!(
            hello.capabilities.iter().any(|c| c == required),
            "对方缺少必要能力：{required}"
        );
    }
    Ok(())
}
async fn decode<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let status = response.status();
    // Bound protocol response memory even when the other endpoint is malicious.
    ensure!(
        response.content_length().unwrap_or(0) <= 64 * 1024 * 1024,
        "对方响应超过协议上限"
    );
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 64 * 1024 * 1024,
            "对方响应超过协议上限"
        );
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).into_owned();
        let code = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v["code"].as_str().map(str::to_owned));
        return Err(RemoteFailure {
            status: status.as_u16(),
            code,
            message: detail,
        }
        .into());
    }
    serde_json::from_slice(&bytes).context("对方响应不符合 FileMaster 协议")
}
struct ApiError(anyhow::Error);
impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let missing = self.0.is::<crate::model::MissingTransfer>();
        let message = self.0.to_string();
        let prefix = message.split(':').next().unwrap_or("");
        let code = if missing {
            "task_not_found"
        } else if [
            "permission_denied",
            "invalid_argument",
            "request_conflict",
            "path_conflict",
            "hash_mismatch",
            "result_unknown",
            "unsupported",
        ]
        .contains(&prefix)
        {
            prefix
        } else {
            "invalid_request"
        };
        (
            if missing {
                StatusCode::NOT_FOUND
            } else if code == "permission_denied" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            },
            Json(serde_json::json!({"error": message,"code":code})),
        )
            .into_response()
    }
}
async fn limit_chunks(
    State(network): State<Arc<Network>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let Ok(_permit) = network.chunk_slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::time::timeout(Duration::from_secs(120), next.run(request)).await {
        Ok(response) => response,
        Err(_) => (StatusCode::REQUEST_TIMEOUT, "分块传输超时，请重试").into_response(),
    }
}
async fn discovery_timeout(request: axum::extract::Request, next: Next) -> Response {
    match tokio::time::timeout(Duration::from_secs(15), next.run(request)).await {
        Ok(response) => response,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}
async fn metadata_body_timeout(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let request = Request::from_parts(parts.clone(), body);
    // Bound only body acquisition: directory initialization, disk reconciliation
    // and whole-file verification are allowed to finish after the body arrives.
    // Bytes preserves DefaultBodyLimit and its usual rejection status.
    let mut rejection = match tokio::time::timeout(
        Duration::from_secs(15),
        Bytes::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(bytes)) => {
            return next
                .run(Request::from_parts(parts, Body::from(bytes)))
                .await;
        }
        Ok(Err(error)) => error.into_response(),
        Err(_) => (StatusCode::REQUEST_TIMEOUT, "请求正文读取超时，请重试").into_response(),
    };
    // An unfinished body must not keep a connection permit occupied while
    // Hyper waits for its remaining bytes or a keep-alive request.
    rejection.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    rejection
}
async fn hello_handler(State(network): State<Arc<Network>>) -> Result<Json<PeerHello>, ApiError> {
    Ok(Json(network.hello()?))
}
async fn exchange_hello_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Json(message): Json<HelloMessage>,
) -> Result<Json<HelloMessage>, ApiError> {
    network.observe_endpoint(&connection, message)?;
    let mut reply = network.hello_message()?;
    reply.paired = network.pairing.is_paired(&connection.device_id);
    reply.remote_authorized = network.pairing.is_remote_authorized(&connection.device_id);
    Ok(Json(reply))
}
async fn require_pairing(
    State(network): State<Arc<Network>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(connection) = request.extensions().get::<AuthenticatedConnection>() else {
        return (StatusCode::UNAUTHORIZED, [(header::CONNECTION, "close")]).into_response();
    };
    if request.headers().contains_key(header::ORIGIN) {
        return (StatusCode::FORBIDDEN, [(header::CONNECTION, "close")]).into_response();
    }
    let _guard = match network.pairing.authorize(&connection.device_id).await {
        Ok(guard) => Arc::new(guard),
        Err(error) => {
            return (
                StatusCode::FORBIDDEN,
                [(header::CONNECTION, "close")],
                Json(serde_json::json!({"code":"pairing_required","error":error.to_string()})),
            )
                .into_response()
        }
    };
    request.extensions_mut().insert(_guard.clone());
    next.run(request).await
}
async fn pair_start_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Json(request): Json<crate::pairing::PairStart>,
) -> Result<Json<crate::pairing::PairChallenge>, ApiError> {
    Ok(Json(network.pairing.begin(
        &connection.device_id,
        connection.address.ip(),
        request,
    )?))
}
async fn pair_finish_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Json(request): Json<PairFinishRequest>,
) -> Result<Json<crate::pairing::PairReceipt>, ApiError> {
    let version = request.sender.hello.app_version.clone();
    let peer = network.observe_endpoint(&connection, request.sender)?;
    let receipt = network.pairing.finish(&peer, request.proof).await?;
    network.remember(&peer)?;
    network.store.remember_device(&peer, &version)?;
    Ok(Json(receipt))
}
async fn text_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Json(request): Json<TextRequest>,
) -> Result<Json<TextAck>, ApiError> {
    ensure_text(&request.id, &request.text)?;
    let peer = network.observe_endpoint(&connection, request.sender)?;
    network
        .store
        .receive_chat(&peer, &request.id, &request.text)?;
    Ok(Json(TextAck { id: request.id }))
}
fn ensure_text(id: &str, text: &str) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok() && !text.trim().is_empty() && text.len() <= 64 * 1024,
        "消息标识无效或文字超过 64 KiB"
    );
    Ok(())
}
async fn create_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Extension(lease): Extension<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    Json(request): Json<CreateTransfer>,
) -> Result<Json<TransferRecord>, ApiError> {
    let peer = network.observe_endpoint(&connection, request.sender)?;
    Ok(Json(
        network
            .receiver
            .authorized(lease)
            .create_with_options(request.manifest, peer, request.options)
            .await?,
    ))
}
async fn status_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Extension(lease): Extension<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    Path(id): Path<String>,
) -> Result<Json<TransferRecord>, ApiError> {
    Ok(Json(
        network
            .receiver
            .authorized(lease)
            .status(&id, &connection.device_id)
            .await?,
    ))
}
async fn chunk_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Extension(lease): Extension<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    Path((id, file_id, index)): Path<(String, String, u64)>,
    bytes: Bytes,
) -> Result<Json<ChunkAck>, ApiError> {
    let record = network
        .receiver
        .authorized(lease)
        .put_chunk(&id, &connection.device_id, &file_id, index, bytes)
        .await?;
    Ok(Json(ChunkAck {
        completed_bytes: record.completed_bytes,
        state: record.state,
    }))
}
async fn complete_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Extension(lease): Extension<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    Path(id): Path<String>,
) -> Result<Json<TransferRecord>, ApiError> {
    Ok(Json(
        network
            .receiver
            .authorized(lease)
            .complete(&id, &connection.device_id)
            .await?,
    ))
}
async fn control_handler(
    State(network): State<Arc<Network>>,
    Extension(connection): Extension<AuthenticatedConnection>,
    Extension(lease): Extension<Arc<tokio::sync::OwnedRwLockReadGuard<()>>>,
    Path(id): Path<String>,
    Json(control): Json<Control>,
) -> Result<Json<TransferRecord>, ApiError> {
    Ok(Json(
        network
            .receiver
            .authorized(lease)
            .control(&id, &connection.device_id, &control.action)
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn locally_rejected_create_never_records_an_uncertain_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(root.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(root.path()).unwrap());
        let receiver = Arc::new(Receiver::new(store.clone()));
        let network = Network::new(identity, store.clone(), receiver);
        let peer = PeerEndpoint {
            device_id: "a".repeat(64),
            fingerprint: "a".repeat(64),
            device_name: "peer".into(),
            address: "invalid endpoint".into(),
        };
        // Exercise transport preflight directly without a large file fixture.
        // The first request fails its encoded body limit; the second fails
        // client setup. Neither can have reached the remote transfer handler.
        let mut manifest = TransferManifest {
            id: "x".repeat(CHUNK_SIZE as usize),
            chunk_size: CHUNK_SIZE,
            total_bytes: 0,
            entries: vec![],
        };
        let marker = "create-pending:never-dispatched";
        let error = network
            .send_create_with_dispatch(&peer, &manifest, || store.put(marker, &true))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("8 MiB"));
        assert!(store.get::<bool>(marker).unwrap().is_none());
        manifest.id = uuid::Uuid::new_v4().to_string();
        assert!(network
            .send_create_with_dispatch(&peer, &manifest, || store.put(marker, &true))
            .await
            .is_err());
        assert!(store.get::<bool>(marker).unwrap().is_none());
    }

    #[test]
    fn compatibility_rejects_wrong_product_protocol_and_version() {
        let mut hello = PeerHello {
            product: "FileMaster".into(),
            device_id: "a".repeat(64),
            device_name: "node".into(),
            app_version: APP_VERSION.into(),
            min_peer_version: MIN_VERSION.into(),
            protocol_versions: vec![PROTOCOL_VERSION],
            capabilities: vec![
                "resume-sha256".into(),
                "directories".into(),
                "mutual-tls".into(),
                "device-pairing-v1".into(),
            ],
            receive_enabled: true,
        };
        assert!(compatible(&hello).is_ok());
        hello.product = "Other".into();
        assert!(compatible(&hello).is_err());
        hello.product = "FileMaster".into();
        hello.protocol_versions = vec![99];
        assert!(compatible(&hello).is_err());
        hello.protocol_versions = vec![PROTOCOL_VERSION];
        hello.min_peer_version = "999.0.0".into();
        assert!(compatible(&hello).is_err());
        hello.min_peer_version = MIN_VERSION.into();
        hello.app_version = "0.0.1".into();
        assert!(compatible(&hello).is_err());
        hello.app_version = APP_VERSION.into();
        hello.capabilities.clear();
        assert!(compatible(&hello).is_err());
    }
    #[test]
    fn automatic_endpoint_and_client_caches_evict_without_rejecting_new_peers() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(root.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(root.path()).unwrap());
        let receiver = Arc::new(Receiver::new(store.clone()));
        let network = Network::new(identity, store.clone(), receiver);
        let client = reqwest::Client::new();
        for index in 0..MAX_KNOWN_PEERS + 5 {
            let id = format!("{index:064x}");
            let peer = PeerEndpoint {
                address: format!("127.0.0.1:{}", 40000 + index),
                device_id: id.clone(),
                fingerprint: id.clone(),
                device_name: format!("endpoint {index}"),
            };
            network.remember(&peer).unwrap();
            network
                .cache_client(&id, peer.address, client.clone())
                .unwrap();
        }
        let peers = network.known_peers().unwrap();
        assert_eq!(peers.len(), MAX_KNOWN_PEERS);
        assert!(!peers.iter().any(|p| p.device_id == format!("{:064x}", 0)));
        let mut updated = peers[0].clone();
        updated.address = "127.0.0.1:45000".into();
        network.remember(&updated).unwrap();
        let persisted = Store::new(root.path())
            .unwrap()
            .list::<PeerEndpoint>("known:")
            .unwrap();
        assert_eq!(persisted.len(), MAX_KNOWN_PEERS);
        assert!(persisted.contains(&updated));
        let clients = network.clients.lock().unwrap();
        assert_eq!(clients.len(), MAX_CACHED_CLIENTS);
        assert!(clients.contains_key(&format!("{:064x}", MAX_KNOWN_PEERS + 4)));
    }

    #[test]
    fn addresses_are_direct_ipv4_only() {
        assert_eq!(parse_address("192.0.2.12").unwrap().port(), DEFAULT_PORT);
        assert_eq!(parse_address("127.0.0.1:39999").unwrap().port(), 39999);
        for invalid in [
            "https://192.0.2.12",
            "example.com",
            "[::1]:39871",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.12:0",
        ] {
            assert!(parse_address(invalid).is_err(), "{invalid}");
        }
    }
}
