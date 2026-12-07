use filemaster::{files, model::*, service::Service};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

// macOS process creation can temporarily inherit a flock even on FD_CLOEXEC
// descriptors, until the child execs. A std-only OpenOptions/flock/Command
// reproducer also hits this when another thread closes then immediately reopens
// its lock. Keep child spawning outside these release assertions; do not relax
// the production lock lifetime or the immediate-reopen checks.
static PROCESS_SPAWN_GATE: Mutex<()> = Mutex::new(());

fn persisted_rows(root: &Path) -> Vec<Vec<String>> {
    let connection = Connection::open_with_flags(
        root.join("filemaster.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    [
        "SELECT key || ':' || value FROM kv ORDER BY key",
        "SELECT key || ':' || value FROM task_static ORDER BY key",
        "SELECT id || ':' || updated_at || ':' || COALESCE(finished_at, 'null') || ':' || hidden FROM task_history ORDER BY id",
    ]
    .into_iter()
    .map(|sql| {
        connection
            .prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    })
    .collect()
}

fn assert_in_use(root: &Path) {
    let error = Service::new(root)
        .err()
        .expect("another service must not open an in-use data directory");
    assert!(format!("{error:#}").contains("已在运行"), "{error:#}");
}

#[test]
fn duplicate_service_is_rejected_before_any_persisted_state_changes() {
    let root = tempfile::tempdir().unwrap();
    let service = Service::new(root.path()).unwrap();
    let source = root.path().join("source.txt");
    fs::write(&source, b"active transfer").unwrap();
    for state in [
        TransferState::Queued,
        TransferState::Preparing,
        TransferState::Transferring,
        TransferState::Waiting,
        TransferState::Verifying,
    ] {
        let selection = files::prepare(vec![source.to_string_lossy().into_owned()]).unwrap();
        service
            .store
            .put_task(&TransferRecord {
                id: selection.manifest.id.clone(),
                direction: Direction::Send,
                state,
                manifest: selection.manifest,
                peer: PeerEndpoint {
                    address: "127.0.0.1:39872".into(),
                    device_id: "a".repeat(64),
                    fingerprint: "a".repeat(64),
                    device_name: "peer".into(),
                },
                source_paths: selection.source_paths,
                target_dir: None,
                options: Default::default(),
                target_paths: Default::default(),
                remote_receipt: None,
                remote_partial_directory: None,
                completed_chunks: vec![],
                published_files: vec![],
                completed_bytes: 0,
                created_at: 1,
                error: None,
            })
            .unwrap();
    }
    let before = persisted_rows(root.path());
    let identity = fs::read(root.path().join("identity.json")).unwrap();
    assert_in_use(root.path());
    assert_eq!(persisted_rows(root.path()), before);
    assert_eq!(
        fs::read(root.path().join("identity.json")).unwrap(),
        identity
    );
}

#[test]
fn store_and_component_owners_keep_the_lock_after_service_is_dropped() {
    let _process_gate = PROCESS_SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let service = Service::new(root.path()).unwrap();
    let identity = service.identity.info();
    let store = service.store.clone();
    let network = service.network.clone();
    drop(service);
    assert_in_use(root.path());
    drop(store);
    assert_in_use(root.path());
    drop(network);
    let restarted = Service::new(root.path()).unwrap();
    assert_eq!(restarted.identity.info(), identity);
    drop(restarted);
    // Removing a lock file on exit would let a waiter lock the obsolete inode.
    assert!(root.path().join("instance.lock").is_file());
}

#[test]
fn separate_data_directories_can_run_together() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let a = Service::new(first.path()).unwrap();
    let b = Service::new(second.path()).unwrap();
    assert_ne!(a.identity.info().device_id, b.identity.info().device_id);
    assert_in_use(first.path());
    assert_in_use(second.path());
}

#[cfg(unix)]
#[test]
fn symlink_alias_uses_the_same_data_directory_lock() {
    let _process_gate = PROCESS_SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("real");
    let alias = parent.path().join("alias");
    let service = Service::new(&root).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert_in_use(&alias);
    drop(service);
    assert!(Service::new(&alias).is_ok());
}

// Re-enter this test in a child process so this checks actual OS locking, not
// just an in-process registry. It is a no-op during the normal parent test run.
#[test]
fn instance_lock_child() {
    let Some(root) = std::env::var_os("FILEMASTER_INSTANCE_TEST_ROOT") else {
        return;
    };
    let root = Path::new(&root);
    if std::env::var_os("FILEMASTER_INSTANCE_EXPECT_BLOCKED").is_some() {
        assert_in_use(root);
    } else {
        let service = Service::new(root).unwrap();
        fs::write(root.join("child-ready"), b"locked").unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        drop(service);
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn child_command(root: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "instance_lock_child", "--nocapture"])
        .env("FILEMASTER_INSTANCE_TEST_ROOT", root);
    command
}

#[test]
fn operating_system_lock_excludes_other_processes_and_releases_after_exit() {
    let _process_gate = PROCESS_SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let service = Service::new(root.path()).unwrap();
    let output = child_command(root.path())
        .env("FILEMASTER_INSTANCE_EXPECT_BLOCKED", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    drop(service);

    let mut child = ChildGuard(
        child_command(root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.path().join("child-ready").exists() {
        assert!(child.0.try_wait().unwrap().is_none(), "child exited early");
        assert!(Instant::now() < deadline, "child did not acquire the lock");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_in_use(root.path());
    child.0.stdin.take().unwrap().write_all(b"q").unwrap();
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "child did not release the lock");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.0.wait().unwrap().success());
    assert!(Service::new(root.path()).is_ok());
}
