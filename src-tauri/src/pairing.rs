//! One-time, identity-bound OPAQUE device pairing. Verification codes never leave memory.
use crate::{
    identity::Identity,
    model::{PeerEndpoint, TransferRecord},
    storage::Store,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use opaque_ke::{
    argon2::{Algorithm, Argon2, Params, Version},
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, ServerLogin, ServerLoginParameters, ServerRegistration,
    ServerSetup,
};
use rand::{rngs::OsRng, Rng, RngCore};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use zeroize::{Zeroize, Zeroizing};

const DOMAIN: &[u8] = b"FileMaster-Device-Pairing-v1";
const TTL: Duration = Duration::from_secs(300);
const CHALLENGE_TTL: Duration = Duration::from_secs(30);
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MIGRATION: &str = "pairing:migration:legacy-v1";

#[derive(Clone, Serialize, Deserialize)]
pub struct Authorization {
    pub local_device_id: String,
    pub peer_device_id: String,
    pub pair_id: String,
    pub source: String,
    pub authorized: bool,
    pub updated_at: i64,
}
#[derive(Serialize)]
pub struct PairingCode {
    pub code: String,
    pub expires_at: i64,
    pub attempts_remaining: u32,
}
#[derive(Serialize)]
pub struct PairingCodeStatus {
    pub active: bool,
    pub attempts_remaining: u32,
    pub exhausted: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairStart {
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairChallenge {
    pub id: String,
    pub epoch: String,
    pub message: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairFinish {
    pub id: String,
    pub message: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PairReceipt {
    pub id: String,
    pub device_id: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingConfirmation {
    pub peer: PeerEndpoint,
    pub finish: PairFinish,
    pub local_device_id: String,
    /// The grant (including a revocation tombstone) present when KE3 was verified.
    /// A later revocation changes this value even across process restarts.
    pub authorization_epoch: Option<String>,
}

struct Suite;
impl CipherSuite for Suite {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2::Sha512>;
    type Ksf = Argon2<'static>;
}
struct Credential {
    setup: ServerSetup<Suite>,
    registration: ServerRegistration<Suite>,
    epoch: String,
    expires: Instant,
    attempts: u32,
}
struct Pending {
    peer: String,
    epoch: String,
    expires: Instant,
    context: Vec<u8>,
    state: ServerLogin<Suite>,
}
struct Rate {
    since: Instant,
    count: u32,
}
struct Inner {
    revision: u64,
    fresh_pending: HashMap<String, String>,
    credential: Option<Credential>,
    pending: HashMap<String, Pending>,
    sources: HashMap<IpAddr, Rate>,
    global: Rate,
}
pub struct ClientState(ClientLogin<Suite>);
pub struct Pairing {
    store: Arc<Store>,
    identity: Arc<Identity>,
    error: Option<String>,
    inner: Mutex<Inner>,
    gates: Mutex<HashMap<String, Weak<RwLock<()>>>>,
}

fn authorization(store: &Store, local_id: &str, peer_id: &str) -> Result<Authorization> {
    ensure!(
        !store.is_peer_blocked(peer_id),
        "设备配对已解除，请重新验证"
    );
    ensure!(
        valid_id(local_id) && valid_id(peer_id) && peer_id != local_id,
        "设备身份无效"
    );
    let grant: Authorization = store
        .get(&format!("pairing:grant:{peer_id}"))?
        .context("需要验证设备，请输入对方生成的验证码")?;
    ensure!(
        grant.authorized && grant.local_device_id == local_id && grant.peer_device_id == peer_id,
        "设备配对已解除，请重新验证"
    );
    Ok(grant)
}
pub fn ensure_authorized(store: &Store, local_id: &str, peer_id: &str) -> Result<()> {
    authorization(store, local_id, peer_id).map(|_| ())
}
/// Legacy endpoint caches preserve transfers, but never prove consent to desktop access.
/// Check the stored source on every request, including grants migrated by older 0.5.0 builds.
pub fn ensure_remote_authorized(store: &Store, local_id: &str, peer_id: &str) -> Result<()> {
    let grant = authorization(store, local_id, peer_id)?;
    ensure!(
        grant.source == "code",
        "远控需要重新验证设备，请输入对方生成的六位验证码"
    );
    Ok(())
}
pub fn ensure_peer_authorized(store: &Store, peer_id: &str) -> Result<()> {
    let local: String = store
        .get("pairing:local_id")?
        .context("设备配对服务尚未初始化")?;
    ensure_authorized(store, &local, peer_id)
}
impl Pairing {
    pub fn new(store: Arc<Store>, identity: Arc<Identity>) -> Arc<Self> {
        let initialization = (|| -> Result<()> {
            if store.get::<bool>(MIGRATION)?.unwrap_or(false) {
                store.put("pairing:local_id", &identity.device_id)?;
                return Ok(());
            }
            let mut peers = BTreeMap::new();
            for peer in store.list::<PeerEndpoint>("known:")? {
                peers.insert(peer.device_id.clone(), peer);
            }
            for task in store.list::<TransferRecord>("task:")? {
                peers.insert(task.peer.device_id.clone(), task.peer);
            }
            let mut entries = Vec::new();
            for id in peers
                .keys()
                .filter(|id| valid_id(id) && **id != identity.device_id)
            {
                let grant = Authorization {
                    local_device_id: identity.device_id.clone(),
                    peer_device_id: id.clone(),
                    pair_id: random_id(),
                    source: "legacy".into(),
                    authorized: true,
                    updated_at: now(),
                };
                entries.push((
                    format!("pairing:grant:{id}"),
                    serde_json::to_string(&grant)?,
                ));
            }
            store.put_batch_once(MIGRATION, &entries)?;
            store.put("pairing:local_id", &identity.device_id)?;
            Ok(())
        })();
        Arc::new(Self {
            store,
            identity,
            error: initialization
                .err()
                .map(|_| "设备授权迁移失败，请检查本机数据目录".into()),
            inner: Mutex::new(Inner {
                revision: 0,
                fresh_pending: HashMap::new(),
                credential: None,
                pending: HashMap::new(),
                sources: HashMap::new(),
                global: Rate {
                    since: Instant::now(),
                    count: 0,
                },
            }),
            gates: Mutex::new(HashMap::new()),
        })
    }
    pub fn ensure_initialized(&self) -> Result<()> {
        if let Some(error) = &self.error {
            bail!("{error}");
        }
        Ok(())
    }
    pub fn is_paired(&self, peer_id: &str) -> bool {
        self.ensure(peer_id).is_ok()
    }
    pub fn is_remote_authorized(&self, peer_id: &str) -> bool {
        self.ensure_initialized().is_ok()
            && ensure_remote_authorized(&self.store, &self.identity.device_id, peer_id).is_ok()
    }
    pub fn ensure(&self, peer_id: &str) -> Result<()> {
        self.ensure_initialized()?;
        ensure_authorized(&self.store, &self.identity.device_id, peer_id)
    }
    fn gate(&self, peer_id: &str) -> Arc<RwLock<()>> {
        let mut gates = self.gates.lock().unwrap();
        gates.retain(|_, lock| lock.strong_count() > 0);
        if let Some(gate) = gates.get(peer_id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(RwLock::new(()));
        gates.insert(peer_id.into(), Arc::downgrade(&gate));
        gate
    }
    pub async fn authorize(&self, peer_id: &str) -> Result<OwnedRwLockReadGuard<()>> {
        let guard = self.gate(peer_id).read_owned().await;
        self.ensure(peer_id)?;
        Ok(guard)
    }
    pub async fn revoke(&self, peer_id: &str) -> Result<()> {
        self.ensure_initialized()?;
        ensure!(valid_id(peer_id), "设备身份无效");
        // Deny new requests and active remote input before draining old file IO.
        // This in-memory barrier remains closed even if SQLite cannot persist.
        self.store.block_peer(peer_id);
        let persisted = {
            let mut inner = self.inner.lock().unwrap();
            self.store.block_peer(peer_id);
            inner.revision = inner.revision.wrapping_add(1);
            inner.fresh_pending.clear();
            inner.pending.clear();
            inner.credential = None;
            let grant = Authorization {
                local_device_id: self.identity.device_id.clone(),
                peer_device_id: peer_id.into(),
                pair_id: random_id(),
                source: "revoked".into(),
                authorized: false,
                updated_at: now(),
            };
            self.store.put_and_remove(
                &format!("pairing:grant:{peer_id}"),
                &grant,
                &format!("pairing:pending:{peer_id}"),
            )
        };
        let _gate = self.gate(peer_id).write_owned().await;
        persisted.context("本次会话已停止授权，但保存解除配对失败；重启前请重试")
    }
    pub fn generate_code(&self) -> Result<PairingCode> {
        self.ensure_initialized()?;
        let mut inner = self.inner.lock().unwrap();
        inner.pending.clear();
        inner.credential = None;
        let code = Zeroizing::new(format!("{:06}", OsRng.gen_range(0..1_000_000u32)));
        let setup = ServerSetup::<Suite>::new(&mut OsRng);
        let request = ClientRegistration::<Suite>::start(&mut OsRng, code.as_bytes())
            .map_err(|_| anyhow!("无法生成配对验证码"))?;
        let response = ServerRegistration::<Suite>::start(&setup, request.message, DOMAIN)
            .map_err(|_| anyhow!("无法生成配对验证码"))?;
        let ksf = ksf()?;
        let mut registered = request
            .state
            .finish(
                &mut OsRng,
                code.as_bytes(),
                response.message,
                ClientRegistrationFinishParameters::new(
                    identifiers(&self.identity.device_id),
                    Some(&ksf),
                ),
            )
            .map_err(|_| anyhow!("无法生成配对验证码"))?;
        registered.export_key.as_mut_slice().zeroize();
        inner.credential = Some(Credential {
            setup,
            registration: ServerRegistration::finish(registered.message),
            epoch: random_id(),
            expires: Instant::now() + TTL,
            attempts: 0,
        });
        Ok(PairingCode {
            code: code.to_string(),
            expires_at: now() + TTL.as_secs() as i64,
            attempts_remaining: 5,
        })
    }
    pub fn code_status(&self) -> Result<PairingCodeStatus> {
        self.ensure_initialized()?;
        let inner = self.inner.lock().unwrap();
        let credential = inner
            .credential
            .as_ref()
            .filter(|c| c.expires > Instant::now());
        let attempts_remaining = credential.map_or(0, |c| 5u32.saturating_sub(c.attempts));
        Ok(PairingCodeStatus {
            active: attempts_remaining > 0,
            attempts_remaining,
            exhausted: credential.is_some_and(|c| c.attempts >= 5),
        })
    }
    pub fn cancel_code(&self) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.credential = None;
        inner.pending.clear();
        Ok(())
    }
    pub fn begin(
        &self,
        peer_id: &str,
        source: IpAddr,
        request: PairStart,
    ) -> Result<PairChallenge> {
        self.ensure_initialized()?;
        ensure!(
            valid_id(peer_id) && peer_id != self.identity.device_id,
            "设备身份无效"
        );
        let bytes = decode(&request.message)?;
        let request =
            CredentialRequest::<Suite>::deserialize(&bytes).map_err(|_| anyhow!("配对请求无效"))?;
        ensure!(request.serialize().len() == bytes.len(), "配对请求长度无效");
        let current = Instant::now();
        let mut inner = self.inner.lock().unwrap();
        charge(&mut inner, source, current)?;
        inner.pending.retain(|_, pending| pending.expires > current);
        let credential = inner
            .credential
            .as_mut()
            .context("请在对方电脑打开“连接新电脑”生成验证码")?;
        ensure!(
            credential.expires > current,
            "验证码已过期，请在对方电脑重新生成"
        );
        ensure!(
            credential.attempts < 5,
            "验证码尝试次数已用完，请在对方电脑重新生成"
        );
        credential.attempts += 1;
        let id = random_id();
        let epoch = credential.epoch.clone();
        let context = context(peer_id, &self.identity.device_id, &id, &epoch)?;
        let started = ServerLogin::start(
            &mut OsRng,
            &credential.setup,
            Some(credential.registration.clone()),
            request,
            DOMAIN,
            ServerLoginParameters {
                context: Some(&context),
                identifiers: identifiers(&self.identity.device_id),
            },
        )
        .map_err(|_| anyhow!("配对请求无效"))?;
        let expires = (current + CHALLENGE_TTL).min(credential.expires);
        let message = STANDARD.encode(started.message.serialize());
        inner.pending.insert(
            id.clone(),
            Pending {
                peer: peer_id.into(),
                epoch: epoch.clone(),
                expires,
                context,
                state: started.state,
            },
        );
        Ok(PairChallenge { id, epoch, message })
    }
    pub async fn finish(&self, peer: &PeerEndpoint, request: PairFinish) -> Result<PairReceipt> {
        self.ensure_initialized()?;
        ensure!(valid_id(&request.id), "配对请求标识无效");
        let _gate = self.gate(&peer.device_id).write_owned().await;
        let mut inner = self.inner.lock().unwrap();
        if let Some(receipt) = self.receipt(&peer.device_id, &request.id)? {
            return Ok(receipt);
        }
        let pending = inner
            .pending
            .remove(&request.id)
            .context("配对已过期或已使用，请重新输入验证码")?;
        ensure!(
            pending.peer == peer.device_id && pending.expires > Instant::now(),
            "配对已过期或设备身份不符"
        );
        ensure!(
            inner
                .credential
                .as_ref()
                .is_some_and(|c| c.epoch == pending.epoch && c.expires > Instant::now()),
            "验证码已过期或已刷新"
        );
        let bytes = decode(&request.message)?;
        let message = CredentialFinalization::<Suite>::deserialize(&bytes)
            .map_err(|_| anyhow!("验证码验证失败"))?;
        ensure!(message.serialize().len() == bytes.len(), "配对响应长度无效");
        let mut result = pending
            .state
            .finish(
                message,
                ServerLoginParameters {
                    context: Some(&pending.context),
                    identifiers: identifiers(&self.identity.device_id),
                },
            )
            .map_err(|_| anyhow!("验证码验证失败"))?;
        result.session_key.as_mut_slice().zeroize();
        // The grant itself is the durable receipt; revoke replaces its pair_id.
        self.grant(&peer.device_id, &request.id, "code")?;
        inner.credential = None;
        inner.pending.clear();
        Ok(PairReceipt {
            id: request.id,
            device_id: self.identity.device_id.clone(),
        })
    }
    pub fn receipt(&self, peer_id: &str, pair_id: &str) -> Result<Option<PairReceipt>> {
        if self.store.is_peer_blocked(peer_id) {
            return Ok(None);
        }
        let grant: Option<Authorization> = self.store.get(&format!("pairing:grant:{peer_id}"))?;
        Ok(grant
            .filter(|g| {
                g.authorized
                    && g.local_device_id == self.identity.device_id
                    && g.peer_device_id == peer_id
                    && g.pair_id == pair_id
            })
            .map(|g| PairReceipt {
                id: g.pair_id,
                device_id: self.identity.device_id.clone(),
            }))
    }
    fn new_grant(&self, peer_id: &str, pair_id: &str, source: &str) -> Authorization {
        Authorization {
            local_device_id: self.identity.device_id.clone(),
            peer_device_id: peer_id.into(),
            pair_id: pair_id.into(),
            source: source.into(),
            authorized: true,
            updated_at: now(),
        }
    }
    fn grant(&self, peer_id: &str, pair_id: &str, source: &str) -> Result<()> {
        let grant = self.new_grant(peer_id, pair_id, source);
        self.store
            .put(&format!("pairing:grant:{peer_id}"), &grant)?;
        self.store.unblock_peer(peer_id);
        Ok(())
    }
    pub fn revision(&self) -> u64 {
        self.inner.lock().unwrap().revision
    }
    pub async fn save_pending(
        &self,
        peer: PeerEndpoint,
        finish: PairFinish,
        revision: u64,
    ) -> Result<()> {
        let _gate = self.gate(&peer.device_id).write_owned().await;
        let mut inner = self.inner.lock().unwrap();
        ensure!(inner.revision == revision, "设备授权已改变，请重新发起配对");
        let grant: Option<Authorization> = self
            .store
            .get(&format!("pairing:grant:{}", peer.device_id))?;
        self.store.put(
            &format!("pairing:pending:{}", peer.device_id),
            &PendingConfirmation {
                peer: peer.clone(),
                finish: finish.clone(),
                local_device_id: self.identity.device_id.clone(),
                authorization_epoch: grant.map(|grant| grant.pair_id),
            },
        )?;
        inner.fresh_pending.insert(peer.device_id, finish.id);
        Ok(())
    }
    pub fn pending(&self, peer_id: &str) -> Result<Option<PendingConfirmation>> {
        let inner = self.inner.lock().unwrap();
        let pending: Option<PendingConfirmation> =
            self.store.get(&format!("pairing:pending:{peer_id}"))?;
        let Some(pending) = pending else {
            return Ok(None);
        };
        if !self.pending_epoch_matches(peer_id, &pending)?
            || (self.store.is_peer_blocked(peer_id)
                && inner.fresh_pending.get(peer_id) != Some(&pending.finish.id))
        {
            return Ok(None);
        }
        Ok(Some(pending))
    }
    fn pending_epoch_matches(&self, peer_id: &str, pending: &PendingConfirmation) -> Result<bool> {
        if pending.local_device_id != self.identity.device_id || pending.peer.device_id != peer_id {
            return Ok(false);
        }
        let grant: Option<Authorization> = self.store.get(&format!("pairing:grant:{peer_id}"))?;
        // The second case permits an idempotent confirmation left over after an
        // older non-atomic grant write, but never after a newer revoked tombstone.
        Ok(
            grant.as_ref().map(|g| &g.pair_id) == pending.authorization_epoch.as_ref()
                || grant.is_some_and(|g| {
                    g.authorized
                        && g.local_device_id == self.identity.device_id
                        && g.peer_device_id == peer_id
                        && g.pair_id == pending.finish.id
                }),
        )
    }
    pub async fn confirm(&self, peer: &PeerEndpoint, receipt: PairReceipt) -> Result<()> {
        let _gate = self.gate(&peer.device_id).write_owned().await;
        let mut inner = self.inner.lock().unwrap();
        let pending: PendingConfirmation = self
            .store
            .get(&format!("pairing:pending:{}", peer.device_id))?
            .context("配对确认已失效")?;
        ensure!(
            self.pending_epoch_matches(&peer.device_id, &pending)?
                && (!self.store.is_peer_blocked(&peer.device_id)
                    || inner.fresh_pending.get(&peer.device_id) == Some(&pending.finish.id)),
            "配对已解除，请重新发起验证"
        );
        ensure!(
            receipt.device_id == peer.device_id && receipt.id == pending.finish.id,
            "配对回执身份不符"
        );
        self.store.put_and_remove(
            &format!("pairing:grant:{}", peer.device_id),
            &self.new_grant(&peer.device_id, &receipt.id, "code"),
            &format!("pairing:pending:{}", peer.device_id),
        )?;
        self.store.unblock_peer(&peer.device_id);
        inner.fresh_pending.remove(&peer.device_id);
        Ok(())
    }
}

pub fn client_start(code: &str) -> Result<(ClientState, PairStart)> {
    validate_code(code)?;
    let start = ClientLogin::<Suite>::start(&mut OsRng, code.as_bytes())
        .map_err(|_| anyhow!("无法开始配对"))?;
    Ok((
        ClientState(start.state),
        PairStart {
            message: STANDARD.encode(start.message.serialize()),
        },
    ))
}
pub fn client_finish(
    state: ClientState,
    code: &str,
    challenge: &PairChallenge,
    client_id: &str,
    server_id: &str,
) -> Result<PairFinish> {
    validate_code(code)?;
    let context = context(client_id, server_id, &challenge.id, &challenge.epoch)?;
    let bytes = decode(&challenge.message)?;
    let response = CredentialResponse::<Suite>::deserialize(&bytes)
        .map_err(|_| anyhow!("对方配对响应无效"))?;
    ensure!(
        response.serialize().len() == bytes.len(),
        "配对响应长度无效"
    );
    let ksf = ksf()?;
    let mut result = state
        .0
        .finish(
            &mut OsRng,
            code.as_bytes(),
            response,
            ClientLoginFinishParameters::new(Some(&context), identifiers(server_id), Some(&ksf)),
        )
        .map_err(|_| anyhow!("验证码错误或对方设备身份验证失败"))?;
    result.session_key.as_mut_slice().zeroize();
    result.export_key.as_mut_slice().zeroize();
    Ok(PairFinish {
        id: challenge.id.clone(),
        message: STANDARD.encode(result.message.serialize()),
    })
}
fn validate_code(code: &str) -> Result<()> {
    ensure!(
        code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit()),
        "请输入六位数字验证码"
    );
    Ok(())
}
fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn random_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn identifiers(server: &str) -> Identifiers<'_> {
    Identifiers {
        client: Some(DOMAIN),
        server: Some(server.as_bytes()),
    }
}
fn context(client: &str, server: &str, id: &str, epoch: &str) -> Result<Vec<u8>> {
    let mut context = DOMAIN.to_vec();
    for value in [client, server, id, epoch] {
        ensure!(valid_id(value), "设备或配对标识无效");
        context.push(0);
        context.extend_from_slice(value.as_bytes());
    }
    Ok(context)
}
fn decode(text: &str) -> Result<Vec<u8>> {
    ensure!(text.len() <= 1400, "配对消息过大");
    let bytes = STANDARD
        .decode(text)
        .map_err(|_| anyhow!("配对消息编码无效"))?;
    ensure!(bytes.len() <= 1024, "配对消息过大");
    Ok(bytes)
}
fn ksf() -> Result<Argon2<'static>> {
    Ok(Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(64 * 1024, 3, 1, None).map_err(|_| anyhow!("配对参数无效"))?,
    ))
}
fn charge(inner: &mut Inner, source: IpAddr, current: Instant) -> Result<()> {
    if current.duration_since(inner.global.since) >= RATE_WINDOW {
        inner.global = Rate {
            since: current,
            count: 0,
        };
    }
    inner
        .sources
        .retain(|_, value| current.duration_since(value.since) < RATE_WINDOW);
    ensure!(
        inner.global.count < 30
            && (inner.sources.contains_key(&source) || inner.sources.len() < 256),
        "配对请求过于频繁，请稍后重试"
    );
    let bucket = inner.sources.entry(source).or_insert(Rate {
        since: current,
        count: 0,
    });
    ensure!(bucket.count < 5, "配对尝试过于频繁，请一分钟后重试");
    bucket.count += 1;
    inner.global.count += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node() -> (tempfile::TempDir, Arc<Pairing>) {
        let root = tempfile::tempdir().unwrap();
        let pairing = reopen(&root);
        (root, pairing)
    }
    fn reopen(root: &tempfile::TempDir) -> Arc<Pairing> {
        let store = Arc::new(Store::new(root.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(root.path()).unwrap());
        Pairing::new(store, identity)
    }
    fn endpoint(pair: &Pairing) -> PeerEndpoint {
        PeerEndpoint {
            address: "127.0.0.1:39871".into(),
            device_id: pair.identity.device_id.clone(),
            fingerprint: pair.identity.device_id.clone(),
            device_name: "test".into(),
        }
    }
    fn proof(client: &Pairing, server: &Pairing, code: &str) -> PairFinish {
        let (state, start) = client_start(code).unwrap();
        let challenge = server
            .begin(
                &client.identity.device_id,
                "127.0.0.1".parse().unwrap(),
                start,
            )
            .unwrap();
        client_finish(
            state,
            code,
            &challenge,
            &client.identity.device_id,
            &server.identity.device_id,
        )
        .unwrap()
    }
    #[tokio::test]
    async fn one_time_pairing_is_mutual_durable_and_revocation_cannot_replay_receipt() {
        let (_a_root, a) = node();
        let (b_root, b) = node();
        let code = b.generate_code().unwrap();
        assert_eq!(code.code.len(), 6);
        let finish = proof(&a, &b, &code.code);
        a.save_pending(endpoint(&b), finish.clone(), a.revision())
            .await
            .unwrap();
        let receipt = b.finish(&endpoint(&a), finish.clone()).await.unwrap();
        // Lost ACK, including after the receiver process restarts, reuses the same grant.
        drop(b);
        let b = reopen(&b_root);
        let retry = b.finish(&endpoint(&a), finish.clone()).await.unwrap();
        assert_eq!(retry.id, receipt.id);
        a.confirm(&endpoint(&b), retry).await.unwrap();
        assert!(a.is_paired(&b.identity.device_id) && b.is_paired(&a.identity.device_id));
        assert!(a.is_remote_authorized(&b.identity.device_id));
        assert!(b.is_remote_authorized(&a.identity.device_id));
        assert!(a.pending(&b.identity.device_id).unwrap().is_none());
        b.revoke(&a.identity.device_id).await.unwrap();
        assert!(!b.is_paired(&a.identity.device_id));
        assert!(b.finish(&endpoint(&a), finish).await.is_err());
        drop(b);
        assert!(!reopen(&b_root).is_paired(&a.identity.device_id));
    }
    #[tokio::test]
    async fn stale_confirmation_cannot_cross_revocation_after_real_store_restart() {
        let (a_root, a) = node();
        let (_b_root, b) = node();
        let code = b.generate_code().unwrap();
        let finish = proof(&a, &b, &code.code);
        a.save_pending(endpoint(&b), finish.clone(), a.revision())
            .await
            .unwrap();
        let stale = a.pending(&b.identity.device_id).unwrap().unwrap();
        let receipt = b.finish(&endpoint(&a), finish).await.unwrap();
        a.revoke(&b.identity.device_id).await.unwrap();
        assert!(a
            .store
            .get::<PendingConfirmation>(&format!("pairing:pending:{}", b.identity.device_id))
            .unwrap()
            .is_none());
        // Recreate the old crash window: a newer durable revoked grant plus an
        // older pending KE3. Reopen the database, not only the Pairing wrapper.
        a.store
            .put(&format!("pairing:pending:{}", b.identity.device_id), &stale)
            .unwrap();
        drop(a);
        let a = reopen(&a_root);
        assert!(!a.store.is_peer_blocked(&b.identity.device_id));
        assert!(a.pending(&b.identity.device_id).unwrap().is_none());
        assert!(a.confirm(&endpoint(&b), receipt).await.is_err());
        assert!(!a.is_paired(&b.identity.device_id));

        // A new user-authorized proof is bound to the new tombstone and remains
        // recoverable after a restart, even though no fresh_pending map survives.
        let code = b.generate_code().unwrap();
        let finish = proof(&a, &b, &code.code);
        a.save_pending(endpoint(&b), finish.clone(), a.revision())
            .await
            .unwrap();
        let receipt = b.finish(&endpoint(&a), finish).await.unwrap();
        drop(a);
        let a = reopen(&a_root);
        assert!(a.pending(&b.identity.device_id).unwrap().is_some());
        a.confirm(&endpoint(&b), receipt).await.unwrap();
        assert!(a.is_paired(&b.identity.device_id));
    }
    #[tokio::test]
    async fn revocation_and_pending_removal_commit_atomically() {
        let (a_root, a) = node();
        let (_b_root, b) = node();
        let code = b.generate_code().unwrap();
        let finish = proof(&a, &b, &code.code);
        a.save_pending(endpoint(&b), finish.clone(), a.revision())
            .await
            .unwrap();
        let receipt = b.finish(&endpoint(&a), finish).await.unwrap();
        a.grant(&b.identity.device_id, &receipt.id, "code").unwrap();
        let database =
            rusqlite::Connection::open(a_root.path().join("filemaster.sqlite3")).unwrap();
        database.execute_batch("CREATE TRIGGER fail_pending_delete BEFORE DELETE ON kv WHEN OLD.key LIKE 'pairing:pending:%' BEGIN SELECT RAISE(ABORT, 'test delete failure'); END;").unwrap();
        assert!(a.revoke(&b.identity.device_id).await.is_err());
        assert!(!a.is_paired(&b.identity.device_id));
        let durable: Authorization = a
            .store
            .get(&format!("pairing:grant:{}", b.identity.device_id))
            .unwrap()
            .unwrap();
        assert!(durable.authorized);
        assert_eq!(durable.pair_id, receipt.id);
        assert!(a
            .store
            .get::<PendingConfirmation>(&format!("pairing:pending:{}", b.identity.device_id))
            .unwrap()
            .is_some());
        database
            .execute_batch("DROP TRIGGER fail_pending_delete;")
            .unwrap();
        a.revoke(&b.identity.device_id).await.unwrap();
        drop(database);
        drop(a);
        let a = reopen(&a_root);
        assert!(!a.is_paired(&b.identity.device_id));
        assert!(a.pending(&b.identity.device_id).unwrap().is_none());
        assert!(a.confirm(&endpoint(&b), receipt).await.is_err());
    }
    #[tokio::test]
    async fn failed_confirmation_cleanup_can_retry_after_real_store_restart() {
        let (a_root, a) = node();
        let (_b_root, b) = node();
        let code = b.generate_code().unwrap();
        let finish = proof(&a, &b, &code.code);
        a.save_pending(endpoint(&b), finish.clone(), a.revision())
            .await
            .unwrap();
        let receipt = b.finish(&endpoint(&a), finish).await.unwrap();
        let database =
            rusqlite::Connection::open(a_root.path().join("filemaster.sqlite3")).unwrap();
        database.execute_batch("CREATE TRIGGER fail_pending_delete BEFORE DELETE ON kv WHEN OLD.key LIKE 'pairing:pending:%' BEGIN SELECT RAISE(ABORT, 'test delete failure'); END;").unwrap();
        assert!(a.confirm(&endpoint(&b), receipt.clone()).await.is_err());
        assert!(!a.is_paired(&b.identity.device_id));
        assert!(a.pending(&b.identity.device_id).unwrap().is_some());
        database
            .execute_batch("DROP TRIGGER fail_pending_delete;")
            .unwrap();
        drop(database);
        drop(a);
        let a = reopen(&a_root);
        let pending = a.pending(&b.identity.device_id).unwrap().unwrap();
        let retry = b.finish(&endpoint(&a), pending.finish).await.unwrap();
        assert_eq!(retry.id, receipt.id);
        a.confirm(&endpoint(&b), retry).await.unwrap();
        assert!(a.is_paired(&b.identity.device_id));
        assert!(a.pending(&b.identity.device_id).unwrap().is_none());
    }
    #[test]
    fn abandoned_starts_consume_code_and_ip_budget_and_refresh_does_not_reset_rate() {
        let (_root, b) = node();
        let (_root_a, a) = node();
        let code = b.generate_code().unwrap();
        for _ in 0..5 {
            let (_, start) = client_start(&code.code).unwrap();
            b.begin(&a.identity.device_id, "127.0.0.1".parse().unwrap(), start)
                .unwrap();
        }
        let (_, start) = client_start(&code.code).unwrap();
        assert!(b
            .begin(&a.identity.device_id, "127.0.0.2".parse().unwrap(), start)
            .unwrap_err()
            .to_string()
            .contains("次数"));
        let refreshed = b.generate_code().unwrap();
        let (_, start) = client_start(&refreshed.code).unwrap();
        assert!(b
            .begin(&a.identity.device_id, "127.0.0.1".parse().unwrap(), start)
            .is_err());
    }
    #[tokio::test]
    async fn expired_refreshed_and_second_concurrent_proofs_cannot_authorize() {
        let (_ar, a) = node();
        let (_br, b) = node();
        let (_cr, c) = node();
        let code = b.generate_code().unwrap();
        let stale = proof(&a, &b, &code.code);
        b.generate_code().unwrap();
        assert!(b.finish(&endpoint(&a), stale).await.is_err());
        b.inner.lock().unwrap().credential.as_mut().unwrap().expires =
            Instant::now() - Duration::from_secs(1);
        let (_, start) = client_start("123456").unwrap();
        assert!(b
            .begin(&a.identity.device_id, "127.0.0.1".parse().unwrap(), start)
            .is_err());
        let code = b.generate_code().unwrap();
        let first = proof(&a, &b, &code.code);
        let second = proof(&c, &b, &code.code);
        b.finish(&endpoint(&a), first).await.unwrap();
        assert!(b.finish(&endpoint(&c), second).await.is_err());
    }
    #[test]
    fn wrong_code_and_tls_identity_relay_fail_before_pairing_grant() {
        let (_ar, a) = node();
        let (_br, b) = node();
        let (_cr, relay) = node();
        let code = b.generate_code().unwrap();
        let wrong = if code.code == "000000" {
            "000001"
        } else {
            "000000"
        };
        let (state, start) = client_start(wrong).unwrap();
        let challenge = b
            .begin(&a.identity.device_id, "127.0.0.1".parse().unwrap(), start)
            .unwrap();
        assert!(client_finish(
            state,
            wrong,
            &challenge,
            &a.identity.device_id,
            &b.identity.device_id
        )
        .is_err());
        let (state, start) = client_start(&code.code).unwrap();
        // A fake TLS endpoint forwards KE1 to B using its own certificate.
        let challenge = b
            .begin(
                &relay.identity.device_id,
                "127.0.0.1".parse().unwrap(),
                start,
            )
            .unwrap();
        assert!(client_finish(
            state,
            &code.code,
            &challenge,
            &a.identity.device_id,
            &relay.identity.device_id
        )
        .is_err());
        assert!(!b.is_paired(&a.identity.device_id) && !b.is_paired(&relay.identity.device_id));
    }
    #[tokio::test]
    async fn legacy_migration_happens_once_and_never_revives_revoked_or_new_cached_devices() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(root.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(root.path()).unwrap());
        let old = PeerEndpoint {
            address: "127.0.0.1:39871".into(),
            device_id: "a".repeat(64),
            fingerprint: "a".repeat(64),
            device_name: "old".into(),
        };
        store
            .put(&format!("known:{}", old.device_id), &old)
            .unwrap();
        let pair = Pairing::new(store.clone(), identity.clone());
        assert!(pair.is_paired(&old.device_id));
        assert!(!pair.is_remote_authorized(&old.device_id));
        pair.revoke(&old.device_id).await.unwrap();
        let mut new = old.clone();
        new.device_id = "b".repeat(64);
        new.fingerprint = new.device_id.clone();
        store
            .put(&format!("known:{}", new.device_id), &new)
            .unwrap();
        let reopened = Pairing::new(store, identity);
        assert!(!reopened.is_paired(&old.device_id));
        assert!(!reopened.is_paired(&new.device_id));
    }
    #[tokio::test]
    async fn failed_revocation_write_stays_closed_and_requires_a_fresh_proof() {
        let (_ar, a) = node();
        let (br, b) = node();
        let code = b.generate_code().unwrap();
        let old = proof(&a, &b, &code.code);
        b.finish(&endpoint(&a), old.clone()).await.unwrap();
        let database = rusqlite::Connection::open(br.path().join("filemaster.sqlite3")).unwrap();
        database.execute_batch("CREATE TRIGGER fail_revoke BEFORE UPDATE OF value ON kv WHEN NEW.key LIKE 'pairing:grant:%' BEGIN SELECT RAISE(ABORT, 'test write failure'); END;").unwrap();
        assert!(b.revoke(&a.identity.device_id).await.is_err());
        assert!(!b.is_paired(&a.identity.device_id));
        assert!(ensure_peer_authorized(&b.store, &a.identity.device_id).is_err());
        assert!(b.finish(&endpoint(&a), old).await.is_err());
        database.execute_batch("DROP TRIGGER fail_revoke;").unwrap();
        let code = b.generate_code().unwrap();
        let fresh = proof(&a, &b, &code.code);
        b.finish(&endpoint(&a), fresh).await.unwrap();
        assert!(b.is_paired(&a.identity.device_id));
    }
    #[tokio::test]
    async fn revoke_invalidates_a_local_pair_attempt_before_it_can_persist_confirmation() {
        let (_ar, a) = node();
        let (_br, b) = node();
        let revision = a.revision();
        let code = b.generate_code().unwrap();
        let finish = proof(&a, &b, &code.code);
        a.revoke(&b.identity.device_id).await.unwrap();
        assert!(a
            .save_pending(endpoint(&b), finish, revision)
            .await
            .is_err());
        assert!(!a.is_paired(&b.identity.device_id));
    }
    #[tokio::test]
    async fn revocation_waits_for_inflight_authorized_operations() {
        let (_ar, a) = node();
        let (_br, b) = node();
        b.grant(&a.identity.device_id, &random_id(), "code")
            .unwrap();
        let guard = b.authorize(&a.identity.device_id).await.unwrap();
        let copy = b.clone();
        let id = a.identity.device_id.clone();
        let task = tokio::spawn(async move {
            copy.revoke(&id).await.unwrap();
        });
        tokio::task::yield_now().await;
        assert!(!task.is_finished());
        drop(guard);
        task.await.unwrap();
        assert!(!b.is_paired(&a.identity.device_id));
    }
}
