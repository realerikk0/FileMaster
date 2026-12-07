use filemaster::{pairing::Authorization, service::Service};

// Explicit fixtures for existing transfer regressions. Pairing integration
// tests exercise the actual OPAQUE exchange, not this database setup.
pub fn authorize(a: &Service, b: &Service) {
    for (local, peer) in [(a, b), (b, a)] {
        let grant = Authorization {
            local_device_id: local.identity.device_id.clone(),
            peer_device_id: peer.identity.device_id.clone(),
            pair_id: uuid::Uuid::new_v4().to_string(),
            source: "test-fixture".into(),
            authorized: true,
            updated_at: filemaster::storage::now_seconds(),
        };
        local
            .store
            .put(
                &format!("pairing:grant:{}", peer.identity.device_id),
                &grant,
            )
            .unwrap();
    }
}
