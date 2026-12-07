use filemaster::{service::Service, storage::Store};

#[tokio::test]
async fn fresh_settings_disable_public_ip_lookup() {
    let root = tempfile::tempdir().unwrap();
    let service = Service::new(root.path()).unwrap();

    assert!(!service.store.settings().unwrap().public_ip_enabled);
    assert_eq!(service.refresh_public_ip().await.unwrap(), None);
    assert_eq!(service.snapshot().unwrap().public_ip, None);
}

#[test]
fn missing_setting_defaults_off_and_saved_opt_in_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let mut legacy = serde_json::to_value(store.settings().unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("public_ip_enabled");
    store.put("settings", &legacy).unwrap();

    let mut settings = store.settings().unwrap();
    assert!(!settings.public_ip_enabled);
    settings.public_ip_enabled = true;
    store.save_settings(&settings).unwrap();
    drop(store);

    let restored = Store::new(root.path()).unwrap().settings().unwrap();
    assert!(restored.public_ip_enabled);
}
