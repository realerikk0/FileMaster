use filemaster::{model::Settings, storage::Store};

#[test]
fn legacy_settings_enable_notifications_and_opt_out_survives_restart() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let original = store.settings().unwrap();
    assert!(original.receive_notifications);
    let mut legacy = serde_json::to_value(&original).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("receive_notifications");
    store.put("settings", &legacy).unwrap();
    let mut loaded: Settings = store.settings().unwrap();
    assert!(loaded.receive_notifications);
    loaded.receive_notifications = false;
    store.save_settings(&loaded).unwrap();
    drop(store);
    let restored = Store::new(root.path()).unwrap().settings().unwrap();
    assert!(!restored.receive_notifications);
    loaded.receive_notifications = original.receive_notifications;
    assert_eq!(loaded, original);
}
