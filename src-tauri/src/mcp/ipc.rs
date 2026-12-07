//! Authenticated, bounded local IPC. No network listener and no automatic grants.
use anyhow::{ensure, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{RwLock, Semaphore},
    task::JoinHandle,
};

pub type DispatchFuture = Pin<Box<dyn Future<Output = Result<Value>> + Send>>;
pub type Dispatcher = Arc<dyn Fn(String, Value, ClientGrant) -> DispatchFuture + Send + Sync>;
const MAX_REQUEST: usize = 256 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientGrant {
    pub client_id: String,
    pub label: String,
    pub session_ids: Vec<String>,
    pub tool_names: Vec<String>,
    #[serde(default)]
    pub local_roots: Vec<String>,
    #[serde(default)]
    pub remote_roots: Vec<String>,
    /// Existing transfers explicitly selected in the desktop grant. Empty means no inheritance.
    #[serde(default)]
    pub transfer_ids: Vec<String>,
    pub expires_at_ms: u64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientConfig {
    pub endpoint: String,
    pub client_id: String,
    pub token: String,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantedClient {
    pub grant: ClientGrant,
    pub config_path: PathBuf,
}
struct StoredGrant {
    grant: ClientGrant,
    token_hash: [u8; 32],
}
type Grants = Arc<RwLock<HashMap<String, StoredGrant>>>;
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireRequest {
    client_id: String,
    token: String,
    tool: String,
    args: Value,
}

pub struct IpcServer;
pub struct ServerHandle {
    endpoint: String,
    runtime_dir: PathBuf,
    grants: Grants,
    task: JoinHandle<()>,
    #[cfg(unix)]
    _socket_files: UnixSocketFiles,
}
impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl ServerHandle {
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
    /// Only call from an explicit desktop authorization action. IPC has no grant method.
    pub async fn grant(&self, mut grant: ClientGrant) -> Result<GrantedClient> {
        ensure!(
            !grant.label.trim().is_empty() && grant.label.len() <= 128,
            "invalid client label"
        );
        ensure!(
            !grant.session_ids.is_empty() && grant.session_ids.len() <= 100,
            "explicit sessions are required"
        );
        ensure!(
            !grant.tool_names.is_empty()
                && grant
                    .tool_names
                    .iter()
                    .all(|n| super::schema::TOOL_NAMES.contains(&n.as_str())),
            "explicit known tools are required"
        );
        ensure!(
            grant
                .session_ids
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 4096 && s != "*"),
            "invalid session scope"
        );
        ensure!(
            grant.transfer_ids.len() <= 1000
                && grant
                    .transfer_ids
                    .iter()
                    .all(|id| uuid::Uuid::parse_str(id).is_ok()),
            "inherited transfer scope must contain at most 1000 valid UUIDs"
        );
        ensure!(
            grant.expires_at_ms > now_ms() && grant.expires_at_ms <= now_ms() + 24 * 3600 * 1000,
            "grant must expire within 24 hours"
        );
        // Resolve source authority now; actual transfer opening rechecks identity and links.
        for root in &mut grant.local_roots {
            let path = Path::new(root);
            ensure!(path.is_absolute(), "source roots must be absolute");
            let md = std::fs::symlink_metadata(path)?;
            ensure!(
                md.is_dir() && !md.file_type().is_symlink(),
                "source roots must be real directories"
            );
            *root = std::fs::canonicalize(path)?.to_string_lossy().into_owned();
        }
        ensure!(grant.remote_roots.len() <= 100, "too many remote roots");
        grant.client_id = uuid::Uuid::new_v4().to_string();
        let mut token = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut token);
        let token = hex::encode(token);
        let config = ClientConfig {
            endpoint: self.endpoint.clone(),
            client_id: grant.client_id.clone(),
            token: token.clone(),
        };
        let config_path = self
            .runtime_dir
            .join(format!("client-{}.json", grant.client_id));
        private_write_new(&config_path, &serde_json::to_vec_pretty(&config)?)?;
        self.grants.write().await.insert(
            grant.client_id.clone(),
            StoredGrant {
                grant: grant.clone(),
                token_hash: Sha256::digest(token.as_bytes()).into(),
            },
        );
        Ok(GrantedClient { grant, config_path })
    }
    pub async fn revoke(&self, client_id: &str) -> bool {
        self.grants.write().await.remove(client_id).is_some()
    }
    pub async fn list_grants(&self) -> Vec<ClientGrant> {
        self.grants
            .read()
            .await
            .values()
            .filter(|g| g.grant.expires_at_ms > now_ms())
            .map(|g| g.grant.clone())
            .collect()
    }
    pub async fn is_authorized(&self, client_id: &str) -> bool {
        self.grants
            .read()
            .await
            .get(client_id)
            .is_some_and(|g| g.grant.expires_at_ms > now_ms())
    }
}

impl IpcServer {
    pub async fn start(
        runtime_dir: impl AsRef<Path>,
        dispatcher: Dispatcher,
    ) -> Result<ServerHandle> {
        let runtime_dir = runtime_dir.as_ref().to_owned();
        ensure!(runtime_dir.is_absolute(), "IPC directory must be absolute");
        private_directory(&runtime_dir)?;
        let grants: Grants = Arc::new(RwLock::new(HashMap::new()));
        #[cfg(unix)]
        let (endpoint, task, socket_files) =
            start_listener(&runtime_dir, grants.clone(), dispatcher).await?;
        #[cfg(windows)]
        let (endpoint, task) = start_listener(&runtime_dir, grants.clone(), dispatcher).await?;
        Ok(ServerHandle {
            endpoint,
            runtime_dir,
            grants,
            task,
            #[cfg(unix)]
            _socket_files: socket_files,
        })
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub fn failure(args: &Value, code: &str, message: &str, retry: &str) -> Value {
    json!({"operationId":null,"requestId":args.get("requestId"),"sessionId":args.get("sessionId"),"sessionGeneration":args.get("sessionGeneration"),
        "status":"failed","completedStage":null,"verification":"unavailable","stateRevision":0,"observedAt":now_ms(),"result":null,
        "error":{"code":code,"message":message,"recovery":"Recheck authorization or query the existing operation before submitting a new action."},"retryPolicy":retry})
}

async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    grants: Grants,
    dispatch: Dispatcher,
) -> Result<()> {
    let data = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut stream, MAX_REQUEST))
        .await??;
    let request: WireRequest = serde_json::from_slice(&data).context("invalid IPC message")?;
    let authorized = {
        let all = grants.read().await;
        all.get(&request.client_id)
            .filter(|g| {
                let hash: [u8; 32] = Sha256::digest(request.token.as_bytes()).into();
                let equal = hash
                    .iter()
                    .zip(g.token_hash)
                    .fold(0u8, |a, (x, y)| a | (x ^ y))
                    == 0;
                equal && g.grant.expires_at_ms > now_ms()
            })
            .map(|g| g.grant.clone())
    };
    let response = if let Some(grant) = authorized {
        if !grant.tool_names.contains(&request.tool)
            || (request.tool != "filemaster_sessions_list"
                && !request.args["sessionId"]
                    .as_str()
                    .is_some_and(|s| grant.session_ids.iter().any(|x| x == s)))
        {
            failure(
                &request.args,
                "permission_denied",
                "This tool or session is outside this client's explicit grant.",
                "manual_action",
            )
        } else if let Err(message) = super::schema::validate(&request.tool, &request.args) {
            failure(
                &request.args,
                "invalid_argument",
                &message,
                "new_observation_required",
            )
        } else {
            // Dispatcher owns bounded execution/operation IDs. Do not cancel it on socket loss:
            // a disconnected client must query, never assume the operation did not execute.
            match dispatch(request.tool, request.args.clone(), grant).await {
                Ok(v) => v,
                Err(_) => {
                    let mut result=failure(&request.args,"result_unknown","The dispatcher did not provide an operation result; inspect the session and query by requestId.","query_first");
                    result["status"] = json!("unknown");
                    result
                }
            }
        }
    } else {
        failure(
            &request.args,
            "permission_denied",
            "Client grant is absent, expired or revoked.",
            "manual_action",
        )
    };
    let data = serde_json::to_vec(&response)?;
    tokio::time::timeout(
        Duration::from_secs(10),
        write_frame(&mut stream, &data, MAX_RESPONSE),
    )
    .await??;
    Ok(())
}
async fn read_frame<S: AsyncRead + Unpin>(s: &mut S, max: usize) -> Result<Vec<u8>> {
    let n = s.read_u32().await? as usize;
    ensure!(n > 0 && n <= max, "IPC frame exceeds limit");
    let mut b = vec![0; n];
    s.read_exact(&mut b).await?;
    Ok(b)
}
async fn write_frame<S: AsyncWrite + Unpin>(s: &mut S, data: &[u8], max: usize) -> Result<()> {
    ensure!(data.len() <= max, "IPC response exceeds limit");
    s.write_u32(data.len() as u32).await?;
    s.write_all(data).await?;
    s.flush().await?;
    Ok(())
}

pub fn read_config(path: &Path) -> Result<ClientConfig> {
    let bytes = private_read(path, 16_384)?;
    let c: ClientConfig = serde_json::from_slice(&bytes)?;
    ensure!(
        c.token.len() == 64
            && c.token.bytes().all(|b| b.is_ascii_hexdigit())
            && !c.client_id.is_empty(),
        "invalid client config"
    );
    Ok(c)
}
pub async fn call(config: &ClientConfig, tool: &str, args: Value) -> Result<Value> {
    let request = WireRequest {
        client_id: config.client_id.clone(),
        token: config.token.clone(),
        tool: tool.to_owned(),
        args,
    };
    let data = serde_json::to_vec(&request)?;
    let mut stream = connect(&config.endpoint).await?;
    write_frame(&mut stream, &data, MAX_REQUEST).await?;
    // Core timeout is <=30s; leave room for a queryable unknown receipt and IPC framing.
    let data = tokio::time::timeout(
        Duration::from_secs(40),
        read_frame(&mut stream, MAX_RESPONSE),
    )
    .await??;
    Ok(serde_json::from_slice(&data)?)
}

#[cfg(unix)]
fn private_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    // Reject ancestor links before creating anything under them.
    private_parent(path)?;
    if !path.exists() {
        let mut d = std::fs::DirBuilder::new();
        d.mode(0o700);
        d.create(path)?;
    }
    let m = std::fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && !m.file_type().is_symlink(),
        "IPC directory cannot be a link"
    );
    verify_private(path, &m)?;
    ensure!(
        m.permissions().mode() & 0o777 == 0o700,
        "IPC directory must have mode 0700"
    );
    Ok(())
}
#[cfg(unix)]
fn verify_private(_path: &Path, m: &std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.permissions().mode() & 0o077 == 0,
        "IPC/config owner or permissions are unsafe"
    );
    Ok(())
}
#[cfg(unix)]
fn private_parent(path: &Path) -> Result<(std::os::fd::OwnedFd, std::ffi::CString)> {
    use std::{
        os::{fd::FromRawFd, unix::ffi::OsStrExt},
        path::Component,
    };
    ensure!(path.is_absolute(), "private file path must be absolute");
    let parent = path.parent().context("private file has no parent")?;
    let name = std::ffi::CString::new(
        path.file_name()
            .context("private file has no name")?
            .as_bytes(),
    )?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = unsafe { libc::open(c"/".as_ptr(), flags) };
    ensure!(fd >= 0, "cannot open filesystem root for private file");
    let mut dir = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    for component in parent.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                use std::os::fd::AsRawFd;
                let part = std::ffi::CString::new(part.as_bytes())?;
                let fd = unsafe { libc::openat(dir.as_raw_fd(), part.as_ptr(), flags) };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error())
                        .context("private file parent is unavailable or a symbolic link");
                }
                dir = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
            }
            _ => anyhow::bail!("private file path cannot contain parent traversal"),
        }
    }
    Ok((dir, name))
}
#[cfg(unix)]
pub(crate) fn private_write_new(path: &Path, data: &[u8]) -> Result<()> {
    use std::{
        io::Write,
        os::fd::{AsRawFd, FromRawFd},
    };
    let (parent, name) = private_parent(path)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("cannot create private file");
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}
#[cfg(unix)]
pub(crate) fn private_read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    use std::{
        io::Read,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::PermissionsExt,
        },
    };
    let (parent, name) = private_parent(path)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("cannot open private file");
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "private file must be a bounded regular file"
    );
    verify_private(path, &meta)?;
    ensure!(
        meta.permissions().mode() & 0o777 == 0o600,
        "private file must have mode 0600"
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "private file exceeds limit");
    Ok(bytes)
}
#[cfg(unix)]
struct OwnedUnixEntry {
    parent: std::os::fd::OwnedFd,
    name: std::ffi::CString,
    identity: libc::stat,
}
#[cfg(unix)]
impl OwnedUnixEntry {
    /// Only call after this instance has successfully created the entry.
    fn new(path: &Path, kind: libc::mode_t) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let (parent, name) = private_parent(path)?;
        let mut identity = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                identity.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot inspect created IPC entry");
        }
        let identity = unsafe { identity.assume_init() };
        ensure!(
            identity.st_mode & libc::S_IFMT == kind
                && identity.st_uid == unsafe { libc::geteuid() },
            "created IPC entry was replaced"
        );
        Ok(Self {
            parent,
            name,
            identity,
        })
    }
    fn set_private_socket_mode(&self) -> Result<()> {
        use std::os::fd::AsRawFd;
        let result = unsafe {
            libc::fchmodat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                0o600,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error()).context("cannot protect IPC socket");
        }
        Ok(())
    }
}
#[cfg(unix)]
impl Drop for OwnedUnixEntry {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let mut current = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                current.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return;
        }
        let current = unsafe { current.assume_init() };
        // Never follow links, delete a replacement, recurse, or unlink via changed ancestors.
        if current.st_dev == self.identity.st_dev
            && current.st_ino == self.identity.st_ino
            && current.st_mode & libc::S_IFMT == self.identity.st_mode & libc::S_IFMT
            && current.st_uid == self.identity.st_uid
        {
            let flags = if current.st_mode & libc::S_IFMT == libc::S_IFDIR {
                libc::AT_REMOVEDIR
            } else {
                0
            };
            unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), flags) };
        }
    }
}
#[cfg(unix)]
struct UnixSocketFiles {
    // Fields drop in order: remove our socket before attempting the empty private directory.
    socket: Option<OwnedUnixEntry>,
    _directory: Option<OwnedUnixEntry>,
}
#[cfg(unix)]
fn socket_path_fits(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // Reserve the trailing NUL; macOS has 104 bytes, Linux normally has 108.
    path.as_os_str().as_bytes().len() < address.sun_path.len()
}
#[cfg(unix)]
fn socket_location(dir: &Path) -> Result<(PathBuf, UnixSocketFiles)> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    // Validate the original runtime chain even when only the configuration will live there.
    private_parent(&dir.join(".mcp-parent-check"))?;
    let path = dir.join(format!(
        "mcp-{}.sock",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    if socket_path_fits(&path) {
        return Ok((
            path,
            UnixSocketFiles {
                socket: None,
                _directory: None,
            },
        ));
    }
    // macOS's per-user TMPDIR can itself be too long. Resolve the system /tmp alias once,
    // then use a new unpredictable 0700 directory, never a shared/reused socket pathname.
    let root =
        std::fs::canonicalize("/tmp").context("cannot resolve system temporary directory")?;
    let meta = std::fs::symlink_metadata(&root)?;
    ensure!(
        meta.is_dir()
            && (meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() })
            && (meta.permissions().mode() & 0o022 == 0 || meta.permissions().mode() & 0o1000 != 0),
        "system temporary directory is unsafe"
    );
    let short_dir = root.join(format!("fm-{}", uuid::Uuid::new_v4().simple()));
    let path = short_dir.join("mcp.sock");
    ensure!(
        socket_path_fits(&path),
        "system temporary socket path is too long"
    );
    private_parent(&short_dir)?;
    std::fs::DirBuilder::new().mode(0o700).create(&short_dir)?;
    let directory = OwnedUnixEntry::new(&short_dir, libc::S_IFDIR)?;
    private_directory(&short_dir)?;
    Ok((
        path,
        UnixSocketFiles {
            socket: None,
            _directory: Some(directory),
        },
    ))
}
#[cfg(unix)]
fn bind_listener(dir: &Path) -> Result<(String, tokio::net::UnixListener, UnixSocketFiles)> {
    let (path, mut files) = socket_location(dir)?;
    let endpoint = path
        .to_str()
        .context("IPC socket path must be UTF-8")?
        .to_owned();
    // bind never unlinks an existing entry; register ownership only after successful creation.
    let listener = tokio::net::UnixListener::bind(&path)?;
    files.socket = Some(OwnedUnixEntry::new(&path, libc::S_IFSOCK)?);
    files.socket.as_ref().unwrap().set_private_socket_mode()?;
    Ok((endpoint, listener, files))
}
#[cfg(unix)]
async fn start_listener(
    dir: &Path,
    grants: Grants,
    dispatch: Dispatcher,
) -> Result<(String, JoinHandle<()>, UnixSocketFiles)> {
    let (endpoint, listener, files) = bind_listener(dir)?;
    let task = tokio::spawn(async move {
        let limit = Arc::new(Semaphore::new(16));
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            if !stream
                .peer_cred()
                .is_ok_and(|c| c.uid() == unsafe { libc::geteuid() })
            {
                continue;
            }
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                continue;
            };
            let grants = grants.clone();
            let dispatch = dispatch.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = handle(stream, grants, dispatch).await;
            });
        }
    });
    Ok((endpoint, task, files))
}
#[cfg(unix)]
async fn connect(endpoint: &str) -> Result<tokio::net::UnixStream> {
    let path = Path::new(endpoint);
    ensure!(path.is_absolute(), "invalid socket path");
    let m = std::fs::symlink_metadata(path)?;
    use std::os::unix::fs::FileTypeExt;
    ensure!(m.file_type().is_socket(), "not an IPC socket");
    verify_private(path, &m)?;
    let stream = tokio::net::UnixStream::connect(path).await?;
    ensure!(
        stream.peer_cred()?.uid() == unsafe { libc::geteuid() },
        "IPC peer user differs"
    );
    Ok(stream)
}

#[cfg(windows)]
#[path = "windows_ipc.rs"]
mod windows;
#[cfg(windows)]
use windows::{connect, private_directory, start_listener};
#[cfg(windows)]
pub(crate) use windows::{private_read, private_write_new};

#[cfg(test)]
mod private_file_tests {
    use super::*;
    #[test]
    fn private_files_are_bounded_and_never_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let path = root.join("key");
        private_write_new(&path, b"secret-test-key").unwrap();
        assert_eq!(private_read(&path, 32).unwrap(), b"secret-test-key");
        assert!(private_read(&path, 3).is_err());
        assert!(private_write_new(&path, b"replace").is_err());
        assert_eq!(private_read(&path, 32).unwrap(), b"secret-test-key");
    }
    #[cfg(unix)]
    #[test]
    fn parents_links_leaf_links_and_fifo_are_rejected() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let directory = root.join("real");
        std::fs::create_dir(&directory).unwrap();
        private_write_new(&directory.join("key"), b"key").unwrap();
        let alias = root.join("alias");
        symlink(&directory, &alias).unwrap();
        assert!(private_read(&alias.join("key"), 32).is_err());
        assert!(private_write_new(&alias.join("new"), b"no").is_err());
        assert!(!directory.join("new").exists());
        let linked = root.join("link");
        symlink(directory.join("key"), &linked).unwrap();
        assert!(private_read(&linked, 32).is_err());
        let fifo = root.join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(private_read(&fifo, 32).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_startup_drops_created_socket_and_private_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(temp.path())
            .unwrap()
            .join("long-runtime-".repeat(12));
        private_directory(&dir).unwrap();
        let mut observed = PathBuf::new();
        let result: Result<()> = (|| {
            let (endpoint, _listener, _files) = bind_listener(&dir)?;
            observed = PathBuf::from(endpoint);
            // Model a later startup step returning an error before a ServerHandle is made.
            anyhow::bail!("later startup step failed");
        })();
        assert!(result.is_err());
        assert!(!observed.as_os_str().is_empty());
        assert!(!observed.exists());
        assert!(!observed.parent().unwrap().exists());
        assert!(dir.is_dir());
    }
}
