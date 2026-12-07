use crate::model::{
    ChatMessage, DeviceRecord, Direction, PeerEndpoint, Settings, TransferRecord, TransferState,
    MAX_CHAT_BYTES,
};
use anyhow::{Context, Result};
use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Serialize)]
pub struct HistoryMeta {
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub hidden: bool,
}

pub struct TaskSnapshot {
    pub tasks: Vec<(TransferRecord, HistoryMeta, u64)>,
    pub timeline_sequence: u64,
}

pub enum ConversationEntry {
    Message(ChatMessage),
    Transfer(Box<TransferRecord>, HistoryMeta, u64),
}

impl ConversationEntry {
    pub fn sequence(&self) -> u64 {
        match self {
            Self::Message(message) => message.sequence,
            Self::Transfer(_, _, sequence) => *sequence,
        }
    }
}

pub fn is_terminal(state: TransferState) -> bool {
    matches!(
        state,
        TransferState::Completed | TransferState::Failed | TransferState::Cancelled
    )
}

pub struct Store {
    connection: Mutex<Connection>,
    revoked_peers: Mutex<HashSet<String>>,
    pub root: PathBuf,
    // Fields drop in declaration order: close SQLite before releasing this
    // handle. Every component sharing Arc<Store> keeps the instance lock alive.
    _instance_lock: Option<File>,
}

impl Store {
    /// Low-level storage access for tests and offline tools. Application entry
    /// points must use new_exclusive before reading or recovering shared state.
    pub fn new(root: &Path) -> Result<Self> {
        Self::open(root, None)
    }

    pub fn new_exclusive(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root).context("无法创建应用数据目录")?;
        let root = root.canonicalize().context("无法解析应用数据目录")?;
        // Keep this file across exits. Unlinking it could let another process
        // lock a new inode while a previous waiter still owns the old one.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("instance.lock"))
            .context("无法打开应用实例锁")?;
        if let Err(error) = FileExt::try_lock_exclusive(&lock) {
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                anyhow::bail!(
                    "FileMaster 已在运行，请从托盘或菜单栏打开已有窗口（此数据目录正在使用）"
                );
            }
            return Err(error).context("无法锁定应用数据目录");
        }
        Self::open(&root, Some(lock))
    }

    fn open(root: &Path, instance_lock: Option<File>) -> Result<Self> {
        std::fs::create_dir_all(root).context("无法创建应用数据目录")?;
        let mut connection = Connection::open(root.join("filemaster.sqlite3"))?;
        connection.busy_timeout(std::time::Duration::from_secs(10))?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL); CREATE TABLE IF NOT EXISTS task_static (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);")?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS task_history (id TEXT PRIMARY KEY NOT NULL, updated_at INTEGER NOT NULL, finished_at INTEGER, hidden INTEGER NOT NULL DEFAULT 0);")?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS chat_messages (peer_id TEXT NOT NULL, id TEXT NOT NULL, direction TEXT NOT NULL, created_at INTEGER NOT NULL, value TEXT NOT NULL, PRIMARY KEY(peer_id,direction,id)); CREATE INDEX IF NOT EXISTS chat_timeline ON chat_messages(peer_id,created_at DESC,id DESC);")?;
        initialize_conversations(&mut connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
            revoked_peers: Mutex::new(HashSet::new()),
            root: root.canonicalize()?,
            _instance_lock: instance_lock,
        })
    }

    pub fn block_peer(&self, peer_id: &str) {
        self.revoked_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer_id.into());
    }

    pub fn unblock_peer(&self, peer_id: &str) {
        self.revoked_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(peer_id);
    }

    pub fn is_peer_blocked(&self, peer_id: &str) -> bool {
        self.revoked_peers
            .lock()
            .map_or(true, |peers| peers.contains(peer_id))
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let value: Option<String> = conn
            .query_row("SELECT value FROM kv WHERE key=?1", [key], |r| r.get(0))
            .optional()?;
        value.map(|v| decode(&conn, key, &v)).transpose()
    }

    pub fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        conn.execute("INSERT INTO kv(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, json])?;
        Ok(())
    }

    /// Commit a KV value and removal of its dependent KV record together.
    /// Pairing uses this so a durable grant cannot outlive stale confirmation data.
    pub fn put_and_remove<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        remove_key: &str,
    ) -> Result<()> {
        anyhow::ensure!(key != remove_key, "更新与删除记录不能相同");
        let json = serde_json::to_string(value)?;
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO kv(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, json])?;
        tx.execute("DELETE FROM kv WHERE key=?1", [remove_key])?;
        tx.commit()?;
        Ok(())
    }

    pub fn put_batch_once(&self, marker: &str, entries: &[(String, String)]) -> Result<bool> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let done: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM kv WHERE key=?1)",
            [marker],
            |r| r.get(0),
        )?;
        if done {
            return Ok(false);
        }
        for (key, value) in entries {
            tx.execute(
                "INSERT OR IGNORE INTO kv(key,value) VALUES (?1,?2)",
                params![key, value],
            )?;
        }
        tx.execute("INSERT INTO kv(key,value) VALUES (?1,'true')", [marker])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn remember_device(&self, peer: &PeerEndpoint, app_version: &str) -> Result<()> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let mut device = read_device(&tx, peer)?;
        device.peer = peer.clone();
        if !app_version.is_empty() {
            device.app_version = app_version.into();
        }
        device.last_seen = now_seconds();
        write_device(&tx, &device)?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_draft(&self, peer_id: &str, text: &str) -> Result<()> {
        anyhow::ensure!(text.len() <= MAX_CHAT_BYTES, "文字最多 64 KiB");
        self.edit_device(peer_id, |device| device.draft = text.into())
    }

    pub fn mark_conversation_read(&self, peer_id: &str, through: u64) -> Result<()> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let maximum: u64 = tx.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM conversation_events WHERE peer_id=?1",
            [peer_id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(through <= maximum, "已读位置超出当前会话");
        tx.execute("INSERT INTO conversation_reads(peer_id,through_sequence) VALUES (?1,?2) ON CONFLICT(peer_id) DO UPDATE SET through_sequence=MAX(through_sequence,excluded.through_sequence)", params![peer_id, through])?;
        refresh_unread(&tx, peer_id)?;
        tx.commit()?;
        Ok(())
    }

    fn edit_device(&self, peer_id: &str, edit: impl FnOnce(&mut DeviceRecord)) -> Result<()> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let json: String = tx
            .query_row(
                "SELECT value FROM kv WHERE key=?1",
                [format!("device:{peer_id}")],
                |r| r.get(0),
            )
            .optional()?
            .context("设备不存在")?;
        let mut device: DeviceRecord = serde_json::from_str(&json)?;
        edit(&mut device);
        write_device(&tx, &device)?;
        tx.commit()?;
        Ok(())
    }

    pub fn receive_chat(&self, peer: &PeerEndpoint, id: &str, text: &str) -> Result<ChatMessage> {
        self.write_chat(peer, id, text, Direction::Receive)
    }

    pub fn begin_chat(&self, peer: &PeerEndpoint, id: &str, text: &str) -> Result<ChatMessage> {
        self.write_chat(peer, id, text, Direction::Send)
    }

    fn write_chat(
        &self,
        peer: &PeerEndpoint,
        id: &str,
        text: &str,
        direction: Direction,
    ) -> Result<ChatMessage> {
        crate::files::valid_id(id)?;
        anyhow::ensure!(
            !text.trim().is_empty() && text.len() <= MAX_CHAT_BYTES,
            "文字不能为空且最多 64 KiB"
        );
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let direction_key = if direction == Direction::Receive {
            "receive"
        } else {
            "send"
        };
        if let Some((json, sequence)) = tx
            .query_row(
                "SELECT c.value,e.sequence FROM chat_messages c JOIN conversation_events e ON e.kind='text' AND e.peer_id=c.peer_id AND e.direction=c.direction AND e.item_id=c.id WHERE c.peer_id=?1 AND c.direction=?2 AND c.id=?3",
                params![peer.device_id, direction_key, id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
            )
            .optional()?
        {
            let mut existing: ChatMessage = serde_json::from_str(&json)?;
            existing.sequence = sequence;
            anyhow::ensure!(existing.text == text, "消息标识与已有内容冲突");
            if direction == Direction::Send && existing.state == "failed" {
                existing.state = "sending".into();
                existing.error = None;
                tx.execute(
                    "UPDATE chat_messages SET value=?4 WHERE peer_id=?1 AND direction=?2 AND id=?3",
                    params![
                        peer.device_id,
                        direction_key,
                        id,
                        serde_json::to_string(&existing)?
                    ],
                )?;
                tx.commit()?;
            }
            return Ok(existing);
        }
        let created_at = now_seconds();
        let sequence = insert_event(&tx, &peer.device_id, "text", id, direction_key, created_at)?;
        let message = ChatMessage {
            id: id.into(),
            sequence,
            peer_device_id: peer.device_id.clone(),
            direction,
            text: text.into(),
            created_at,
            state: if direction == Direction::Receive {
                "received"
            } else {
                "sending"
            }
            .into(),
            error: None,
        };
        tx.execute("INSERT INTO chat_messages(peer_id,id,direction,created_at,value) VALUES (?1,?2,?3,?4,?5)", params![peer.device_id,id,direction_key,message.created_at,serde_json::to_string(&message)?])?;
        let mut device = read_device(&tx, peer)?;
        // Endpoint observation owns routing metadata; a delayed send must not
        // overwrite a newer authenticated address with its captured endpoint.
        device.last_activity = message.created_at;
        if direction == Direction::Receive {
            device.unread_count = device.unread_count.saturating_add(1);
        }
        write_device(&tx, &device)?;
        tx.commit()?;
        Ok(message)
    }

    pub fn finish_chat(
        &self,
        peer_id: &str,
        id: &str,
        error: Option<String>,
    ) -> Result<ChatMessage> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let (json, sequence): (String, u64) = tx.query_row(
            "SELECT c.value,e.sequence FROM chat_messages c JOIN conversation_events e ON e.kind='text' AND e.peer_id=c.peer_id AND e.direction=c.direction AND e.item_id=c.id WHERE c.peer_id=?1 AND c.id=?2 AND c.direction='send'",
            params![peer_id, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut message: ChatMessage = serde_json::from_str(&json)?;
        message.sequence = sequence;
        // A late failure from a duplicate request cannot undo a durable ACK.
        if message.state != "sent" {
            message.state = if error.is_some() { "failed" } else { "sent" }.into();
            message.error = error;
            tx.execute(
                "UPDATE chat_messages SET value=?3 WHERE peer_id=?1 AND id=?2 AND direction='send'",
                params![peer_id, id, serde_json::to_string(&message)?],
            )?;
        }
        tx.commit()?;
        Ok(message)
    }

    pub fn chat_messages(
        &self,
        peer_id: &str,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ChatMessage>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let mut stmt = conn.prepare("SELECT c.value,e.sequence FROM chat_messages c JOIN conversation_events e ON e.kind='text' AND e.peer_id=c.peer_id AND e.direction=c.direction AND e.item_id=c.id WHERE c.peer_id=?1 AND e.sequence<?2 ORDER BY e.sequence DESC LIMIT ?3")?;
        let rows = stmt.query_map(
            params![
                peer_id,
                before.unwrap_or(i64::MAX as u64),
                limit.min(101) as i64
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
        )?;
        rows.map(|r| {
            let (json, sequence) = r?;
            let mut message: ChatMessage = serde_json::from_str(&json)?;
            message.sequence = sequence;
            Ok(message)
        })
        .collect()
    }

    /// Select both message kinds and load their records under one database lock.
    /// A later arrival cannot be covered by this page's read watermark.
    pub fn conversation_entries(
        &self,
        peer_id: &str,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ConversationEntry>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.unchecked_transaction()?;
        let mut stmt = tx.prepare("SELECT e.sequence,e.kind,e.item_id,c.value,k.value,h.updated_at,h.finished_at FROM conversation_events e LEFT JOIN chat_messages c ON e.kind='text' AND c.peer_id=e.peer_id AND c.direction=e.direction AND c.id=e.item_id LEFT JOIN kv k ON e.kind='transfer' AND k.key=('task:' || e.item_id) LEFT JOIN task_history h ON e.kind='transfer' AND h.id=e.item_id WHERE e.peer_id=?1 AND e.sequence<?2 AND ((e.kind='text' AND c.id IS NOT NULL) OR (e.kind='transfer' AND k.key IS NOT NULL AND COALESCE(h.hidden,0)=0)) ORDER BY e.sequence DESC LIMIT ?3")?;
        let rows = stmt.query_map(
            params![
                peer_id,
                before.unwrap_or(i64::MAX as u64),
                limit.min(101) as i64
            ],
            |r| {
                Ok((
                    r.get::<_, u64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            },
        )?;
        let entries = rows
            .map(|row| {
                let (sequence, kind, id, message, task, updated_at, finished_at) = row?;
                if kind == "text" {
                    let mut message: ChatMessage =
                        serde_json::from_str(&message.context("消息记录丢失")?)?;
                    message.sequence = sequence;
                    Ok(ConversationEntry::Message(message))
                } else {
                    let task: TransferRecord =
                        decode(&tx, &format!("task:{id}"), &task.context("任务记录丢失")?)?;
                    let meta = HistoryMeta {
                        updated_at: updated_at.unwrap_or(task.created_at),
                        finished_at,
                        hidden: false,
                    };
                    Ok(ConversationEntry::Transfer(Box::new(task), meta, sequence))
                }
            })
            .collect::<Result<Vec<_>>>()?;
        drop(stmt);
        tx.commit()?;
        Ok(entries)
    }

    pub fn recover_chat(&self) -> Result<()> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String, String)> = {
            let mut stmt =
                tx.prepare("SELECT peer_id,id,value FROM chat_messages WHERE direction='send'")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (peer, id, json) in rows {
            let mut message: ChatMessage = serde_json::from_str(&json)?;
            if message.state == "sending" {
                message.state = "failed".into();
                message.error = Some("发送结果未确认，请点击重试".into());
                tx.execute("UPDATE chat_messages SET value=?3 WHERE peer_id=?1 AND id=?2 AND direction='send'", params![peer,id,serde_json::to_string(&message)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM kv WHERE key=?1", [key])?;
        tx.execute("DELETE FROM task_static WHERE key=?1", [key])?;
        if let Some(id) = key.strip_prefix("task:") {
            let peer: Option<String> = tx
                .query_row(
                    "SELECT peer_id FROM conversation_events WHERE kind='transfer' AND item_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?;
            tx.execute("DELETE FROM task_history WHERE id=?1", [id])?;
            tx.execute(
                "DELETE FROM conversation_events WHERE kind='transfer' AND item_id=?1",
                [id],
            )?;
            if let Some(peer) = peer {
                refresh_unread(&tx, &peer)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<T>> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let mut statement = conn
            .prepare("SELECT key,value FROM kv WHERE substr(key,1,length(?1))=?1 ORDER BY key")?;
        let rows = statement.query_map([prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (key, value) = row?;
            decode(&conn, &key, &value)
        })
        .collect()
    }

    /// Keep the immutable manifest out of per-chunk SQLite writes. Generic get/list
    /// transparently reconstruct the complete TransferRecord for all callers.
    pub fn put_task(&self, task: &TransferRecord) -> Result<()> {
        self.write_task(task, false)
    }

    /// Commit cancellation and its retry outbox in the same transaction.
    pub fn cancel_task(&self, task: &TransferRecord) -> Result<()> {
        anyhow::ensure!(
            task.state == crate::model::TransferState::Cancelled,
            "取消状态无效"
        );
        self.write_task(task, true)
    }

    fn write_task(&self, task: &TransferRecord, pending_cancel: bool) -> Result<()> {
        let key = format!("task:{}", task.id);
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let previous: Option<String> = tx
            .query_row("SELECT value FROM kv WHERE key=?1", [&key], |row| {
                row.get(0)
            })
            .optional()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_static WHERE key=?1)",
            [&key],
            |row| row.get(0),
        )?;
        if !exists {
            let immutable =
                serde_json::json!({"manifest": &task.manifest, "source_paths": &task.source_paths});
            tx.execute(
                "INSERT INTO task_static(key,value) VALUES (?1,?2)",
                params![key, serde_json::to_string(&immutable)?],
            )?;
        }
        let dynamic = serde_json::json!({
            "id": task.id, "direction": task.direction, "state": task.state,
            "peer": task.peer, "target_dir": task.target_dir,
            "completed_chunks": task.completed_chunks, "published_files": task.published_files,
            "completed_bytes": task.completed_bytes, "created_at": task.created_at, "error": task.error,
            "options": task.options, "target_paths": task.target_paths, "remote_receipt": task.remote_receipt, "remote_partial_directory": task.remote_partial_directory,
        });
        let json = serde_json::to_string(&dynamic)?;
        let previous_value = previous
            .as_deref()
            .map(serde_json::from_str::<serde_json::Value>)
            .transpose()?;
        let old_state = previous_value.as_ref().and_then(|v| v.get("state"));
        let state_changed = old_state != dynamic.get("state");
        let changed = previous_value.as_ref() != Some(&dynamic);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let mut history = read_history(&tx, &task.id)?.unwrap_or(HistoryMeta {
            updated_at: task.created_at,
            finished_at: None,
            hidden: false,
        });
        if changed {
            history.updated_at = now;
        }
        if !is_terminal(task.state) {
            history.finished_at = None;
            history.hidden = false;
        } else if state_changed {
            history.finished_at = Some(now);
        }
        // Preserve hidden receipts and completion time when an ACK is retried.
        write_history(&tx, &task.id, &history)?;
        tx.execute("INSERT INTO kv(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, json])?;
        if pending_cancel {
            let intent = serde_json::json!({"id":task.id,"peer":task.peer});
            tx.execute("INSERT INTO kv(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![format!("cancel:{}",task.id),serde_json::to_string(&intent)?])?;
        }
        if previous.is_none() {
            insert_event(
                &tx,
                &task.peer.device_id,
                "transfer",
                &task.id,
                direction_key(task.direction),
                task.created_at,
            )?;
            let mut device = read_device(&tx, &task.peer)?;
            device.last_activity = task.created_at;
            if task.direction == Direction::Receive {
                device.unread_count = device.unread_count.saturating_add(1);
            }
            write_device(&tx, &device)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn history_meta(&self, id: &str) -> Result<HistoryMeta> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        if let Some(meta) = read_history(&conn, id)? {
            return Ok(meta);
        }
        let json: String = conn
            .query_row(
                "SELECT value FROM kv WHERE key=?1",
                [format!("task:{id}")],
                |row| row.get(0),
            )
            .optional()?
            .context("任务不存在")?;
        let value: serde_json::Value = serde_json::from_str(&json)?;
        // Older versions did not record completion time; do not invent one.
        Ok(HistoryMeta {
            updated_at: value["created_at"].as_i64().unwrap_or(0),
            finished_at: None,
            hidden: false,
        })
    }

    /// Read visibility and task state from one SQLite snapshot, skipping hidden
    /// manifests entirely so clearing old history also avoids decoding it on every poll.
    pub fn visible_tasks(&self) -> Result<Vec<(TransferRecord, HistoryMeta, u64)>> {
        self.visible_tasks_snapshot().map(|snapshot| snapshot.tasks)
    }

    /// The watermark describes exactly the same snapshot as task visibility.
    /// UI callers can distinguish an older task that was cleared from a newer
    /// conversation item which arrived after this snapshot was taken.
    pub fn visible_tasks_snapshot(&self) -> Result<TaskSnapshot> {
        let conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.unchecked_transaction()?;
        let timeline_sequence = tx.query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM conversation_events",
            [],
            |row| row.get(0),
        )?;
        let mut statement = tx.prepare("SELECT kv.key,kv.value,h.updated_at,h.finished_at,COALESCE(e.sequence,0) FROM kv LEFT JOIN task_history h ON h.id=substr(kv.key,6) LEFT JOIN conversation_events e ON e.kind='transfer' AND e.item_id=substr(kv.key,6) WHERE substr(kv.key,1,5)='task:' AND COALESCE(h.hidden,0)=0")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, u64>(4)?,
            ))
        })?;
        let tasks = rows
            .map(|row| {
                let (key, value, updated_at, finished_at, sequence) = row?;
                let task: TransferRecord = decode(&tx, &key, &value)?;
                let meta = HistoryMeta {
                    updated_at: updated_at.unwrap_or(task.created_at),
                    finished_at,
                    hidden: false,
                };
                Ok((task, meta, sequence))
            })
            .collect::<Result<Vec<_>>>()?;
        drop(statement);
        tx.commit()?;
        Ok(TaskSnapshot {
            tasks,
            timeline_sequence,
        })
    }

    /// Hide finished records without deleting files, protocol receipts or cancel retries.
    /// Validate a selected batch before changing anything. Active work is never cleared.
    pub fn clear_history(&self, ids: Option<&[String]>) -> Result<usize> {
        let mut conn = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("数据库锁异常"))?;
        let tx = conn.transaction()?;
        let candidates: Vec<(String, String)> = if let Some(ids) = ids {
            ids.iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|id| {
                    let json: String = tx
                        .query_row(
                            "SELECT value FROM kv WHERE key=?1",
                            [format!("task:{id}")],
                            |row| row.get(0),
                        )
                        .optional()?
                        .context("历史记录不存在")?;
                    Ok((id.clone(), json))
                })
                .collect::<Result<_>>()?
        } else {
            let mut stmt =
                tx.prepare("SELECT substr(key,6),value FROM kv WHERE substr(key,1,5)='task:'")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut selected = Vec::new();
        for (id, json) in candidates {
            let value: serde_json::Value = serde_json::from_str(&json)?;
            let state: TransferState = serde_json::from_value(value["state"].clone())?;
            if !is_terminal(state) {
                anyhow::ensure!(ids.is_none(), "进行中的任务不能清除，请先完成或取消");
                continue;
            }
            let meta = read_history(&tx, &id)?.unwrap_or(HistoryMeta {
                updated_at: value["created_at"].as_i64().unwrap_or(0),
                finished_at: None,
                hidden: false,
            });
            if !meta.hidden {
                selected.push((id, meta));
            }
        }
        let mut peers = BTreeSet::new();
        for (id, meta) in &mut selected {
            meta.hidden = true;
            write_history(&tx, id, meta)?;
            if let Some(peer) = tx
                .query_row(
                    "SELECT peer_id FROM conversation_events WHERE kind='transfer' AND item_id=?1",
                    [&*id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                peers.insert(peer);
            }
        }
        for peer in peers {
            refresh_unread(&tx, &peer)?;
        }
        tx.commit()?;
        Ok(selected.len())
    }

    pub fn settings(&self) -> Result<Settings> {
        if let Some(settings) = self.get("settings")? {
            return Ok(settings);
        }
        let settings = Settings {
            device_name: std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "FileMaster".into()),
            download_dir: dirs::download_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| self.root.clone())
                .join("FileMaster")
                .to_string_lossy()
                .into_owned(),
            listen_port: 39871,
            receive_enabled: true,
            receive_notifications: true,
            public_ip_enabled: false,
            autostart: false,
        };
        self.save_settings(&settings)?;
        Ok(settings)
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        anyhow::ensure!(
            !settings.device_name.trim().is_empty() && settings.device_name.chars().count() <= 80,
            "设备名称须为 1–80 个字符"
        );
        anyhow::ensure!(settings.listen_port >= 1024, "监听端口须为 1024–65535");
        anyhow::ensure!(
            Path::new(&settings.download_dir).is_absolute(),
            "保存目录必须为绝对路径"
        );
        self.put("settings", settings)
    }
}

fn direction_key(direction: Direction) -> &'static str {
    if direction == Direction::Receive {
        "receive"
    } else {
        "send"
    }
}

fn insert_event(
    conn: &Connection,
    peer_id: &str,
    kind: &str,
    item_id: &str,
    direction: &str,
    created_at: i64,
) -> Result<u64> {
    conn.execute("INSERT INTO conversation_events(peer_id,kind,item_id,direction,created_at) VALUES (?1,?2,?3,?4,?5)", params![peer_id,kind,item_id,direction,created_at])?;
    let sequence = conn.last_insert_rowid() as u64;
    conn.execute(
        "INSERT OR IGNORE INTO conversation_reads(peer_id,through_sequence) VALUES (?1,0)",
        [peer_id],
    )?;
    Ok(sequence)
}

fn initialize_conversations(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS conversation_events (sequence INTEGER PRIMARY KEY AUTOINCREMENT, peer_id TEXT NOT NULL, kind TEXT NOT NULL, item_id TEXT NOT NULL, direction TEXT NOT NULL, created_at INTEGER NOT NULL, UNIQUE(peer_id,kind,direction,item_id)); CREATE INDEX IF NOT EXISTS conversation_order ON conversation_events(peer_id,sequence DESC); CREATE TABLE IF NOT EXISTS conversation_reads (peer_id TEXT PRIMARY KEY NOT NULL, through_sequence INTEGER NOT NULL);")?;
    // Old records have no insertion order. Preserve their previous deterministic
    // timestamp/key ordering once; all future events use their committed order.
    tx.execute_batch("INSERT INTO conversation_events(peer_id,kind,item_id,direction,created_at) SELECT peer_id,kind,item_id,direction,created_at FROM (SELECT peer_id,'text' AS kind,id AS item_id,direction,created_at,('message:' || direction || ':' || id) AS sort_key FROM chat_messages UNION ALL SELECT json_extract(value,'$.peer.device_id'),'transfer',substr(key,6),json_extract(value,'$.direction'),json_extract(value,'$.created_at'),('transfer:' || substr(key,6)) FROM kv WHERE substr(key,1,5)='task:') old WHERE NOT EXISTS (SELECT 1 FROM conversation_events e WHERE e.peer_id=old.peer_id AND e.kind=old.kind AND e.direction=old.direction AND e.item_id=old.item_id) ORDER BY created_at,sort_key,peer_id;")?;
    let peers: Vec<(String, u64)> = {
        let mut stmt = tx.prepare("SELECT peer_id,MAX(sequence) FROM conversation_events WHERE peer_id NOT IN (SELECT peer_id FROM conversation_reads) GROUP BY peer_id")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (peer, maximum) in peers {
        let device: Option<String> = tx
            .query_row(
                "SELECT value FROM kv WHERE key=?1",
                [format!("device:{peer}")],
                |row| row.get(0),
            )
            .optional()?;
        let unread = device
            .as_deref()
            .map(serde_json::from_str::<DeviceRecord>)
            .transpose()?
            .map_or(0, |device| device.unread_count);
        let first_unread: Option<u64> = if unread > 0 {
            tx.query_row("SELECT MIN(sequence) FROM (SELECT sequence FROM conversation_events WHERE peer_id=?1 AND direction='receive' ORDER BY sequence DESC LIMIT ?2)", params![peer,unread], |row| row.get(0))?
        } else {
            None
        };
        let through = first_unread.map_or(maximum, |sequence| sequence.saturating_sub(1));
        tx.execute(
            "INSERT INTO conversation_reads(peer_id,through_sequence) VALUES (?1,?2)",
            params![peer, through],
        )?;
        if device.is_some() {
            refresh_unread(&tx, &peer)?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn refresh_unread(conn: &Connection, peer_id: &str) -> Result<()> {
    let json: String = conn
        .query_row(
            "SELECT value FROM kv WHERE key=?1",
            [format!("device:{peer_id}")],
            |row| row.get(0),
        )
        .optional()?
        .context("设备不存在")?;
    let mut device: DeviceRecord = serde_json::from_str(&json)?;
    let unread: u64 = conn.query_row("SELECT COUNT(*) FROM conversation_events e LEFT JOIN task_history h ON e.kind='transfer' AND h.id=e.item_id WHERE e.peer_id=?1 AND e.direction='receive' AND e.sequence>COALESCE((SELECT through_sequence FROM conversation_reads WHERE peer_id=?1),0) AND COALESCE(h.hidden,0)=0", [peer_id], |row| row.get(0))?;
    device.unread_count = unread.min(u32::MAX as u64) as u32;
    write_device(conn, &device)
}

fn read_history(conn: &Connection, id: &str) -> Result<Option<HistoryMeta>> {
    Ok(conn
        .query_row(
            "SELECT updated_at,finished_at,hidden FROM task_history WHERE id=?1",
            [id],
            |row| {
                Ok(HistoryMeta {
                    updated_at: row.get(0)?,
                    finished_at: row.get(1)?,
                    hidden: row.get(2)?,
                })
            },
        )
        .optional()?)
}

fn write_history(conn: &Connection, id: &str, meta: &HistoryMeta) -> Result<()> {
    conn.execute("INSERT INTO task_history(id,updated_at,finished_at,hidden) VALUES (?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at,finished_at=excluded.finished_at,hidden=excluded.hidden", params![id,meta.updated_at,meta.finished_at,meta.hidden])?;
    Ok(())
}

pub fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn read_device(conn: &Connection, peer: &PeerEndpoint) -> Result<DeviceRecord> {
    let json: Option<String> = conn
        .query_row(
            "SELECT value FROM kv WHERE key=?1",
            [format!("device:{}", peer.device_id)],
            |r| r.get(0),
        )
        .optional()?;
    match json {
        Some(json) => Ok(serde_json::from_str(&json)?),
        None => Ok(DeviceRecord {
            peer: peer.clone(),
            app_version: String::new(),
            last_seen: 0,
            last_activity: 0,
            unread_count: 0,
            draft: String::new(),
        }),
    }
}

fn write_device(conn: &Connection, device: &DeviceRecord) -> Result<()> {
    conn.execute("INSERT INTO kv(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![format!("device:{}",device.peer.device_id),serde_json::to_string(device)?])?;
    Ok(())
}

fn decode<T: DeserializeOwned>(conn: &Connection, key: &str, value: &str) -> Result<T> {
    let mut value: serde_json::Value = serde_json::from_str(value)?;
    if key.starts_with("task:") && value.get("manifest").is_none() {
        let immutable: String = conn
            .query_row("SELECT value FROM task_static WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .context("任务清单丢失")?;
        if let serde_json::Value::Object(fields) = serde_json::from_str(&immutable)? {
            value
                .as_object_mut()
                .context("任务数据格式错误")?
                .extend(fields);
        }
    }
    serde_json::from_value(value).context("读取本地数据失败")
}
