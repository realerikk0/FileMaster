//! Password authentication for unattended desktop sessions.
//!
//! Only OPAQUE messages cross the peer connection. Registration runs locally,
//! and its server secrets are kept in the current user's native credential store.
//! A shared logical remote-control account is bound to the host's TLS identity;
//! each login also binds the actual TLS identities of both endpoints.
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use opaque_ke::{
    argon2::{Algorithm, Argon2, Params, Version},
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
    ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
    CredentialResponse, Identifiers, ServerLogin, ServerLoginParameters, ServerRegistration,
    ServerSetup,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

pub const MAX_AUTH_WIRE_BYTES: usize = 4096;
const MAX_MESSAGE_BYTES: usize = 1024;
const MAX_SECRET_BYTES: usize = 2048;
const CHALLENGE_TTL: Duration = Duration::from_secs(30);
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 16;
const MAX_RATE_SOURCES: usize = 256;
const MAX_ATTEMPTS_PER_IP: u32 = 5;
const MAX_ATTEMPTS_GLOBAL: u32 = 30;
const ACCOUNT: &[u8] = b"filemaster-unattended-v1";
const PROFILE: &str = "opaque-ristretto255-sha512-argon2id-64m-t3-p1-v1";
// This first protocol grants exactly this capability set. A later limited mode
// must use a distinct authenticated context, rather than trusting JSON flags.
const PERMISSIONS: &[u8] = b"view,input,monitor,clipboard-read,clipboard-write";
#[cfg(all(feature = "desktop", any(target_os = "macos", target_os = "windows")))]
const VAULT_SERVICE: &str = "com.filemaster.desktop.remote-auth.v1";

struct Suite;
impl CipherSuite for Suite {
    type OprfCs = opaque_ke::Ristretto255;
    type KeyExchange = opaque_ke::TripleDh<opaque_ke::Ristretto255, sha2::Sha512>;
    type Ksf = Argon2<'static>;
}

fn ksf() -> Result<Argon2<'static>> {
    Ok(Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(64 * 1024, 3, 1, None).map_err(|_| anyhow!("远控认证参数无效"))?,
    ))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthStart {
    pub message: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthChallenge {
    pub id: String,
    pub epoch: String,
    pub message: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthFinish {
    pub id: String,
    pub message: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AuthStatus {
    pub configured: bool,
    pub available: bool,
    pub error: Option<String>,
}

/// No Debug or Serialize implementation: the client handshake state is secret.
pub struct ClientAuthState {
    state: ClientLogin<Suite>,
}

/// A deliberately small interface also permits isolated authentication tests.
pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>>;
    fn save(&self, secret: &[u8]) -> Result<()>;
}

#[derive(Default)]
pub struct MemorySecretStore {
    value: Mutex<Option<Zeroizing<Vec<u8>>>>,
}
impl SecretStore for MemorySecretStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        Ok(lock(&self.value)?.as_ref().map(|value| value.to_vec()))
    }
    fn save(&self, secret: &[u8]) -> Result<()> {
        ensure!(secret.len() <= MAX_SECRET_BYTES, "远控凭据超过存储上限");
        *lock(&self.value)? = Some(Zeroizing::new(secret.to_vec()));
        Ok(())
    }
}

// This object never enters Settings, Snapshot or a remote response.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCredential {
    version: u32,
    profile: String,
    device_id: String,
    epoch: String,
    setup: String,
    registration: String,
}
impl Drop for StoredCredential {
    fn drop(&mut self) {
        self.setup.zeroize();
        self.registration.zeroize();
    }
}

struct Credential {
    setup: ServerSetup<Suite>,
    registration: ServerRegistration<Suite>,
    epoch: String,
}

struct Pending {
    peer_id: String,
    epoch: String,
    context: Vec<u8>,
    expires: Instant,
    state: ServerLogin<Suite>,
}

struct RateBucket {
    started: Instant,
    count: u32,
}
impl RateBucket {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            count: 0,
        }
    }
    fn reset_if_elapsed(&mut self, now: Instant) {
        if now.duration_since(self.started) >= RATE_WINDOW {
            *self = Self::new(now);
        }
    }
}

struct AuthInner {
    credential: Option<Credential>,
    configured: bool,
    error: Option<String>,
    pending: HashMap<String, Pending>,
    sources: HashMap<IpAddr, RateBucket>,
    global: RateBucket,
}

pub struct RemoteAuth {
    device_id: String,
    secret_store: Arc<dyn SecretStore>,
    // Serialize credential replacement independently of ordinary login work.
    edit: Mutex<()>,
    inner: Mutex<AuthInner>,
}

impl RemoteAuth {
    pub fn new(device_id: String, secret_store: Arc<dyn SecretStore>) -> Self {
        let loaded = validate_hex_id(&device_id).and_then(|_| secret_store.load());
        let mut configured = false;
        let (credential, error) = match loaded {
            Ok(Some(bytes)) => {
                configured = true;
                let bytes = Zeroizing::new(bytes);
                match decode_stored(&bytes, &device_id) {
                    Ok(credential) => (Some(credential), None),
                    Err(_) => (
                        None,
                        Some("远控凭据损坏或与本机身份不符，请在本机重新设置密码".into()),
                    ),
                }
            }
            Ok(None) => (None, None),
            // Do not forward a native credential-store error or secret-bearing
            // parser diagnostics to the regular application snapshot.
            Err(_) => (
                None,
                Some("无法读取系统远控凭据，请检查系统钥匙串或凭据管理器".into()),
            ),
        };
        Self {
            device_id,
            secret_store,
            edit: Mutex::new(()),
            inner: Mutex::new(AuthInner {
                credential,
                configured,
                error,
                pending: HashMap::new(),
                sources: HashMap::new(),
                global: RateBucket::new(Instant::now()),
            }),
        }
    }

    pub fn native(device_id: String) -> Self {
        let secret_store = default_secret_store(&device_id);
        Self::new(device_id, secret_store)
    }

    pub fn status(&self) -> AuthStatus {
        match self.inner.lock() {
            Ok(inner) => AuthStatus {
                configured: inner.configured,
                available: inner.credential.is_some() && inner.error.is_none(),
                error: inner.error.clone(),
            },
            Err(_) => AuthStatus {
                configured: false,
                available: false,
                error: Some("远控认证状态不可用，请重新启动应用".into()),
            },
        }
    }

    /// Local-only password registration. The caller must serialize this change
    /// with session activation and revoke active desktop sessions on success.
    pub fn set_password(&self, password: &str) -> Result<()> {
        validate_password(password)?;
        validate_hex_id(&self.device_id)?;
        let _edit = lock(&self.edit)?;
        let password = Zeroizing::new(password.as_bytes().to_vec());
        let mut rng = OsRng;
        let setup = ServerSetup::<Suite>::new(&mut rng);
        let started = ClientRegistration::<Suite>::start(&mut rng, &password)
            .map_err(|_| anyhow!("无法创建远控密码凭据"))?;
        let response = ServerRegistration::<Suite>::start(&setup, started.message, ACCOUNT)
            .map_err(|_| anyhow!("无法创建远控密码凭据"))?;
        let ksf = ksf()?;
        let mut registered = started
            .state
            .finish(
                &mut rng,
                &password,
                response.message,
                ClientRegistrationFinishParameters::new(identifiers(&self.device_id), Some(&ksf)),
            )
            .map_err(|_| anyhow!("无法创建远控密码凭据"))?;
        registered.export_key.as_mut_slice().zeroize();
        let registration = ServerRegistration::finish(registered.message);
        let epoch = random_id();
        let mut setup_bytes = setup.serialize();
        let mut registration_bytes = registration.serialize();
        let stored = StoredCredential {
            version: 1,
            profile: PROFILE.into(),
            device_id: self.device_id.clone(),
            epoch: epoch.clone(),
            setup: STANDARD.encode(setup_bytes.as_slice()),
            registration: STANDARD.encode(registration_bytes.as_slice()),
        };
        setup_bytes.as_mut_slice().zeroize();
        registration_bytes.as_mut_slice().zeroize();
        let encoded = Zeroizing::new(serde_json::to_vec(&stored)?);
        ensure!(encoded.len() <= MAX_SECRET_BYTES, "远控凭据超过存储上限");
        // Once a write is attempted, an ambiguous OS result must fail closed:
        // the old in-memory password must not outlive a possibly changed vault.
        let persisted = (|| -> Result<Credential> {
            self.secret_store.save(&encoded)?;
            let saved = Zeroizing::new(self.secret_store.load()?.context("凭据保存后无法读取")?);
            ensure!(
                saved.as_slice() == encoded.as_slice(),
                "系统凭据保存校验失败"
            );
            decode_stored(&saved, &self.device_id)
        })();
        let mut inner = lock(&self.inner)?;
        inner.pending.clear();
        match persisted {
            Ok(credential) => {
                inner.credential = Some(credential);
                inner.configured = true;
                inner.error = None;
                Ok(())
            }
            Err(_) => {
                inner.credential = None;
                inner.error = Some("无法安全保存系统远控凭据，远控已停止，请重新设置密码".into());
                bail!("无法安全保存系统远控凭据，远控已停止，请重新设置密码")
            }
        }
    }

    pub fn begin(
        &self,
        peer_id: &str,
        source: IpAddr,
        request: AuthStart,
    ) -> Result<AuthChallenge> {
        validate_hex_id(peer_id)?;
        ensure!(peer_id != self.device_id, "不能远程连接本机自身");
        let bytes = decode_message(&request.message)?;
        let request = CredentialRequest::<Suite>::deserialize(&bytes)
            .map_err(|_| anyhow!("远控认证请求无效"))?;
        ensure!(
            request.serialize().len() == bytes.len(),
            "远控认证请求长度无效"
        );
        let now = Instant::now();
        let mut inner = lock(&self.inner)?;
        ensure!(
            inner.credential.is_some() && inner.error.is_none(),
            "本机远控密码尚未配置或不可用"
        );
        inner.pending.retain(|_, pending| pending.expires > now);
        ensure!(
            inner.pending.len() < MAX_PENDING,
            "远控认证请求过多，请稍后重试"
        );
        charge_attempt(&mut inner, source, now)?;
        let credential = inner.credential.as_ref().context("远控凭据不可用")?;
        let id = random_id();
        let epoch = credential.epoch.clone();
        let context = login_context(peer_id, &self.device_id, &id, &epoch)?;
        let started = ServerLogin::start(
            &mut OsRng,
            &credential.setup,
            Some(credential.registration.clone()),
            request,
            ACCOUNT,
            ServerLoginParameters {
                context: Some(&context),
                identifiers: identifiers(&self.device_id),
            },
        )
        .map_err(|_| anyhow!("远控认证请求无效"))?;
        let message = STANDARD.encode(started.message.serialize());
        inner.pending.insert(
            id.clone(),
            Pending {
                peer_id: peer_id.to_owned(),
                epoch: epoch.clone(),
                context,
                expires: now + CHALLENGE_TTL,
                state: started.state,
            },
        );
        Ok(AuthChallenge { id, epoch, message })
    }

    /// Atomically consumes the challenge and validates its current credential
    /// epoch. Session allocation after this call must share the manager's
    /// lifecycle lock with password changes and remote-disable operations.
    pub fn finish(&self, peer_id: &str, request: AuthFinish) -> Result<()> {
        validate_hex_id(peer_id)?;
        validate_hex_id(&request.id)?;
        let mut inner = lock(&self.inner)?;
        let pending = inner
            .pending
            .remove(&request.id)
            .context("远控认证已过期或已使用，请重新连接")?;
        ensure!(
            pending.peer_id == peer_id && pending.expires > Instant::now(),
            "远控认证已过期或设备身份不符"
        );
        ensure!(
            inner.error.is_none()
                && inner
                    .credential
                    .as_ref()
                    .is_some_and(|credential| credential.epoch == pending.epoch),
            "远控密码已更改，请重新连接"
        );
        let bytes = decode_message(&request.message)?;
        let message = CredentialFinalization::<Suite>::deserialize(&bytes)
            .map_err(|_| anyhow!("远控密码认证失败"))?;
        ensure!(
            message.serialize().len() == bytes.len(),
            "远控认证响应长度无效"
        );
        let mut result = pending
            .state
            .finish(
                message,
                ServerLoginParameters {
                    context: Some(&pending.context),
                    identifiers: identifiers(&self.device_id),
                },
            )
            .map_err(|_| anyhow!("远控密码认证失败"))?;
        // Transport remains encrypted by the pinned mutual-TLS channel. Its
        // separate random session token is allocated by the session manager.
        result.session_key.as_mut_slice().zeroize();
        Ok(())
    }

    pub fn invalidate_pending(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending.clear();
        }
    }
}

pub fn client_start(password: &str) -> Result<(ClientAuthState, AuthStart)> {
    validate_password(password)?;
    let started = ClientLogin::<Suite>::start(&mut OsRng, password.as_bytes())
        .map_err(|_| anyhow!("无法开始远控密码认证"))?;
    Ok((
        ClientAuthState {
            state: started.state,
        },
        AuthStart {
            message: STANDARD.encode(started.message.serialize()),
        },
    ))
}

pub fn client_finish(
    state: ClientAuthState,
    password: &str,
    challenge: &AuthChallenge,
    client_id: &str,
    server_id: &str,
) -> Result<AuthFinish> {
    validate_password(password)?;
    let context = login_context(client_id, server_id, &challenge.id, &challenge.epoch)?;
    let bytes = decode_message(&challenge.message)?;
    let response = CredentialResponse::<Suite>::deserialize(&bytes)
        .map_err(|_| anyhow!("对方远控认证响应无效"))?;
    ensure!(
        response.serialize().len() == bytes.len(),
        "对方远控认证响应长度无效"
    );
    let ksf = ksf()?;
    let mut result = state
        .state
        .finish(
            &mut OsRng,
            password.as_bytes(),
            response,
            ClientLoginFinishParameters::new(Some(&context), identifiers(server_id), Some(&ksf)),
        )
        .map_err(|_| anyhow!("远控密码错误或对方设备身份验证失败"))?;
    result.session_key.as_mut_slice().zeroize();
    result.export_key.as_mut_slice().zeroize();
    Ok(AuthFinish {
        id: challenge.id.clone(),
        message: STANDARD.encode(result.message.serialize()),
    })
}

fn identifiers(server_id: &str) -> Identifiers<'_> {
    Identifiers {
        client: Some(ACCOUNT),
        server: Some(server_id.as_bytes()),
    }
}

fn validate_password(password: &str) -> Result<()> {
    ensure!(password.len() <= 512, "远控密码需为 12–128 个字符");
    ensure!(
        (12..=128).contains(&password.chars().count())
            && !password.chars().all(char::is_whitespace),
        "远控密码需为 12–128 个字符，且不能全部为空白"
    );
    Ok(())
}

fn validate_hex_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "远控设备或会话标识无效"
    );
    Ok(())
}

fn random_id() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn login_context(client_id: &str, server_id: &str, id: &str, epoch: &str) -> Result<Vec<u8>> {
    // Fixed-size, validated fields avoid ambiguous concatenation. Caller must
    // supply actual TLS identities, never identities claimed in a JSON body.
    let mut context = Vec::with_capacity(400);
    context.extend_from_slice(b"FileMaster-Remote-Auth-v1\0");
    context.extend_from_slice(PROFILE.as_bytes());
    context.push(0);
    context.extend_from_slice(PERMISSIONS);
    context.push(0);
    for value in [server_id, client_id, id, epoch] {
        validate_hex_id(value)?;
        context.extend_from_slice(value.as_bytes());
    }
    Ok(context)
}

fn decode_message(message: &str) -> Result<Vec<u8>> {
    ensure!(
        message.len() <= MAX_MESSAGE_BYTES * 4 / 3 + 4,
        "远控认证消息超过上限"
    );
    let bytes = STANDARD
        .decode(message)
        .map_err(|_| anyhow!("远控认证消息编码无效"))?;
    ensure!(bytes.len() <= MAX_MESSAGE_BYTES, "远控认证消息超过上限");
    Ok(bytes)
}

fn decode_stored(bytes: &[u8], device_id: &str) -> Result<Credential> {
    ensure!(bytes.len() <= MAX_SECRET_BYTES, "远控凭据超过上限");
    let stored: StoredCredential = serde_json::from_slice(bytes)?;
    ensure!(
        stored.version == 1 && stored.profile == PROFILE && stored.device_id == device_id,
        "远控凭据版本或身份不符"
    );
    validate_hex_id(&stored.epoch)?;
    let setup_bytes = Zeroizing::new(decode_message(&stored.setup)?);
    let registration_bytes = Zeroizing::new(decode_message(&stored.registration)?);
    let setup =
        ServerSetup::<Suite>::deserialize(&setup_bytes).map_err(|_| anyhow!("远控凭据无效"))?;
    let registration = ServerRegistration::<Suite>::deserialize(&registration_bytes)
        .map_err(|_| anyhow!("远控凭据无效"))?;
    let mut serialized_setup = setup.serialize();
    let mut serialized_registration = registration.serialize();
    let correct_lengths = serialized_setup.len() == setup_bytes.len()
        && serialized_registration.len() == registration_bytes.len();
    serialized_setup.as_mut_slice().zeroize();
    serialized_registration.as_mut_slice().zeroize();
    ensure!(correct_lengths, "远控凭据长度无效");
    Ok(Credential {
        setup,
        registration,
        epoch: stored.epoch.clone(),
    })
}

fn charge_attempt(inner: &mut AuthInner, source: IpAddr, now: Instant) -> Result<()> {
    inner.global.reset_if_elapsed(now);
    // Charge every started exchange, including abandoned KE2 responses. OPAQUE
    // clients can detect a wrong password before sending KE3.
    ensure!(
        inner.global.count < MAX_ATTEMPTS_GLOBAL,
        "远控认证尝试过于频繁，请稍后再试"
    );
    inner
        .sources
        .retain(|_, rate| now.duration_since(rate.started) < RATE_WINDOW);
    ensure!(
        inner.sources.contains_key(&source) || inner.sources.len() < MAX_RATE_SOURCES,
        "远控认证来源过多，请稍后重试"
    );
    let rate = inner
        .sources
        .entry(source)
        .or_insert_with(|| RateBucket::new(now));
    ensure!(
        rate.count < MAX_ATTEMPTS_PER_IP,
        "该地址远控认证尝试过于频繁，请一分钟后再试"
    );
    rate.count += 1;
    inner.global.count += 1;
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| anyhow!("远控认证状态不可用，请重新启动应用"))
}

pub fn default_secret_store(device_id: &str) -> Arc<dyn SecretStore> {
    #[cfg(all(feature = "desktop", any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(native::NativeSecretStore::new(device_id))
    }
    #[cfg(not(all(feature = "desktop", any(target_os = "macos", target_os = "windows"))))]
    {
        let _ = device_id;
        Arc::new(UnavailableSecretStore)
    }
}

#[cfg(not(all(feature = "desktop", any(target_os = "macos", target_os = "windows"))))]
struct UnavailableSecretStore;
#[cfg(not(all(feature = "desktop", any(target_os = "macos", target_os = "windows"))))]
impl SecretStore for UnavailableSecretStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        bail!("当前构建不支持系统远控凭据")
    }
    fn save(&self, _: &[u8]) -> Result<()> {
        bail!("当前构建不支持系统远控凭据")
    }
}

#[cfg(all(feature = "desktop", any(target_os = "macos", target_os = "windows")))]
#[path = "auth/native.rs"]
mod native;

#[cfg(test)]
#[path = "auth/tests.rs"]
mod tests;
