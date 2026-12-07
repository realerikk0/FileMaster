use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};

const PASSWORD: &str = "FileMaster test password 2026!";
const NEW_PASSWORD: &str = "A different remote password 2026!";
const HOST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CONTROLLER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ATTACKER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

// Keep memory-hard tests bounded even when cargo runs every unit test in parallel.
static CRYPTO_TEST: Mutex<()> = Mutex::new(());
static CREDENTIAL_FIXTURE: OnceLock<Vec<u8>> = OnceLock::new();

fn fixture() -> (RemoteAuth, Arc<MemorySecretStore>) {
    let bytes = CREDENTIAL_FIXTURE.get_or_init(|| {
        let store = Arc::new(MemorySecretStore::default());
        RemoteAuth::new(HOST.into(), store.clone())
            .set_password(PASSWORD)
            .unwrap();
        store.load().unwrap().unwrap()
    });
    let store = Arc::new(MemorySecretStore::default());
    store.save(bytes).unwrap();
    (RemoteAuth::new(HOST.into(), store.clone()), store)
}

fn source() -> IpAddr {
    "192.168.1.20".parse().unwrap()
}

fn authenticate(auth: &RemoteAuth, password: &str) -> Result<AuthFinish> {
    let (state, request) = client_start(password)?;
    let challenge = auth.begin(CONTROLLER, source(), request)?;
    client_finish(state, password, &challenge, CONTROLLER, HOST)
}

#[test]
fn real_opaque_exchange_survives_reload_without_storing_password() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, store) = fixture();
    assert!(auth.status().available);
    let finish = authenticate(&auth, PASSWORD).unwrap();
    auth.finish(CONTROLLER, finish).unwrap();
    let saved = store.load().unwrap().unwrap();
    assert!(!saved
        .windows(PASSWORD.len())
        .any(|part| part == PASSWORD.as_bytes()));
    assert!(saved.len() < MAX_SECRET_BYTES);
    let reloaded = RemoteAuth::new(HOST.into(), store);
    let finish = authenticate(&reloaded, PASSWORD).unwrap();
    reloaded.finish(CONTROLLER, finish).unwrap();
}

#[test]
fn wrong_password_does_not_produce_a_finish_and_abandoned_attempt_is_charged() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    assert!(authenticate(&auth, NEW_PASSWORD).is_err());
    let inner = auth.inner.lock().unwrap();
    assert_eq!(inner.sources[&source()].count, 1);
    assert_eq!(inner.global.count, 1);
}

#[test]
fn tls_terminating_relay_cannot_forward_authentication() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    let (state, request) = client_start(PASSWORD).unwrap();
    // The real host observes the attacker's TLS certificate, while the
    // controller observes the attacker's server certificate on its connection.
    let challenge = auth.begin(ATTACKER, source(), request).unwrap();
    assert!(client_finish(state, PASSWORD, &challenge, CONTROLLER, ATTACKER).is_err());
    let (state, request) = client_start(PASSWORD).unwrap();
    let challenge = auth.begin(ATTACKER, source(), request).unwrap();
    // Even if an attacker substitutes the right server identity in metadata,
    // the actual controller identity is still bound into the PAKE transcript.
    assert!(client_finish(state, PASSWORD, &challenge, CONTROLLER, HOST).is_err());
}

#[test]
fn challenge_tampering_and_replay_are_rejected() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    let (state, request) = client_start(PASSWORD).unwrap();
    let mut challenge = auth.begin(CONTROLLER, source(), request).unwrap();
    challenge.epoch = random_id();
    assert!(client_finish(state, PASSWORD, &challenge, CONTROLLER, HOST).is_err());
    let finish = authenticate(&auth, PASSWORD).unwrap();
    auth.finish(CONTROLLER, finish.clone()).unwrap();
    assert!(auth.finish(CONTROLLER, finish).is_err());
}

#[test]
fn finish_belongs_to_one_tls_identity_and_is_consumed_on_failure() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    let finish = authenticate(&auth, PASSWORD).unwrap();
    assert!(auth.finish(ATTACKER, finish.clone()).is_err());
    assert!(auth.finish(CONTROLLER, finish).is_err());
}

#[test]
fn expired_or_invalidated_handshakes_cannot_activate() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    let finish = authenticate(&auth, PASSWORD).unwrap();
    auth.inner
        .lock()
        .unwrap()
        .pending
        .get_mut(&finish.id)
        .unwrap()
        .expires = Instant::now() - Duration::from_secs(1);
    assert!(auth.finish(CONTROLLER, finish).is_err());
    let finish = authenticate(&auth, PASSWORD).unwrap();
    auth.invalidate_pending();
    assert!(auth.finish(CONTROLLER, finish).is_err());
}

#[test]
fn password_replacement_revokes_pending_and_persists_new_credential() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, store) = fixture();
    let old_finish = authenticate(&auth, PASSWORD).unwrap();
    let old_epoch = auth
        .inner
        .lock()
        .unwrap()
        .credential
        .as_ref()
        .unwrap()
        .epoch
        .clone();
    auth.set_password(NEW_PASSWORD).unwrap();
    let new_epoch = auth
        .inner
        .lock()
        .unwrap()
        .credential
        .as_ref()
        .unwrap()
        .epoch
        .clone();
    assert_ne!(old_epoch, new_epoch);
    assert!(auth.finish(CONTROLLER, old_finish).is_err());
    assert!(authenticate(&auth, PASSWORD).is_err());
    let reloaded = RemoteAuth::new(HOST.into(), store);
    reloaded
        .finish(CONTROLLER, authenticate(&reloaded, NEW_PASSWORD).unwrap())
        .unwrap();
}

#[test]
fn malformed_and_oversized_wire_messages_are_bounded() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    assert!(auth
        .begin(
            CONTROLLER,
            source(),
            AuthStart {
                message: "A".repeat(MAX_AUTH_WIRE_BYTES)
            }
        )
        .is_err());
    let (_, mut request) = client_start(PASSWORD).unwrap();
    let mut bytes = STANDARD.decode(&request.message).unwrap();
    bytes.push(0);
    request.message = STANDARD.encode(bytes);
    assert!(auth.begin(CONTROLLER, source(), request).is_err());
    assert!(serde_json::from_str::<AuthStart>(r#"{"message":"","password":"secret"}"#).is_err());
    assert!(client_start("short").is_err());
    assert!(client_start(&"x".repeat(129)).is_err());
    assert!(client_start(&" ".repeat(12)).is_err());
}

#[test]
fn per_ip_global_and_pending_limits_cover_self_signed_identity_rotation() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (auth, _) = fixture();
    for _ in 0..MAX_ATTEMPTS_PER_IP {
        let (_, request) = client_start(PASSWORD).unwrap();
        auth.begin(CONTROLLER, source(), request).unwrap();
        auth.invalidate_pending();
    }
    let (_, request) = client_start(PASSWORD).unwrap();
    assert!(auth.begin(ATTACKER, source(), request).is_err());
    let (auth, _) = fixture();
    for n in 1..=MAX_ATTEMPTS_GLOBAL {
        let (_, request) = client_start(PASSWORD).unwrap();
        auth.begin(CONTROLLER, IpAddr::from([192, 168, 2, n as u8]), request)
            .unwrap();
        auth.invalidate_pending();
    }
    let (_, request) = client_start(PASSWORD).unwrap();
    assert!(auth.begin(CONTROLLER, source(), request).is_err());
    let (auth, _) = fixture();
    for n in 1..=MAX_PENDING {
        let (_, request) = client_start(PASSWORD).unwrap();
        auth.begin(CONTROLLER, IpAddr::from([192, 168, 3, n as u8]), request)
            .unwrap();
    }
    let (_, request) = client_start(PASSWORD).unwrap();
    assert!(auth.begin(CONTROLLER, source(), request).is_err());
}

#[test]
fn rate_window_expires_without_unbounded_source_storage() {
    let now = Instant::now();
    let mut inner = AuthInner {
        credential: None,
        configured: false,
        error: None,
        pending: HashMap::new(),
        sources: HashMap::new(),
        global: RateBucket::new(now),
    };
    for _ in 0..MAX_ATTEMPTS_PER_IP {
        charge_attempt(&mut inner, source(), now).unwrap();
    }
    assert!(charge_attempt(&mut inner, source(), now).is_err());
    charge_attempt(&mut inner, source(), now + RATE_WINDOW).unwrap();
    assert_eq!(inner.sources[&source()].count, 1);
    assert_eq!(inner.global.count, 1);
}

#[test]
fn missing_corrupt_and_other_device_credentials_fail_closed() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let empty = Arc::new(MemorySecretStore::default());
    let auth = RemoteAuth::new(HOST.into(), empty.clone());
    assert!(!auth.status().configured);
    assert!(!auth.status().available);
    empty.save(b"invalid credential").unwrap();
    let corrupt = RemoteAuth::new(HOST.into(), empty);
    assert!(corrupt.status().configured);
    assert!(!corrupt.status().available);
    let (_, valid_store) = fixture();
    let wrong_host = RemoteAuth::new(ATTACKER.into(), valid_store);
    assert!(!wrong_host.status().available);
    let status = serde_json::to_string(&wrong_host.status()).unwrap();
    assert!(!status.contains(PASSWORD));
    assert!(!status.contains("registration"));
    assert!(!status.contains("setup"));
}

struct AmbiguousStore {
    memory: MemorySecretStore,
    fail_write: AtomicBool,
}
impl SecretStore for AmbiguousStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        self.memory.load()
    }
    fn save(&self, bytes: &[u8]) -> Result<()> {
        self.memory.save(bytes)?;
        if self.fail_write.load(Ordering::SeqCst) {
            bail!("simulated OS error after writing")
        }
        Ok(())
    }
}

#[test]
fn ambiguous_vault_write_disables_old_authentication_instead_of_falling_back() {
    let _guard = CRYPTO_TEST.lock().unwrap();
    let (_, valid_store) = fixture();
    let store = Arc::new(AmbiguousStore {
        memory: MemorySecretStore::default(),
        fail_write: AtomicBool::new(false),
    });
    store.save(&valid_store.load().unwrap().unwrap()).unwrap();
    let auth = RemoteAuth::new(HOST.into(), store.clone());
    let finish = authenticate(&auth, PASSWORD).unwrap();
    store.fail_write.store(true, Ordering::SeqCst);
    assert!(auth.set_password(NEW_PASSWORD).is_err());
    assert!(!auth.status().available);
    assert!(auth.finish(CONTROLLER, finish).is_err());
    let (_, request) = client_start(PASSWORD).unwrap();
    assert!(auth.begin(CONTROLLER, source(), request).is_err());
}
