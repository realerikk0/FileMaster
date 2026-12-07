use filemaster::{
    model::{Direction, PeerEndpoint},
    storage::Store,
};

fn peer(id: &str) -> PeerEndpoint {
    PeerEndpoint {
        address: "127.0.0.1:39871".into(),
        device_id: id.repeat(64),
        fingerprint: id.repeat(64),
        device_name: "同名电脑".into(),
    }
}

#[test]
fn received_messages_are_durable_idempotent_and_content_bound() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let sender = peer("a");
    let id = uuid::Uuid::new_v4().to_string();
    let first = store.receive_chat(&sender, &id, "你好\n第二行 🐱").unwrap();
    assert_eq!(
        first,
        store.receive_chat(&sender, &id, "你好\n第二行 🐱").unwrap()
    );
    assert!(store.receive_chat(&sender, &id, "不同内容").is_err());
    let device: filemaster::model::DeviceRecord = store
        .get(&format!("device:{}", sender.device_id))
        .unwrap()
        .unwrap();
    assert_eq!(device.unread_count, 1);
    drop(store);
    let reopened = Store::new(root.path()).unwrap();
    assert_eq!(
        reopened.chat_messages(&sender.device_id, None, 50).unwrap(),
        vec![first]
    );
}

#[test]
fn device_identity_and_direction_partition_message_ids() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let a = peer("a");
    let b = peer("b");
    let id = uuid::Uuid::new_v4().to_string();
    store.receive_chat(&a, &id, "来自 A").unwrap();
    store.receive_chat(&b, &id, "来自 B").unwrap();
    store.begin_chat(&a, &id, "发送 A").unwrap();
    assert_eq!(
        store.chat_messages(&a.device_id, None, 50).unwrap().len(),
        2
    );
    assert_eq!(
        store.chat_messages(&b.device_id, None, 50).unwrap().len(),
        1
    );
}

#[test]
fn acknowledgement_cannot_be_undone_by_late_failure_and_restart_does_not_resend() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let p = peer("a");
    let id = uuid::Uuid::new_v4().to_string();
    store.begin_chat(&p, &id, "confirmed").unwrap();
    store.finish_chat(&p.device_id, &id, None).unwrap();
    store
        .finish_chat(&p.device_id, &id, Some("late timeout".into()))
        .unwrap();
    let pending = uuid::Uuid::new_v4().to_string();
    store.begin_chat(&p, &pending, "unknown result").unwrap();
    store.recover_chat().unwrap();
    let messages = store.chat_messages(&p.device_id, None, 50).unwrap();
    assert_eq!(messages.iter().find(|m| m.id == id).unwrap().state, "sent");
    assert_eq!(
        messages.iter().find(|m| m.id == pending).unwrap().state,
        "failed"
    );
    assert_eq!(
        store.begin_chat(&p, &pending, "unknown result").unwrap().id,
        pending
    );
    assert_eq!(
        store.chat_messages(&p.device_id, None, 50).unwrap().len(),
        2
    );
}

#[test]
fn drafts_and_unread_are_per_device_and_survive_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let mut a = peer("a");
    let b = peer("b");
    store.remember_device(&a, "0.5.0").unwrap();
    store.remember_device(&b, "0.5.0").unwrap();
    store.save_draft(&a.device_id, "A草稿").unwrap();
    store.save_draft(&b.device_id, "B草稿").unwrap();
    store
        .receive_chat(&a, &uuid::Uuid::new_v4().to_string(), "incoming")
        .unwrap();
    let through = store.chat_messages(&a.device_id, None, 1).unwrap()[0].sequence;
    store.mark_conversation_read(&a.device_id, through).unwrap();
    a.address = "192.0.2.100:39871".into();
    store.remember_device(&a, "0.5.1").unwrap();
    store
        .begin_chat(
            &peer("a"),
            &uuid::Uuid::new_v4().to_string(),
            "旧地址快照的发送",
        )
        .unwrap();
    let device: filemaster::model::DeviceRecord = store
        .get(&format!("device:{}", a.device_id))
        .unwrap()
        .unwrap();
    assert_eq!(device.peer.address, a.address);
    assert_eq!(device.draft, "A草稿");
    assert_eq!(device.unread_count, 0);
    assert_eq!(
        store
            .get::<filemaster::model::DeviceRecord>(&format!("device:{}", b.device_id))
            .unwrap()
            .unwrap()
            .draft,
        "B草稿"
    );
}

#[test]
fn text_limit_is_utf8_bytes_and_invalid_text_is_not_stored() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let p = peer("a");
    for text in [" \n".to_owned(), "中".repeat(21846)] {
        assert!(store
            .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), &text)
            .is_err());
    }
    assert!(store.receive_chat(&p, "invalid", "hello").is_err());
    let text = "a".repeat(64 * 1024);
    let msg = store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), &text)
        .unwrap();
    assert_eq!(msg.direction, Direction::Receive);
    assert_eq!(
        store.chat_messages(&p.device_id, None, 50).unwrap().len(),
        1
    );
}

#[test]
fn pagination_with_equal_timestamps_does_not_repeat_messages() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let p = peer("a");
    for _ in 0..75 {
        store
            .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "item")
            .unwrap();
    }
    let first = store.chat_messages(&p.device_id, None, 50).unwrap();
    let last = first.last().unwrap();
    let second = store
        .chat_messages(&p.device_id, Some(last.sequence), 50)
        .unwrap();
    assert_eq!(first.len(), 50);
    assert_eq!(second.len(), 25);
    assert!(second.iter().all(|m| first.iter().all(|f| f.id != m.id)));
}

#[test]
fn merged_conversation_pages_preserve_same_uuid_in_both_directions_and_transfer() {
    use filemaster::{model::*, service::Service};
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    app.store.remember_device(&p, "0.5.0").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let m = app.store.receive_chat(&p, &id, "received").unwrap();
    app.store.begin_chat(&p, &id, "sent").unwrap();
    app.store
        .put_task(&TransferRecord {
            id: id.clone(),
            direction: Direction::Send,
            state: TransferState::Completed,
            peer: p.clone(),
            manifest: TransferManifest {
                id: id.clone(),
                entries: vec![],
                chunk_size: CHUNK_SIZE,
                total_bytes: 0,
            },
            source_paths: Default::default(),
            target_dir: None,
            options: Default::default(),
            target_paths: Default::default(),
            remote_receipt: None,
            remote_partial_directory: None,
            completed_chunks: vec![],
            published_files: vec![],
            completed_bytes: 0,
            created_at: m.created_at,
            error: None,
        })
        .unwrap();
    let mut cursor = None;
    let mut count = 0;
    loop {
        let page = app
            .conversation(&p.device_id, cursor.as_deref(), 1)
            .unwrap();
        assert_eq!(page.messages.len() + page.tasks.len(), 1);
        count += 1;
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
        assert!(count < 4);
    }
    assert_eq!(count, 3);
    app.clear_history(Some(&[id])).unwrap();
    assert!(app
        .conversation(&p.device_id, None, 50)
        .unwrap()
        .tasks
        .is_empty());
}

fn transfer(
    peer: &PeerEndpoint,
    direction: Direction,
    created_at: i64,
) -> filemaster::model::TransferRecord {
    use filemaster::model::*;
    let id = uuid::Uuid::new_v4().to_string();
    TransferRecord {
        id: id.clone(),
        direction,
        state: TransferState::Completed,
        peer: peer.clone(),
        manifest: TransferManifest {
            id,
            entries: vec![],
            chunk_size: CHUNK_SIZE,
            total_bytes: 0,
        },
        source_paths: Default::default(),
        target_dir: None,
        options: Default::default(),
        target_paths: Default::default(),
        remote_receipt: None,
        remote_partial_directory: None,
        completed_chunks: vec![],
        published_files: vec![],
        completed_bytes: 0,
        created_at,
        error: None,
    }
}

fn unread(store: &Store, peer: &PeerEndpoint) -> u32 {
    store
        .get::<filemaster::model::DeviceRecord>(&format!("device:{}", peer.device_id))
        .unwrap()
        .unwrap()
        .unread_count
}

#[test]
fn committed_order_survives_equal_seconds_opposite_directions_and_restart() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let p = peer("a");
    let first = store
        .begin_chat(&p, "ffffffff-ffff-4fff-8fff-ffffffffffff", "first")
        .unwrap();
    let second = store
        .receive_chat(&p, "00000000-0000-4000-8000-000000000000", "second")
        .unwrap();
    let third = store
        .begin_chat(&p, "88888888-8888-4888-8888-888888888888", "third")
        .unwrap();
    assert!(first.sequence < second.sequence && second.sequence < third.sequence);
    let database = rusqlite::Connection::open(root.path().join("filemaster.sqlite3")).unwrap();
    database
        .execute(
            "UPDATE chat_messages SET created_at=42,value=json_set(value,'$.created_at',42)",
            [],
        )
        .unwrap();
    drop(database);
    drop(store);
    let reopened = Store::new(root.path()).unwrap();
    let messages = reopened.chat_messages(&p.device_id, None, 50).unwrap();
    assert_eq!(
        messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["third", "second", "first"]
    );
    assert_eq!(
        messages.iter().map(|m| m.sequence).collect::<Vec<_>>(),
        [third.sequence, second.sequence, first.sequence]
    );
    let retry = reopened.begin_chat(&p, &first.id, "first").unwrap();
    assert_eq!(retry.sequence, first.sequence);
}

#[test]
fn mixed_pages_follow_commit_order_even_when_file_timestamp_is_older() {
    use filemaster::service::Service;
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    let first = app
        .store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "first")
        .unwrap();
    let file = transfer(&p, Direction::Receive, first.created_at - 100);
    app.store.put_task(&file).unwrap();
    let third = app
        .store
        .begin_chat(&p, &uuid::Uuid::new_v4().to_string(), "third")
        .unwrap();
    let page = app.conversation(&p.device_id, None, 1).unwrap();
    assert_eq!(page.messages[0].id, third.id);
    assert_eq!(page.read_through, third.sequence);
    let middle = app
        .conversation(&p.device_id, page.next_cursor.as_deref(), 1)
        .unwrap();
    assert_eq!(middle.tasks[0].id, file.id);
    assert!(middle.tasks[0].sequence > first.sequence && middle.tasks[0].sequence < third.sequence);
    assert_eq!(
        app.snapshot().unwrap().tasks[0].sequence,
        middle.tasks[0].sequence
    );
    let last = app
        .conversation(&p.device_id, middle.next_cursor.as_deref(), 1)
        .unwrap();
    assert_eq!(last.messages[0].id, first.id);
    assert!(last.next_cursor.is_none());
    assert_eq!(app.snapshot().unwrap().devices[0].last_message, "third");
}

#[test]
fn task_snapshot_watermark_distinguishes_new_arrivals_from_cleared_history() {
    use filemaster::service::Service;
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    let text = app
        .store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "before file")
        .unwrap();
    let before = app.snapshot().unwrap();
    assert_eq!(before.timeline_sequence, text.sequence);
    assert!(before.tasks.is_empty());
    let file = transfer(&p, Direction::Receive, 1);
    app.store.put_task(&file).unwrap();
    let conversation = app.conversation(&p.device_id, None, 50).unwrap();
    let file_sequence = conversation.tasks[0].sequence;
    assert!(file_sequence > before.timeline_sequence);
    let received = app.snapshot().unwrap();
    assert_eq!(received.timeline_sequence, file_sequence);
    assert_eq!(received.tasks[0].id, file.id);
    assert!(received
        .tasks
        .iter()
        .all(|task| task.sequence <= received.timeline_sequence));
    app.clear_history(Some(std::slice::from_ref(&file.id)))
        .unwrap();
    let cleared = app.snapshot().unwrap();
    assert!(cleared.tasks.is_empty());
    assert!(file_sequence <= cleared.timeline_sequence);
    let other_peer = peer("b");
    let latest = app
        .store
        .receive_chat(
            &other_peer,
            &uuid::Uuid::new_v4().to_string(),
            "global order",
        )
        .unwrap();
    assert_eq!(app.snapshot().unwrap().timeline_sequence, latest.sequence);
}

#[test]
fn stale_page_read_mark_preserves_new_messages_and_received_files() {
    use filemaster::service::Service;
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    app.store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "displayed")
        .unwrap();
    let displayed = app.conversation(&p.device_id, None, 50).unwrap();
    let file = transfer(&p, Direction::Receive, 1);
    app.store.put_task(&file).unwrap();
    app.store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "not displayed")
        .unwrap();
    app.store
        .mark_conversation_read(&p.device_id, displayed.read_through)
        .unwrap();
    assert_eq!(unread(&app.store, &p), 2);
    let latest = app.conversation(&p.device_id, None, 50).unwrap();
    assert!(app
        .store
        .mark_conversation_read(&p.device_id, latest.read_through + 1)
        .is_err());
    assert_eq!(unread(&app.store, &p), 2);
    app.store
        .mark_conversation_read(&p.device_id, latest.read_through)
        .unwrap();
    app.store
        .mark_conversation_read(&p.device_id, displayed.read_through)
        .unwrap();
    assert_eq!(unread(&app.store, &p), 0);
    let incoming = app
        .store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "after read")
        .unwrap();
    assert!(incoming.sequence > latest.read_through);
    drop(app);
    let reopened = Service::new(root.path()).unwrap();
    reopened
        .store
        .mark_conversation_read(&p.device_id, displayed.read_through)
        .unwrap();
    assert_eq!(unread(&reopened.store, &p), 1);
}

#[test]
fn clearing_unread_file_does_not_clear_a_later_unseen_message() {
    use filemaster::service::Service;
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    let file = transfer(&p, Direction::Receive, 1);
    app.store.put_task(&file).unwrap();
    let displayed = app.conversation(&p.device_id, None, 50).unwrap();
    app.store
        .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "new unseen text")
        .unwrap();
    assert_eq!(unread(&app.store, &p), 2);
    app.clear_history(Some(std::slice::from_ref(&file.id)))
        .unwrap();
    assert_eq!(unread(&app.store, &p), 1);
    app.store
        .mark_conversation_read(&p.device_id, displayed.read_through)
        .unwrap();
    assert_eq!(unread(&app.store, &p), 1);
    let page = app.conversation(&p.device_id, None, 50).unwrap();
    assert!(page.tasks.is_empty());
    app.store
        .mark_conversation_read(&p.device_id, page.read_through)
        .unwrap();
    let only_file = transfer(&p, Direction::Receive, 2);
    app.store.put_task(&only_file).unwrap();
    app.clear_history(Some(std::slice::from_ref(&only_file.id)))
        .unwrap();
    assert_eq!(unread(&app.store, &p), 0);
}

#[test]
fn legacy_backfill_preserves_unread_state_and_does_not_reorder_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path()).unwrap();
    let a = peer("a");
    let b = peer("b");
    let old = store
        .receive_chat(&a, "00000000-0000-4000-8000-000000000001", "already read")
        .unwrap();
    store
        .mark_conversation_read(&a.device_id, old.sequence)
        .unwrap();
    store
        .receive_chat(&a, "00000000-0000-4000-8000-000000000002", "unread")
        .unwrap();
    let file = transfer(&a, Direction::Receive, 99);
    store.put_task(&file).unwrap();
    let seen = store
        .receive_chat(&b, &uuid::Uuid::new_v4().to_string(), "also read")
        .unwrap();
    store
        .mark_conversation_read(&b.device_id, seen.sequence)
        .unwrap();
    drop(store);
    let database = rusqlite::Connection::open(root.path().join("filemaster.sqlite3")).unwrap();
    database.execute_batch("DROP TABLE conversation_events; DROP TABLE conversation_reads; UPDATE chat_messages SET created_at=42,value=json_remove(json_set(value,'$.created_at',42),'$.sequence');").unwrap();
    drop(database);
    let migrated = Store::new(root.path()).unwrap();
    assert_eq!(unread(&migrated, &a), 2);
    assert_eq!(unread(&migrated, &b), 0);
    let order = migrated.chat_messages(&a.device_id, None, 50).unwrap();
    assert!(order.iter().all(|m| m.sequence > 0));
    let read_through = migrated
        .conversation_entries(&a.device_id, None, 50)
        .unwrap()[0]
        .sequence();
    migrated
        .mark_conversation_read(&a.device_id, read_through)
        .unwrap();
    drop(migrated);
    let reopened = Store::new(root.path()).unwrap();
    assert_eq!(
        reopened.chat_messages(&a.device_id, None, 50).unwrap(),
        order
    );
    assert_eq!(unread(&reopened, &a), 0);
    assert_eq!(unread(&reopened, &b), 0);
}

#[tokio::test]
async fn sent_retry_returns_its_own_persisted_record_outside_the_latest_page() {
    use filemaster::service::Service;
    let root = tempfile::tempdir().unwrap();
    let app = Service::new(root.path()).unwrap();
    let p = peer("a");
    let original = app
        .store
        .begin_chat(&p, &uuid::Uuid::new_v4().to_string(), "old retry")
        .unwrap();
    app.store
        .finish_chat(&p.device_id, &original.id, None)
        .unwrap();
    for _ in 0..55 {
        app.store
            .receive_chat(&p, &uuid::Uuid::new_v4().to_string(), "newer")
            .unwrap();
    }
    assert!(app
        .conversation(&p.device_id, None, 50)
        .unwrap()
        .messages
        .iter()
        .all(|message| message.id != original.id));
    let retried = app
        .send_text(&p.device_id, &original.id, &original.text)
        .await
        .unwrap();
    assert_eq!(retried.sequence, original.sequence);
    assert_eq!(retried.id, original.id);
    assert_eq!(retried.state, "sent");
}
