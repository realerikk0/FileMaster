//! Evidence-bearing operations on the existing authenticated desktop session.
//! Results are transient; durable deduplication never stores clipboard/UI text.
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn operation_id(actor: &str, request: &str) -> String {
    let hash = Sha256::digest(format!("filemaster-operation-v1\0{actor}\0{request}"));
    uuid::Uuid::from_slice(&hash[..16])
        .expect("16 byte digest")
        .to_string()
}
pub fn failure(args: &Value, code: &str, message: &str) -> Value {
    json!({"operationId":Value::Null,"requestId":args.get("requestId"),"sessionId":args.get("sessionId"),"sessionGeneration":args.get("sessionGeneration"),"status":"failed","completedStage":"accepted","verification":"unavailable","stateRevision":0,"observedAt":now_ms(),"result":null,"error":{"code":code,"message":message},"retryPolicy":if matches!(code,"focus_changed"|"stale_frame"|"stale_element") {"new_observation_required"}else{"manual_action"}})
}
pub fn success(result: Value, stage: &str, verification: &str) -> Value {
    json!({"status":"succeeded","completedStage":stage,"verification":verification,"result":result,"error":null,"retryPolicy":"safe_same_request"})
}
#[derive(Clone, Serialize, Deserialize)]
struct Persisted {
    actor: String,
    digest: String,
    envelope: Value,
}
#[derive(Clone)]
pub(crate) struct Lease {
    id: String,
    session: String,
    actor: String,
    expires: u64,
    physical: Option<u64>,
    native_epoch: Option<u64>,
    until: Instant,
}
#[derive(Clone)]
struct FrameMapping {
    session: String,
    generation: String,
    display: RemoteDisplay,
    layout: u64,
    width: u32,
    height: u32,
    captured: u64,
    captured_instant: Instant,
    origin_x: f64,
    origin_y: f64,
    span_width: f64,
    span_height: f64,
    window: Value,
}
struct CachedResult {
    value: Value,
    inserted: Instant,
}
struct JournalData {
    cache: HashMap<String, CachedResult>,
    events: VecDeque<Value>,
    revision: u64,
    reserved: u64,
    initialization_error: Option<String>,
}
pub struct OperationLedger {
    store: Arc<Store>,
    data: Arc<Mutex<JournalData>>,
    gate: Mutex<()>,
    secret: Result<Vec<u8>, String>,
}
pub enum Admission {
    Existing(Value),
    New(Value),
}
impl OperationLedger {
    pub fn new(store: Arc<Store>) -> Self {
        // A per-installation random key prevents dictionary attacks on short text digests.
        let secret = (|| -> Result<Vec<u8>> {
            let root = store.root.canonicalize()?;
            let path = root.join("operation-digest.key");
            if !path.try_exists()? {
                let mut key = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut key);
                crate::mcp::ipc::private_write_new(&path, &key)?;
            }
            let key = crate::mcp::ipc::private_read(&path, 32)?;
            ensure!(key.len() == 32, "invalid operation key length");
            Ok(key)
        })()
        .map_err(|e| e.to_string());
        let base = store.get::<u64>("operation:revision_upper");
        let initialization_error = base.as_ref().err().map(ToString::to_string);
        let revision = base
            .ok()
            .flatten()
            .unwrap_or(0)
            .max(now_ms().saturating_mul(1000));
        let data = Arc::new(Mutex::new(JournalData {
            cache: HashMap::new(),
            events: VecDeque::new(),
            revision,
            reserved: revision,
            initialization_error,
        }));
        let weak = Arc::downgrade(&data);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            let Some(data) = weak.upgrade() else {
                break;
            };
            data.lock()
                .unwrap()
                .cache
                .retain(|_, v| v.inserted.elapsed() < Duration::from_secs(60));
        });
        Self {
            store,
            data,
            gate: Mutex::new(()),
            secret,
        }
    }
    fn key(actor: &str, request: &str) -> String {
        format!(
            "operation:v1:{}",
            hex::encode(Sha256::digest(format!("{actor}\0{request}")))
        )
    }
    fn digest(&self, action: &str, args: &Value) -> Result<String> {
        let secret = self.secret.as_ref().map_err(|e| anyhow!("{e}"))?;
        let mut inner = [0x36u8; 64];
        let mut outer = [0x5cu8; 64];
        for (i, b) in secret.iter().enumerate() {
            inner[i] ^= b;
            outer[i] ^= b;
        }
        let mut hash = Sha256::new();
        hash.update(inner);
        hash.update(action.as_bytes());
        hash.update([0]);
        hash.update(serde_json::to_vec(&canonical(args))?);
        let mut final_hash = Sha256::new();
        final_hash.update(outer);
        final_hash.update(hash.finalize());
        Ok(hex::encode(final_hash.finalize()))
    }
    pub fn begin(&self, actor: &str, action: &str, args: &Value) -> Result<Admission> {
        let _gate = self.gate.lock().unwrap();
        let request = args["requestId"].as_str().context("requestId required")?;
        ensure!(
            !request.is_empty() && request.len() <= 128 && !request.chars().any(char::is_control),
            "invalid requestId"
        );
        let key = Self::key(actor, request);
        let digest = self.digest(action, args)?;
        if let Some(saved) = self.store.get::<Persisted>(&key)? {
            if saved.digest != digest {
                return Ok(Admission::Existing(failure(
                    args,
                    "request_conflict",
                    "相同 requestId 的参数不同",
                )));
            }
            if let Some(value) = self
                .data
                .lock()
                .unwrap()
                .cache
                .get(&key)
                .filter(|v| v.inserted.elapsed() < Duration::from_secs(60))
            {
                return Ok(Admission::Existing(value.value.clone()));
            }
            return Ok(Admission::Existing(recovered(saved.envelope)));
        }
        let envelope = json!({"operationId":operation_id(actor,request),"requestId":request,"sessionId":args.get("sessionId"),"sessionGeneration":args.get("sessionGeneration"),"status":"running","completedStage":if action.starts_with("file_transfer_"){"accepted"}else{"remote_received"},"verification":"unverified","observedAt":now_ms(),"result":null,"error":null,"retryPolicy":"query_first"});
        let envelope = self.revise(envelope)?;
        let persisted = Persisted {
            actor: actor.into(),
            digest,
            envelope: sanitized(&envelope),
        };
        let id = envelope["operationId"]
            .as_str()
            .context("operation ID missing")?;
        self.store.put_batch_once(
            &format!("operation:admitted:{id}"),
            &[
                (key.clone(), serde_json::to_string(&persisted)?),
                (
                    format!("operation:index:{id}"),
                    serde_json::to_string(&key)?,
                ),
            ],
        )?;
        self.data.lock().unwrap().cache.insert(
            key,
            CachedResult {
                value: envelope.clone(),
                inserted: Instant::now(),
            },
        );
        Ok(Admission::New(envelope))
    }
    pub fn complete(
        &self,
        actor: &str,
        args: &Value,
        mut envelope: Value,
        result: Value,
    ) -> Result<Value> {
        let _gate = self.gate.lock().unwrap();
        for field in [
            "status",
            "completedStage",
            "verification",
            "result",
            "error",
            "retryPolicy",
        ] {
            if let Some(value) = result.get(field) {
                envelope[field] = value.clone();
            }
        }
        envelope = self.revise(envelope)?;
        let key = Self::key(
            actor,
            args["requestId"].as_str().context("requestId required")?,
        );
        let mut saved = self
            .store
            .get::<Persisted>(&key)?
            .context("operation admission missing")?;
        saved.envelope = sanitized(&envelope);
        self.store.put(&key, &saved)?;
        let mut data = self.data.lock().unwrap();
        if data.cache.len() >= 512 {
            data.cache.clear();
        }
        data.cache.insert(
            key,
            CachedResult {
                value: envelope.clone(),
                inserted: Instant::now(),
            },
        );
        Ok(envelope)
    }
    pub fn observe(&self, args: &Value, mut result: Value) -> Value {
        result["operationId"] = json!(uuid::Uuid::new_v4().to_string());
        for field in ["requestId", "sessionId", "sessionGeneration"] {
            result[field] = args.get(field).cloned().unwrap_or(Value::Null);
        }
        self.revise(result)
            .unwrap_or_else(|_| failure(args, "storage_unavailable", "无法分配操作状态版本"))
    }
    fn revise(&self, mut value: Value) -> Result<Value> {
        let mut data = self.data.lock().unwrap();
        ensure!(
            data.initialization_error.is_none(),
            "operation revision initialization failed"
        );
        if data.revision >= data.reserved {
            let next = data
                .revision
                .checked_add(1_000_000)
                .context("operation revision exhausted")?;
            ensure!(
                next <= 9_007_199_254_740_991,
                "operation revision exceeds JSON safe integer"
            );
            self.store.put("operation:revision_upper", &next)?;
            data.reserved = next;
        }
        data.revision += 1;
        value["stateRevision"] = json!(data.revision);
        value["observedAt"] = json!(now_ms());
        if value["requestId"].is_string() || value.get("event").is_some() {
            data.events.push_back(sanitized(&value));
            while data.events.len() > 1000 {
                data.events.pop_front();
            }
        }
        Ok(value)
    }
    pub fn event(&self, session: &str, kind: &str) {
        let _ = self.revise(json!({"sessionId":session,"event":kind,"result":null}));
    }
    pub fn get(&self, actor: &str, args: &Value) -> Result<Value> {
        let key = if let Some(request) = args["requestId"].as_str() {
            Some(Self::key(actor, request))
        } else if let Some(id) = args["operationId"].as_str() {
            self.store.get::<String>(&format!("operation:index:{id}"))?
        } else {
            None
        };
        let Some(key) = key else {
            return Ok(failure(args, "invalid_argument", "操作记录不存在"));
        };
        let Some(p) = self.store.get::<Persisted>(&key)? else {
            return Ok(failure(args, "invalid_argument", "操作记录不存在"));
        };
        if p.actor != actor || p.envelope["sessionId"] != args["sessionId"] {
            return Ok(failure(args, "invalid_argument", "操作记录不存在"));
        }
        Ok(self
            .data
            .lock()
            .unwrap()
            .cache
            .get(&key)
            .filter(|v| v.inserted.elapsed() < Duration::from_secs(60))
            .map(|v| v.value.clone())
            .unwrap_or_else(|| recovered(p.envelope)))
    }

    fn events(&self, session: &str, after: u64, limit: usize) -> Value {
        let data = self.data.lock().unwrap();
        let matches: Vec<_> = data
            .events
            .iter()
            .filter(|v| {
                v["sessionId"] == session && v["stateRevision"].as_u64().unwrap_or(0) > after
            })
            .collect();
        let events: Vec<_> = matches.iter().take(limit).map(|v| (*v).clone()).collect();
        let next = events
            .last()
            .and_then(|v| v["stateRevision"].as_u64())
            .unwrap_or(after.max(data.revision));
        json!({"events":events,"nextRevision":next,"truncated":matches.len()>limit,"gap":after>0&&data.events.front().and_then(|v|v["stateRevision"].as_u64()).is_some_and(|r|after<r.saturating_sub(1))})
    }
}
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<_> = object.keys().collect();
            keys.sort();
            let mut result = serde_json::Map::new();
            for key in keys {
                result.insert(key.clone(), canonical(&object[key]));
            }
            Value::Object(result)
        }
        Value::Array(array) => Value::Array(array.iter().map(canonical).collect()),
        _ => value.clone(),
    }
}
fn sanitized(value: &Value) -> Value {
    let mut v = value.clone();
    v["result"] = if value["result"]["transferId"].is_string() {
        json!({"transferId":value["result"]["transferId"],"manifestDigest":value["result"]["manifestDigest"]})
    } else {
        Value::Null
    };
    if let Some(e) = v.get_mut("error").and_then(Value::as_object_mut) {
        e.remove("message");
    }
    v
}
fn recovered(mut value: Value) -> Value {
    if matches!(value["status"].as_str(), Some("running" | "accepted")) {
        value["status"] = json!("unknown");
        value["error"] =
            json!({"code":"result_unknown","message":"进程重启后无法确认副作用；禁止重放"});
    }
    value["result"] = sanitized(&value)["result"].clone();
    value["verification"] = json!("unavailable");
    value["verificationReason"] = json!("result_payload_expired_or_process_restarted");
    if value["error"].is_object() && value["error"].get("message").is_none() {
        value["error"]["message"] = json!("详细错误内容已过期；请重新观察或查询相关任务");
    }
    value["retryPolicy"] = json!("query_first");
    value
}
pub(crate) struct OperationState {
    pub ledger: OperationLedger,
    lease: Mutex<Option<Lease>>,
    frames: Mutex<HashMap<String, FrameMapping>>,
    revoked: Mutex<HashSet<String>>,
    focus: Mutex<HashMap<String, Value>>,
    serial: tokio::sync::Mutex<()>,
}
impl OperationState {
    pub(super) fn new(store: Arc<Store>) -> Self {
        Self {
            ledger: OperationLedger::new(store),
            lease: Mutex::new(None),
            frames: Mutex::new(HashMap::new()),
            revoked: Mutex::new(HashSet::new()),
            focus: Mutex::new(HashMap::new()),
            serial: tokio::sync::Mutex::new(()),
        }
    }
}

fn needs_lease(action: &str) -> bool {
    matches!(
        action,
        "input_key" | "input_pointer" | "input_paste" | "window_focus" | "ui_action"
    )
}
fn mutates(action: &str) -> bool {
    needs_lease(action)
        || matches!(
            action,
            "clipboard_write" | "control_acquire" | "control_release" | "open_transfer_folder"
        )
}

// This classification is deliberately independent of requestId: operation_get
// reads an existing request, while client_revoke changes authorization without
// a caller-supplied requestId. Unknown future actions stay conservative.
fn is_observation(action: &str) -> bool {
    matches!(
        action,
        "session_state"
            | "screen_capture"
            | "clipboard_read"
            | "windows_list"
            | "ui_tree"
            | "operation_get"
            | "events_poll"
    )
}

struct TransportFailure {
    kind: &'static str,
    http_status: Option<u16>,
}
impl TransportFailure {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            http_status: None,
        }
    }
    fn request(error: reqwest::Error) -> Self {
        // Never expose error strings: reqwest errors can include URLs. These
        // stable categories contain no peer address, response body or secrets.
        Self::new(if error.is_connect() && error.is_timeout() {
            "connect_timeout"
        } else if error.is_timeout() {
            "request_timeout"
        } else if error.is_connect() {
            "connect_failed"
        } else if error.is_body() {
            "response_interrupted"
        } else {
            "transport_failed"
        })
    }
}

fn transport_failure(action: &str, args: &Value, actor: &str, error: TransportFailure) -> Value {
    let observation = is_observation(action);
    let mut value = failure(
        args,
        if observation {
            "transport_failed"
        } else {
            "result_unknown"
        },
        if observation {
            "远端读取未返回有效回执；恢复连接后可重新发起只读观察"
        } else {
            "未取得完整有效回执；先查询已有操作或人工确认，不要新建请求重试"
        },
    );
    value["error"]["transportKind"] = json!(error.kind);
    if let Some(status) = error.http_status {
        value["error"]["httpStatus"] = json!(status);
    }
    if observation {
        value["completedStage"] = Value::Null;
        value["retryPolicy"] = json!("new_observation_required");
    } else {
        value["status"] = json!("unknown");
        value["operationId"] = args["requestId"]
            .as_str()
            .map(|request| json!(operation_id(actor, request)))
            .unwrap_or(Value::Null);
        value["retryPolicy"] = json!(if args["requestId"].is_string() {
            "query_first"
        } else {
            "manual_action"
        });
    }
    value
}
impl RemoteManager {
    pub fn operation_ledger(&self) -> &OperationLedger {
        &self.operations.ledger
    }
    pub async fn release_client(self: &Arc<Self>, principal: &str) -> Vec<Value> {
        let mut receipts = Vec::new();
        let sessions = self.status().sessions;
        for session in sessions
            .into_iter()
            .filter(|s| s.role == "controller" && s.operation_version >= 1)
        {
            let args =
                json!({"sessionId":session.id,"sessionGeneration":session.session_generation});
            let value = self
                .automation("client_revoke", args.clone(), principal)
                .await
                .unwrap_or_else(|_| {
                    let mut v = failure(&args, "result_unknown", "无法确认远端撤销状态");
                    v["status"] = json!("unknown");
                    v
                });
            receipts.push(value);
        }
        receipts
    }
    pub fn automation_peer(&self, args: &Value) -> Result<PeerEndpoint> {
        let session = self.session(args["sessionId"].as_str().context("sessionId required")?)?;
        ensure!(
            session.role == "controller" && self.active(&session),
            "disconnected"
        );
        ensure!(
            args["sessionGeneration"].as_str() == Some(&session.generation),
            "generation_mismatch"
        );
        Ok(session.peer.clone())
    }
    pub async fn automation(
        self: &Arc<Self>,
        action: &str,
        mut args: Value,
        principal: &str,
    ) -> Result<Value> {
        if action == "sessions_list" {
            return Ok(self.operations.ledger.observe(
                &args,
                success(
                    json!({"sessions":self.status().sessions}),
                    "postcondition_verified",
                    "verified",
                ),
            ));
        }
        let Some(id) = args["sessionId"].as_str() else {
            return Ok(failure(&args, "invalid_argument", "必须指定 sessionId"));
        };
        let session = match self.session(id) {
            Ok(s) => s,
            Err(_) => return Ok(failure(&args, "session_not_found", "远控会话不存在")),
        };
        if session.role != "controller" {
            return Ok(failure(
                &args,
                "permission_denied",
                "只能操作已授权的远端会话",
            ));
        }
        if session.operation_version < 1 {
            return Ok(failure(
                &args,
                "unsupported",
                "远端版本不支持操作回执；请升级被控端",
            ));
        }
        if action == "session_state" && args.get("sessionGeneration").is_none() {
            args["sessionGeneration"] = json!(session.generation);
        }
        if args["sessionGeneration"].as_str() != Some(&session.generation) {
            return Ok(failure(&args, "generation_mismatch", "会话代次已改变"));
        }
        // An established pool is not an authorization grant. Recheck the current
        // pairing and session on every operation, including read-only requests.
        if crate::pairing::ensure_remote_authorized(
            &self.store,
            &self.identity.device_id,
            &session.peer.device_id,
        )
        .is_err()
        {
            return Ok(failure(&args, "permission_denied", "设备配对授权已撤销"));
        }
        if !self.active(&session) {
            return Ok(failure(&args, "disconnected", "远控会话已结束"));
        }
        let Some(client) = session.operation_client.as_ref() else {
            return Ok(failure(&args, "disconnected", "会话操作连接不可用"));
        };
        let transport: std::result::Result<Value, TransportFailure> = async {
            let response = client
                .post(format!(
                    "https://{}/v2/remote/sessions/{}/operation",
                    session.peer.address, session.id
                ))
                .bearer_auth(&session.token)
                .json(&json!({"action":action,"args":args,"principal":principal}))
                .timeout(Duration::from_millis(
                    args["timeoutMs"].as_u64().unwrap_or(8000).clamp(100, 30000) + 2000,
                ))
                .send()
                .await
                .map_err(TransportFailure::request)?;
            if matches!(response.status().as_u16(), 401 | 403 | 404) {
                return Ok(failure(&args, "permission_denied", "远端拒绝会话操作授权"));
            }
            if !response.status().is_success() {
                return Err(TransportFailure {
                    kind: "http_status",
                    http_status: Some(response.status().as_u16()),
                });
            }
            use futures_util::StreamExt;
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(TransportFailure::request)?;
                if bytes.len().saturating_add(chunk.len()) > 16 * 1024 * 1024 {
                    return Err(TransportFailure::new("response_too_large"));
                }
                bytes.extend_from_slice(&chunk);
            }
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|_| TransportFailure::new("invalid_receipt"))?;
            if !value.is_object()
                || value["sessionId"] != session.id
                || value["sessionGeneration"] != session.generation
            {
                return Err(TransportFailure::new("receipt_session_mismatch"));
            }
            Ok(value)
        }
        .await;
        match transport {
            Ok(value) => Ok(value),
            Err(error) => Ok(transport_failure(
                action,
                &args,
                &format!("{}:{principal}", self.identity.device_id),
                error,
            )),
        }
    }

    pub(crate) async fn host_operation(
        self: &Arc<Self>,
        session: Arc<Session>,
        action: String,
        args: Value,
        principal: String,
    ) -> Result<Value> {
        if !args.is_object() {
            return Ok(failure(&args, "invalid_argument", "操作参数必须是对象"));
        }
        if !matches!(action.as_str(), "client_revoke" | "open_transfer_folder") {
            if let Err(e) = crate::mcp::schema::validate(&format!("filemaster_{action}"), &args) {
                return Ok(failure(&args, "invalid_argument", &e));
            }
        }
        if principal.is_empty() || principal.len() > 128 {
            return Ok(failure(&args, "invalid_argument", "无效的调用方标识"));
        }
        if args["sessionId"] != session.id || args["sessionGeneration"] != session.generation {
            return Ok(failure(&args, "generation_mismatch", "会话代次不匹配"));
        }
        let actor = format!("{}:{principal}", session.peer.device_id);
        if action == "client_revoke" {
            self.operations
                .revoked
                .lock()
                .unwrap()
                .insert(actor.clone());
            self.revoke_automation_matching(None, None, Some(&actor), "client_revoked");
            return Ok(self.operations.ledger.observe(
                &args,
                success(
                    json!({"revoked":true,"inputState":"release_requested"}),
                    "remote_received",
                    "unverified",
                ),
            ));
        }
        if action == "operation_get" {
            return self.operations.ledger.get(&actor, &args);
        }
        if self.operations.revoked.lock().unwrap().contains(&actor) {
            return Ok(failure(&args, "permission_denied", "客户端权限已撤销"));
        }
        if action == "events_poll" {
            let after = args["afterRevision"].as_u64().unwrap_or(0);
            let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
            let wait = args["waitMs"].as_u64().unwrap_or(0).min(5000);
            let start = Instant::now();
            loop {
                let events = self.operations.ledger.events(&session.id, after, limit);
                if events["events"].as_array().is_some_and(|a| !a.is_empty())
                    || start.elapsed().as_millis() >= u128::from(wait)
                {
                    return Ok(self
                        .operations
                        .ledger
                        .observe(&args, success(events, "postcondition_verified", "verified")));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if !mutates(&action) {
            let result = self
                .perform_operation(&session, &actor, &action, &args)
                .await
                .unwrap_or_else(|e| failure(&args, "invalid_argument", &e.to_string()));
            return Ok(self.operations.ledger.observe(&args, result));
        }
        let accepted = match self.operations.ledger.begin(&actor, &action, &args) {
            Ok(Admission::Existing(v)) => return Ok(v),
            Ok(Admission::New(v)) => v,
            Err(e) => return Ok(failure(&args, "invalid_argument", &e.to_string())),
        };
        let manager = self.clone();
        let input = args.clone();
        let initial = accepted.clone();
        let wait = args["timeoutMs"].as_u64().unwrap_or(8000).clamp(100, 30000);
        let task = tokio::spawn(async move {
            let result = manager
                .perform_operation(&session, &actor, &action, &input)
                .await
                .unwrap_or_else(|_| {
                    let mut v = failure(
                        &input,
                        "result_unknown",
                        "执行或回执持久化失败；先查询与观察，不要重放",
                    );
                    v["status"] = json!("unknown");
                    v["completedStage"] = initial["completedStage"].clone();
                    v["retryPolicy"] = json!("query_first");
                    v
                });
            manager
                .operations
                .ledger
                .complete(&actor, &input, initial, result)
        });
        match tokio::time::timeout(Duration::from_millis(wait), task).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => {
                let mut v = accepted;
                v["status"] = json!("unknown");
                v["error"] = json!({"code":"result_unknown","message":"操作任务中断"});
                Ok(v)
            }
            Err(_) => Ok(accepted),
        }
    }
    pub(super) fn observe_focus(&self, session: &str, observed: &Value) {
        let window = &observed["result"]["foregroundWindow"];
        let identity = json!({"windowId":window["windowId"],"focusVersion":window["focusVersion"],"bounds":window["bounds"]});
        let changed = self
            .operations
            .focus
            .lock()
            .unwrap()
            .insert(session.into(), identity.clone())
            .is_none_or(|previous| previous != identity);
        if changed {
            self.operations.ledger.event(session, "focus_changed");
        }
    }
    pub fn revoke_automation(&self, session: Option<&str>, reason: &str) -> Option<Value> {
        self.revoke_automation_matching(session, None, None, reason)
    }
    fn revoke_automation_matching(
        &self,
        session: Option<&str>,
        expected_id: Option<&str>,
        expected_actor: Option<&str>,
        reason: &str,
    ) -> Option<Value> {
        let removed = {
            let mut lease = self.operations.lease.lock().unwrap();
            if lease.as_ref().is_some_and(|l| {
                session.is_none_or(|s| s == l.session)
                    && expected_id.is_none_or(|id| id == l.id)
                    && expected_actor.is_none_or(|actor| actor == l.actor)
            }) {
                // Keep admission closed until this lease's native releases have
                // been attempted. A delayed second global release could touch a new lease.
                self.backend.cancel_operations();
                let mut confirmed = self.backend.cancellation_status();
                if self
                    .manual_recovery_required
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    confirmed = None;
                }
                // Persist the outcome before opening admission. An old operation
                // completion must not erase this failure after the lease is gone.
                if self
                    .store
                    .put("operation:input_uncertain", &(confirmed != Some(true)))
                    .is_err()
                {
                    confirmed = None;
                }
                if confirmed != Some(true) {
                    self.manual_recovery_required
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                lease.take().map(|l| (l, confirmed))
            } else {
                None
            }
        };
        removed.map(|(lease,confirmed)|{
            self.operations.ledger.event(&lease.session,reason);
            if confirmed==Some(true){success(json!({"controlLeaseId":lease.id,"inputState":"released","releaseEvidence":"owned key/button-up inputs accepted; physical key state is not proven"}),"os_applied","unverified")}
            else {let mut value=failure(&json!({"sessionId":lease.session}),"input_state_unknown","控制权已撤销，但无法确认本次输入释放");value["status"]=json!("unknown");value["completedStage"]=json!("remote_received");value["retryPolicy"]=json!("manual_action");value}
        })
    }
    fn checked_lease(&self, session: &Session, actor: &str, args: &Value) -> Result<Lease> {
        let lease = self
            .operations
            .lease
            .lock()
            .unwrap()
            .clone()
            .context("control_busy")?;
        ensure!(
            lease.session == session.id
                && lease.actor == actor
                && args["controlLeaseId"] == lease.id
                && lease.until > Instant::now()
                && lease.physical == self.backend.physical_input_revision(),
            "control_busy"
        );
        Ok(lease)
    }
    pub fn confirm_input_recovery(&self) -> Result<()> {
        ensure!(
            self.state.lock().unwrap().sessions.is_empty(),
            "请先断开所有远控会话"
        );
        self.backend.cancel_operations();
        self.backend.release_all();
        self.store.put("operation:input_uncertain", &false)?;
        self.store.put("operation:manual_input_uncertain", &false)?;
        self.manual_recovery_required
            .store(false, std::sync::atomic::Ordering::Release);
        self.state.lock().unwrap().input_fault = false;
        Ok(())
    }
    async fn perform_operation(
        self: &Arc<Self>,
        session: &Arc<Session>,
        actor: &str,
        action: &str,
        args: &Value,
    ) -> Result<Value> {
        if self.operations.revoked.lock().unwrap().contains(actor) {
            return Ok(failure(args, "permission_denied", "客户端权限已撤销"));
        }
        if !self.active(session) {
            return Ok(failure(args, "disconnected", "会话已断开"));
        }
        if !self.backend.permissions().ready() {
            return Ok(failure(
                args,
                "permission_denied",
                "桌面不可访问或权限被撤销",
            ));
        }
        match action {
            "session_state" => {
                let backend = self.backend.clone();
                let observed =
                    blocking(move || backend.operation("window_state", &json!({}))).await?;
                self.observe_focus(&session.id, &observed);
                let lease = self
                    .operations
                    .lease
                    .lock()
                    .unwrap()
                    .clone()
                    .filter(|l| l.until > Instant::now());
                let (display, layout) = session.selected()?;
                return Ok(success(
                    json!({"session":session.view(&[]),"remoteDevice":{"deviceId":self.identity.device_id,"name":self.store.settings()?.device_name},"foreground":observed.get("result"),"foregroundError":observed.get("error"),"controller":lease.as_ref().map(|l|&l.actor),"controlLeaseId":lease.as_ref().filter(|l|l.actor==actor).map(|l|&l.id),"leaseExpiresAt":lease.as_ref().map(|l|l.expires),"inputRoute":if lease.is_some(){"remote"}else{"local"},"inputState":if self.manual_recovery_required.load(std::sync::atomic::Ordering::Acquire)||self.store.get::<bool>("operation:input_uncertain")?.unwrap_or(false){"input_state_unknown"}else{"ready"},"display":display,"layoutVersion":layout}),
                    "postcondition_verified",
                    "verified",
                ));
            }
            "control_acquire" => {
                if self.backend.cancellation_status().is_none() {
                    return Ok(failure(
                        args,
                        "unsupported",
                        "此平台不支持可确认释放的远端输入",
                    ));
                }
                if self
                    .manual_recovery_required
                    .load(std::sync::atomic::Ordering::Acquire)
                    || self
                        .store
                        .get::<bool>("operation:input_uncertain")?
                        .unwrap_or(false)
                {
                    return Ok(failure(
                        args,
                        "input_state_unknown",
                        "前次输入状态不确定；本机确认后才能继续",
                    ));
                }
                let _serial = self.operations.serial.lock().await;
                let _input = self.input_gate.lock().await;
                self.reconcile_manual_release()?;
                if !self.active(session) {
                    return Ok(failure(args, "disconnected", "会话在等待控制权时已断开"));
                }
                if self.operations.revoked.lock().unwrap().contains(actor) {
                    return Ok(failure(args, "permission_denied", "客户端权限已撤销"));
                }
                if self.state.lock().unwrap().input_fault
                    || self
                        .manual_recovery_required
                        .load(std::sync::atomic::Ordering::Acquire)
                    || self
                        .store
                        .get::<bool>("operation:input_uncertain")?
                        .unwrap_or(false)
                {
                    return Ok(failure(args, "input_state_unknown", "输入状态尚未确认"));
                }
                if self.inputs.lock().unwrap().has_other_owners(&session.id) {
                    return Ok(failure(args, "control_busy", "其他协作者仍持有按键或鼠标"));
                }
                if self
                    .state
                    .lock()
                    .unwrap()
                    .sessions
                    .iter()
                    .filter(|s| !(actor.ends_with(":desktop-ui") && s.id == session.id))
                    .any(|s| {
                        s.data
                            .lock()
                            .unwrap()
                            .last_activity
                            .is_some_and(|t| t.elapsed() < ACTIVE_DURATION)
                    })
                {
                    return Ok(failure(args, "control_busy", "人工控制正在活动"));
                }
                self.release_session_inputs_locked(session).await?;
                if self.operations.revoked.lock().unwrap().contains(actor) {
                    return Ok(failure(args, "permission_denied", "客户端权限已撤销"));
                }
                let mut lease = self.operations.lease.lock().unwrap();
                if lease.as_ref().is_some_and(|l| l.until > Instant::now()) {
                    return Ok(failure(args, "control_busy", "已有控制者持有租约"));
                }
                if let Some(expired) = lease.clone() {
                    drop(lease);
                    self.revoke_automation_matching(
                        Some(&expired.session),
                        Some(&expired.id),
                        None,
                        "lease_expired",
                    );
                    lease = self.operations.lease.lock().unwrap();
                }
                if self
                    .manual_recovery_required
                    .load(std::sync::atomic::Ordering::Acquire)
                    || self
                        .store
                        .get::<bool>("operation:input_uncertain")?
                        .unwrap_or(false)
                {
                    return Ok(failure(args, "input_state_unknown", "输入释放尚未确认"));
                }
                let duration = args["leaseMs"].as_u64().unwrap_or(15000);
                if !(1000..=30000).contains(&duration) {
                    return Ok(failure(args, "invalid_argument", "租约须为 1000–30000 ms"));
                }
                let l = Lease {
                    id: uuid::Uuid::new_v4().to_string(),
                    session: session.id.clone(),
                    actor: actor.into(),
                    expires: now_ms() + duration,
                    physical: self.backend.physical_input_revision(),
                    native_epoch: self.backend.cancellation_revision(),
                    until: Instant::now() + Duration::from_millis(duration),
                };
                *lease = Some(l.clone());
                drop(lease);
                let manager = Arc::downgrade(self);
                let lease_id = l.id.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        let Some(m) = manager.upgrade() else { break };
                        let old = m.operations.lease.lock().unwrap().clone();
                        match old {
                            Some(x) if x.id == lease_id => {
                                if x.until <= Instant::now() {
                                    m.revoke_automation_matching(
                                        Some(&x.session),
                                        Some(&x.id),
                                        None,
                                        "lease_expired",
                                    );
                                    break;
                                } else if x.physical != m.backend.physical_input_revision() {
                                    m.revoke_automation_matching(
                                        Some(&x.session),
                                        Some(&x.id),
                                        None,
                                        "human_takeover",
                                    );
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                });
                return Ok(success(
                    json!({"controlLeaseId":l.id,"expiresAt":l.expires}),
                    "remote_received",
                    "verified",
                ));
            }
            "control_release" => {
                let lease = match self.checked_lease(session, actor, args) {
                    Ok(lease) => lease,
                    Err(e) => return Ok(failure(args, "control_busy", &e.to_string())),
                };
                return Ok(self
                    .revoke_automation_matching(
                        Some(&session.id),
                        Some(&lease.id),
                        Some(actor),
                        "control_released",
                    )
                    .unwrap_or_else(|| failure(args, "control_busy", "控制权已改变")));
            }
            "screen_capture" => return self.operation_capture(session, args).await,
            "open_transfer_folder" => {
                let id = args["transferId"].as_str().context("transferId required")?;
                let path =
                    crate::receiver::verified_directory(&self.store, id, &session.peer.device_id)?;
                #[cfg(windows)]
                {
                    let executable = std::path::PathBuf::from(
                        std::env::var_os("WINDIR").context("Windows directory unavailable")?,
                    )
                    .join("explorer.exe");
                    std::process::Command::new(executable).arg(&path).spawn()?;
                }
                #[cfg(target_os = "macos")]
                {
                    std::process::Command::new("/usr/bin/open")
                        .arg("--")
                        .arg(&path)
                        .spawn()?;
                }
                #[cfg(not(any(windows, target_os = "macos")))]
                {
                    return Ok(failure(args, "unsupported", "此平台不支持打开目录"));
                }
                #[cfg(any(windows, target_os = "macos"))]
                return Ok(success(
                    json!({"path":path,"inputState":"unchanged"}),
                    "os_applied",
                    "unverified",
                ));
            }
            _ => {}
        }
        let allowed = [
            "windows_list",
            "window_focus",
            "ui_tree",
            "ui_action",
            "clipboard_read",
            "clipboard_write",
            "input_key",
            "input_pointer",
            "input_paste",
        ];
        if !allowed.contains(&action) {
            return Ok(failure(args, "unsupported", "此操作未受支持"));
        }
        let _serial = if mutates(action) {
            Some(self.operations.serial.lock().await)
        } else {
            None
        };
        let _input = if needs_lease(action) {
            Some(self.input_gate.lock().await)
        } else {
            None
        };
        if !self.active(session) || self.operations.revoked.lock().unwrap().contains(actor) {
            return Ok(failure(args, "permission_denied", "授权或会话已失效"));
        }
        let mut native_args = args.clone();
        if needs_lease(action) {
            let lease = match self.checked_lease(session, actor, args) {
                Ok(l) => l,
                Err(_) => return Ok(failure(args, "control_busy", "租约已失效或控制权已转移")),
            };
            if self
                .manual_recovery_required
                .load(std::sync::atomic::Ordering::Acquire)
                || self
                    .store
                    .get::<bool>("operation:input_uncertain")?
                    .unwrap_or(false)
            {
                return Ok(failure(args, "input_state_unknown", "输入状态尚未确认"));
            }
            native_args["deadlineMs"] = json!(lease.expires);
            if let Some(epoch) = lease.native_epoch {
                native_args["_nativeEpoch"] = json!(epoch);
            }
            if let Some(revision) = lease.physical {
                native_args["expectedPhysicalInputRevision"] = json!(revision);
            }
        }
        if action == "input_pointer" {
            self.refresh_displays_locked(session, None).await?;
        }
        if action == "input_pointer" {
            if let Err(e) = self.map_pointer(session, &mut native_args) {
                return Ok(failure(args, "stale_frame", &e.to_string()));
            }
        }
        // Durable marker precedes any input. A process crash leaves it set.
        if needs_lease(action) {
            let lease = self.operations.lease.lock().unwrap();
            if !lease.as_ref().is_some_and(|l| {
                args["controlLeaseId"] == l.id && l.actor == actor && l.until > Instant::now()
            }) {
                return Ok(failure(args, "control_busy", "控制权在原生调度前已撤销"));
            }
            self.store.put("operation:input_uncertain", &true)?;
        }
        let backend = self.backend.clone();
        let op = action.to_owned();
        let result = blocking(move || backend.operation(&op, &native_args)).await;
        let result = match result {
            Ok(v) => v,
            Err(_) => {
                let mut v = failure(args, "result_unknown", "原生操作未返回可验证结果");
                v["status"] = json!("unknown");
                v["retryPolicy"] = json!("query_first");
                v
            }
        };
        if needs_lease(action)
            && matches!(
                result["result"]["inputState"].as_str(),
                Some("released" | "unchanged")
            )
        {
            let lease = self.operations.lease.lock().unwrap();
            if lease
                .as_ref()
                .is_some_and(|l| args["controlLeaseId"] == l.id && l.actor == actor)
                && !self
                    .manual_recovery_required
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                self.store.put("operation:input_uncertain", &false)?;
            }
        }
        Ok(result)
    }
    async fn operation_capture(&self, session: &Session, args: &Value) -> Result<Value> {
        self.refresh_displays(session).await?;
        let (display, layout) = {
            let data = session.data.lock().unwrap();
            let display = data
                .displays
                .iter()
                .find(|d| args["displayId"] == d.id)
                .cloned()
                .context("displayId not found")?;
            (display, data.revision)
        };
        let backend = self.backend.clone();
        let before = blocking(move || backend.operation("window_state", &json!({})))
            .await
            .ok()
            .map(|v| v["result"]["foregroundWindow"].clone())
            .unwrap_or(Value::Null);
        // Discard any frame started before the window observation. The shared
        // capture lock also waits out an older in-flight capture before removal.
        self.captures.lock().await.remove(&display.id);
        let (frame, captured, captured_instant) = self.capture_snapshot(display.clone()).await?;
        let backend = self.backend.clone();
        let after = blocking(move || backend.operation("window_state", &json!({})))
            .await
            .ok()
            .map(|v| v["result"]["foregroundWindow"].clone())
            .unwrap_or(Value::Null);
        let window = if before.is_object() && after.is_object() {
            if ["windowId", "focusVersion", "bounds"]
                .iter()
                .any(|key| before[key] != after[key])
            {
                return Ok(failure(
                    args,
                    "stale_frame",
                    "截图期间目标窗口发生变化，请重新取图",
                ));
            }
            after
        } else {
            Value::Null
        };
        if session.selected()?.1 != layout {
            return Ok(failure(args, "stale_frame", "采集期间布局改变"));
        }
        #[allow(unused_mut)]
        let mut bytes = frame.jpeg.clone();
        #[allow(unused_mut)]
        let mut width = frame.width;
        #[allow(unused_mut)]
        let mut height = frame.height;
        #[allow(unused_mut)]
        let mut crop_x = 0.0;
        #[allow(unused_mut)]
        let mut crop_y = 0.0;
        #[allow(unused_mut)]
        let mut crop_width = display.width as f64;
        #[allow(unused_mut)]
        let mut crop_height = display.height as f64;
        #[cfg(feature = "desktop")]
        if args.get("region").is_some()
            || args.get("maxWidth").is_some()
            || args.get("maxHeight").is_some()
        {
            let mut image = image::load_from_memory(&bytes)?;
            if let Some(region) = args.get("region") {
                let x = region["x"].as_u64().context("invalid crop x")?;
                let y = region["y"].as_u64().context("invalid crop y")?;
                let w = region["width"].as_u64().context("invalid crop width")?;
                let h = region["height"].as_u64().context("invalid crop height")?;
                ensure!(
                    w > 0
                        && h > 0
                        && x.checked_add(w).is_some_and(|r| r <= display.width as u64)
                        && y.checked_add(h).is_some_and(|r| r <= display.height as u64),
                    "crop outside physical display"
                );
                let left = (x * frame.width as u64 / display.width as u64) as u32;
                let top = (y * frame.height as u64 / display.height as u64) as u32;
                let right = ((x + w) * frame.width as u64)
                    .div_ceil(display.width as u64)
                    .min(frame.width as u64) as u32;
                let bottom = ((y + h) * frame.height as u64)
                    .div_ceil(display.height as u64)
                    .min(frame.height as u64) as u32;
                image = image.crop_imm(left, top, right - left, bottom - top);
                crop_x = left as f64 * display.width as f64 / frame.width as f64;
                crop_y = top as f64 * display.height as f64 / frame.height as f64;
                crop_width = (right - left) as f64 * display.width as f64 / frame.width as f64;
                crop_height = (bottom - top) as f64 * display.height as f64 / frame.height as f64;
            }
            let max_width = args["maxWidth"].as_u64().unwrap_or(1920).clamp(1, 1920) as u32;
            let max_height = args["maxHeight"].as_u64().unwrap_or(1080).clamp(1, 1080) as u32;
            if image.width() > max_width || image.height() > max_height {
                image = image.resize(max_width, max_height, image::imageops::FilterType::Triangle);
            }
            width = image.width();
            height = image.height();
            bytes.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 80)
                .encode_image(&image.to_rgb8())?;
        }
        #[cfg(not(feature = "desktop"))]
        if args.get("region").is_some()
            || args.get("maxWidth").is_some()
            || args.get("maxHeight").is_some()
        {
            return Ok(failure(args, "unsupported", "此构建没有图像转换功能"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mapping = FrameMapping {
            session: session.id.clone(),
            generation: session.generation.clone(),
            display: display.clone(),
            layout,
            width,
            height,
            captured,
            captured_instant,
            origin_x: display.x as f64 + crop_x,
            origin_y: display.y as f64 + crop_y,
            span_width: crop_width,
            span_height: crop_height,
            window: window.clone(),
        };
        let mut frames = self.operations.frames.lock().unwrap();
        frames.retain(|_, f| f.captured_instant.elapsed() < Duration::from_secs(10));
        if frames.len() >= 64 {
            frames.clear();
        }
        frames.insert(id.clone(), mapping);
        Ok(success(
            json!({"frameId":id,"capturedAt":captured,"window":window,"displayId":display.id,"width":width,"height":height,"screenOrigin":{"x":display.x,"y":display.y},"physicalSize":{"width":display.width,"height":display.height},"scaleFactor":display.scale_factor,"dpi":96.0*display.scale_factor,"crop":{"x":crop_x,"y":crop_y,"width":crop_width,"height":crop_height},"transform":{"scaleX":crop_width/width as f64,"scaleY":crop_height/height as f64,"offsetX":display.x as f64+crop_x,"offsetY":display.y as f64+crop_y,"pixelConvention":"pixel centers; floor and clamp to display edge"},"layoutVersion":layout,"freshnessMs":2000,"image":{"data":STANDARD.encode(bytes),"mimeType":"image/jpeg"}}),
            "postcondition_verified",
            "verified",
        ))
    }

    fn map_pointer(&self, session: &Session, args: &mut Value) -> Result<()> {
        let frames = self.operations.frames.lock().unwrap();
        let map = frames
            .get(args["frameId"].as_str().context("frameId required")?)
            .context("unknown frame")?;
        let (display, layout) = {
            let data = session.data.lock().unwrap();
            let display = data
                .displays
                .iter()
                .find(|d| d.id == map.display.id)
                .cloned()
                .context("display removed")?;
            (display, data.revision)
        };
        ensure!(
            map.session == session.id
                && map.generation == session.generation
                && map.display == display
                && map.layout == layout
                && args["layoutVersion"] == layout
                && args["displayId"] == display.id
                && map.captured_instant.elapsed() <= Duration::from_secs(2),
            "截图或布局已失效，请重新观察"
        );
        ensure!(
            map.window["windowId"].is_string()
                && map.window["windowId"] == args["expectedWindowId"]
                && map.window["focusVersion"] == args["expectedFocusVersion"],
            "截图所关联窗口或焦点前置条件不匹配"
        );
        ensure!(map.window["bounds"].is_object(), "窗口几何信息不可用");
        args["expectedWindowBounds"] = map.window["bounds"].clone();
        let point = |v: &mut Value| -> Result<()> {
            let x = v["x"].as_f64().context("x required")?;
            let y = v["y"].as_f64().context("y required")?;
            ensure!(
                x.is_finite()
                    && y.is_finite()
                    && x >= 0.0
                    && y >= 0.0
                    && x < map.width as f64
                    && y < map.height as f64,
                "point outside image"
            );
            v["x"] = json!(
                ((map.origin_x + (x + 0.5) * map.span_width / map.width as f64).floor() as i64)
                    .clamp(
                        display.x as i64,
                        display.x as i64 + display.width as i64 - 1
                    )
            );
            v["y"] = json!(
                ((map.origin_y + (y + 0.5) * map.span_height / map.height as f64).floor() as i64)
                    .clamp(
                        display.y as i64,
                        display.y as i64 + display.height as i64 - 1
                    )
            );
            Ok(())
        };
        if args["action"] == "drag" {
            point(&mut args["from"])?;
            point(&mut args["to"])?;
            if let Some(path) = args.get_mut("path").and_then(Value::as_array_mut) {
                for p in path {
                    point(p)?;
                }
            }
        } else {
            point(args)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_recovery_depends_on_action_not_presence_of_request_id() {
        let args = json!({"sessionId":"s","sessionGeneration":"g","requestId":"existing"});
        let read = transport_failure(
            "operation_get",
            &args,
            "actor",
            TransportFailure::new("invalid_receipt"),
        );
        assert_eq!(read["status"], "failed");
        assert_eq!(read["retryPolicy"], "new_observation_required");
        assert_eq!(read["requestId"], "existing");
        assert!(read["operationId"].is_null());
        let args = json!({"sessionId":"s","sessionGeneration":"g"});
        for action in ["client_revoke", "future_action"] {
            let write = transport_failure(
                action,
                &args,
                "actor",
                TransportFailure::new("request_timeout"),
            );
            assert_eq!(write["status"], "unknown");
            assert_eq!(write["error"]["code"], "result_unknown");
            assert_eq!(write["retryPolicy"], "manual_action");
            assert!(write["operationId"].is_null());
        }
    }
    #[tokio::test]
    async fn tls_connect_timeout_is_classified_without_exposing_the_request_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // Accept TCP but never answer the TLS handshake.
        let stalled = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let error = reqwest::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_millis(100))
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
            .post(format!("https://{address}/private-secret-path"))
            .bearer_auth("never-expose-test-token")
            .send()
            .await
            .unwrap_err();
        stalled.abort();
        let classified = TransportFailure::request(error);
        assert_eq!(classified.kind, "connect_timeout");
        let result = transport_failure("session_state", &json!({}), "actor", classified);
        let serialized = result.to_string();
        assert!(!serialized.contains(&address.to_string()));
        assert!(!serialized.contains("private-secret-path"));
        assert!(!serialized.contains("never-expose-test-token"));
    }
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn delayed_revocation_cannot_cancel_a_replacement_lease_in_the_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path()).unwrap());
        let identity = Arc::new(Identity::load_or_create(dir.path()).unwrap());
        let manager = RemoteManager::new(identity, store.clone());
        *manager.operations.lease.lock().unwrap() = Some(Lease {
            id: "replacement".into(),
            session: "same-session".into(),
            actor: "new-client".into(),
            expires: now_ms() + 10000,
            physical: None,
            native_epoch: None,
            until: Instant::now() + Duration::from_secs(10),
        });
        assert!(manager
            .revoke_automation_matching(
                Some("same-session"),
                Some("expired-lease"),
                None,
                "lease_expired"
            )
            .is_none());
        assert!(manager
            .revoke_automation_matching(None, None, Some("old-client"), "client_revoked")
            .is_none());
        assert_eq!(
            manager
                .operations
                .lease
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .id,
            "replacement"
        );
        assert_eq!(
            store.get::<bool>("operation:input_uncertain").unwrap(),
            None
        );
    }
    #[test]
    fn persistent_dedup_survives_restart_without_replaying_or_persisting_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path()).unwrap());
        let ledger = OperationLedger::new(store.clone());
        let args = json!({"sessionId":"s","sessionGeneration":"g","requestId":"one","text":"private secret 中文"});
        let Admission::New(record) = ledger.begin("a", "input_paste", &args).unwrap() else {
            panic!()
        };
        assert!(matches!(
            ledger.begin("a", "input_paste", &args).unwrap(),
            Admission::Existing(_)
        ));
        let mut conflict = args.clone();
        conflict["text"] = json!("changed");
        let Admission::Existing(v) = ledger.begin("a", "input_paste", &conflict).unwrap() else {
            panic!()
        };
        assert_eq!(v["error"]["code"], "request_conflict");
        drop(ledger);
        let ledger = OperationLedger::new(store.clone());
        let Admission::Existing(v) = ledger.begin("a", "input_paste", &args).unwrap() else {
            panic!()
        };
        assert_eq!(v["status"], "unknown");
        assert_eq!(v["operationId"], record["operationId"]);
        let persisted =
            serde_json::to_string(&store.list::<Value>("operation:v1:").unwrap()).unwrap();
        assert!(!persisted.contains("private secret"));
    }
    #[test]
    fn actor_and_session_scope_prevent_result_leak() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = OperationLedger::new(Arc::new(Store::new(dir.path()).unwrap()));
        let args = json!({"sessionId":"s","requestId":"one"});
        let Admission::New(v) = ledger.begin("a", "clipboard_write", &args).unwrap() else {
            panic!()
        };
        ledger
            .complete(
                "a",
                &args,
                v,
                success(json!({"text":"secret"}), "os_applied", "unverified"),
            )
            .unwrap();
        assert_eq!(
            ledger.get("b", &args).unwrap()["error"]["code"],
            "invalid_argument"
        );
        assert_eq!(
            ledger
                .get("a", &json!({"sessionId":"other","requestId":"one"}))
                .unwrap()["error"]["code"],
            "invalid_argument"
        );
        assert_eq!(ledger.get("a", &args).unwrap()["result"]["text"], "secret");
        assert!(!ledger.events("s", 0, 10).to_string().contains("secret"));
    }
}
