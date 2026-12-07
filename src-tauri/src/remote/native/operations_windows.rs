//! Windows evidence-producing operations. This lane never waits for capture.
//! UI Automation providers run in a disposable, non-elevated helper process.
use super::super::platform;
use super::{
    count_helper_stderr, helper_response, key_code, normalized_clipboard_text, normalized_text,
    PasteTimings, MAX_HELPER_OUTPUT,
};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    mem,
    process::{Command, Stdio},
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND, LPARAM, RECT},
    System::RemoteDesktop::ProcessIdToSessionId,
    System::Threading::{
        GetCurrentProcessId, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    },
    UI::{
        HiDpi::{
            AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext,
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
            MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
            GetSystemMetrics, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
            IsWindowVisible, SetForegroundWindow, GUITHREADINFO, MSG, SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        },
    },
};

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowsHookExW(
        kind: i32,
        callback: Option<unsafe extern "system" fn(i32, usize, isize) -> isize>,
        module: *mut std::ffi::c_void,
        thread: u32,
    ) -> *mut std::ffi::c_void;
    fn CallNextHookEx(
        hook: *mut std::ffi::c_void,
        code: i32,
        wparam: usize,
        lparam: isize,
    ) -> isize;
    fn WindowFromPoint(point: windows_sys::Win32::Foundation::POINT) -> HWND;
    fn GetAncestor(hwnd: HWND, flags: u32) -> HWND;
    fn GetClipboardSequenceNumber() -> u32;
    fn CountClipboardFormats() -> i32;
    fn SetWinEventHook(
        eventmin: u32,
        eventmax: u32,
        module: *mut std::ffi::c_void,
        callback: Option<
            unsafe extern "system" fn(*mut std::ffi::c_void, u32, HWND, i32, i32, u32, u32),
        >,
        process: u32,
        thread: u32,
        flags: u32,
    ) -> *mut std::ffi::c_void;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
}
static CANCEL: AtomicU64 = AtomicU64::new(1);
static FOCUS: AtomicU64 = AtomicU64::new(1);
static PHYSICAL: AtomicU64 = AtomicU64::new(1);
static MANUAL_RELEASE: AtomicU64 = AtomicU64::new(0);
static MANUAL_ACK: AtomicU64 = AtomicU64::new(0);
static OP_LOCK: Mutex<()> = Mutex::new(());
static WINDOWS: OnceLock<Mutex<HashMap<usize, (u32, u64, String)>>> = OnceLock::new();
static LAST_FOCUS: Mutex<(usize, usize)> = Mutex::new((0, 0));
struct Held {
    releases: Vec<Release>,
    deadline: u64,
    until: Instant,
    epoch: u64,
    window: usize,
    failed: bool,
}
#[derive(Clone, Copy)]
enum Release {
    Key(u16),
    Button(u32),
}
static HELD: OnceLock<Mutex<Held>> = OnceLock::new();
struct Tree {
    window_id: String,
    session_id: Value,
    session_generation: Value,
    created: Instant,
    nodes: BTreeMap<String, Value>,
}
static TREES: OnceLock<Mutex<HashMap<String, Tree>>> = OnceLock::new();
fn held() -> &'static Mutex<Held> {
    HELD.get_or_init(|| {
        Mutex::new(Held {
            releases: vec![],
            deadline: 0,
            until: Instant::now(),
            epoch: 0,
            window: 0,
            failed: false,
        })
    })
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn fail(code: &str, message: impl Into<String>) -> Value {
    json!({"status":"failed","completedStage":"remote_received","verification":"unavailable","result":{"inputState":"unchanged"},"error":{"code":code,"message":message.into()},"retryPolicy":if code=="unsupported"||code=="permission_denied"{"manual_action"}else{"new_observation_required"}})
}
fn ok(result: Value, verified: bool) -> Value {
    json!({"status":"succeeded","completedStage":if verified{"postcondition_verified"}else{"os_applied"},"verification":if verified{"verified"}else{"unverified"},"result":result,"error":null,"retryPolicy":"safe_same_request"})
}
fn ready() -> Result<()> {
    if !platform::permissions().ready() {
        bail!("permission_denied: desktop is locked, inactive or secure");
    }
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        ) == 0
        {
            bail!("unsupported: cannot establish physical-pixel DPI context");
        }
    }
    Ok(())
}
fn error_value(e: anyhow::Error) -> Value {
    let s = e.to_string();
    if s.starts_with("input_state_unknown:") {
        return json!({"status":"unknown","completedStage":"remote_received","verification":"unavailable","result":{"inputState":"unknown"},"error":{"code":"input_state_unknown","message":s},"retryPolicy":"manual_action"});
    }
    let (code, message) = s.split_once(": ").unwrap_or(("result_unknown", &s));
    let valid = [
        "invalid_argument",
        "focus_changed",
        "permission_denied",
        "unsupported",
        "stale_element",
        "clipboard_changed",
        "clipboard_empty",
        "clipboard_no_text",
        "clipboard_read_failed",
        "control_busy",
        "cancelled",
        "timeout",
        "input_state_unknown",
        "ambiguous_element",
    ];
    fail(
        if valid.contains(&code) {
            code
        } else {
            "result_unknown"
        },
        message,
    )
}

unsafe extern "system" fn win_event(
    _: *mut std::ffi::c_void,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if event == 3 || event == 0x8005 {
        FOCUS.fetch_add(1, Ordering::AcqRel);
    }
    if event == 0x8001 && object == 0 && child == 0 {
        if let Some(registry) = WINDOWS.get() {
            if let Ok(mut map) = registry.lock() {
                map.remove(&(hwnd as usize));
            }
        }
    }
}
#[repr(C)]
struct LowKey {
    vk: u32,
    scan: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
#[repr(C)]
struct LowMouse {
    x: i32,
    y: i32,
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
unsafe extern "system" fn keyboard_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 && lparam != 0 && (*(lparam as *const LowKey)).flags & 0x10 == 0 {
        PHYSICAL.fetch_add(1, Ordering::AcqRel);
        CANCEL.fetch_add(1, Ordering::AcqRel);
    }
    CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
}
unsafe extern "system" fn mouse_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 && lparam != 0 && (*(lparam as *const LowMouse)).flags & 1 == 0 {
        PHYSICAL.fetch_add(1, Ordering::AcqRel);
        CANCEL.fetch_add(1, Ordering::AcqRel);
    }
    CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
}
fn initialize() -> Result<()> {
    static INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::Builder::new()
            .name("filemaster-window-events".into())
            .spawn(move || unsafe {
                let hooks = [
                    SetWindowsHookExW(13, Some(keyboard_hook), GetModuleHandleW(ptr::null()), 0),
                    SetWindowsHookExW(14, Some(mouse_hook), GetModuleHandleW(ptr::null()), 0),
                    SetWinEventHook(3, 3, ptr::null_mut(), Some(win_event), 0, 0, 0),
                    SetWinEventHook(0x8001, 0x8001, ptr::null_mut(), Some(win_event), 0, 0, 0),
                    SetWinEventHook(0x8005, 0x8005, ptr::null_mut(), Some(win_event), 0, 0, 0),
                ];
                if hooks.iter().any(|h| h.is_null()) {
                    let _ = tx.send(false);
                    return;
                }
                let _ = tx.send(true);
                let mut msg: MSG = mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {}
            })
            .map_err(|e| e.to_string())?;
        if !rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false) {
            return Err("window lifecycle event observer unavailable".into());
        }
        thread::Builder::new()
            .name("filemaster-input-watchdog".into())
            .spawn(|| loop {
                thread::sleep(Duration::from_millis(100));
                legacy_watchdog();
                if let Some(trees) = TREES.get() {
                    if let Ok(mut trees) = trees.try_lock() {
                        trees.retain(|_, tree| tree.created.elapsed() < Duration::from_secs(30));
                    }
                }
                let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
                if !h.releases.is_empty()
                    && ((now() >= h.deadline || Instant::now() >= h.until)
                        || CANCEL.load(Ordering::Acquire) != h.epoch
                        || unsafe { GetForegroundWindow() } as usize != h.window)
                {
                    CANCEL.fetch_add(1, Ordering::AcqRel);
                    release_locked(&mut h);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .clone()
    .map_err(|e| anyhow!("unsupported: {e}"))
}
fn process_identity(pid: u32) -> Result<(u64, String)> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            bail!("permission_denied: cannot inspect window process");
        }
        let mut created: FILETIME = mem::zeroed();
        let mut exited = created;
        let mut kernel = created;
        let mut user = created;
        let success =
            GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        let mut name = vec![0u16; 32768];
        let mut len = name.len() as u32;
        let has_name = QueryFullProcessImageNameW(handle, 0, name.as_mut_ptr(), &mut len) != 0;
        CloseHandle(handle);
        if !success {
            bail!("permission_denied: cannot inspect window process lifetime");
        }
        Ok((
            ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64,
            if has_name {
                String::from_utf16_lossy(&name[..len as usize])
            } else {
                String::new()
            },
        ))
    }
}
fn window(hwnd: HWND) -> Result<Value> {
    unsafe {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            bail!("focus_changed: window no longer exists");
        }
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(hwnd, &mut pid);
        let mut ours = 0;
        let mut theirs = 0;
        if tid == 0
            || ProcessIdToSessionId(pid, &mut theirs) == 0
            || ProcessIdToSessionId(GetCurrentProcessId(), &mut ours) == 0
            || ours != theirs
        {
            bail!("permission_denied: inaccessible window session");
        }
        let (started, exe) = process_identity(pid)?;
        let mut title = vec![0u16; 4096];
        let title_len = GetWindowTextW(hwnd, title.as_mut_ptr(), 4096).max(0) as usize;
        let mut class = vec![0u16; 512];
        let class_len = GetClassNameW(hwnd, class.as_mut_ptr(), 512).max(0) as usize;
        let mut rect: RECT = mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            bail!("permission_denied: window rectangle is unavailable");
        }
        let id = {
            let mut map = WINDOWS
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .map_err(|_| anyhow!("window registry poisoned"))?;
            let entry = map
                .entry(hwnd as usize)
                .or_insert_with(|| (pid, started, uuid::Uuid::new_v4().to_string()));
            if entry.0 != pid || entry.1 != started {
                *entry = (pid, started, uuid::Uuid::new_v4().to_string());
            }
            entry.2.clone()
        };
        Ok(
            json!({"windowId":id,"nativeHandle":format!("{}",hwnd as usize),"processId":pid,"processStartedAt":format!("{started}"),"title":String::from_utf16_lossy(&title[..title_len]),"className":String::from_utf16_lossy(&class[..class_len]),"executable":exe,"visible":IsWindowVisible(hwnd)!=0,"bounds":{"x":rect.left,"y":rect.top,"width":rect.right-rect.left,"height":rect.bottom-rect.top},"coordinateSpace":"physical_pixels"}),
        )
    }
}
fn foreground() -> Result<Value> {
    ready()?;
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut view = window(hwnd)?;
        let tid = GetWindowThreadProcessId(hwnd, ptr::null_mut());
        let mut info: GUITHREADINFO = mem::zeroed();
        info.cbSize = mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut info) == 0 {
            bail!("permission_denied: focus is not observable");
        }
        let mut last = LAST_FOCUS
            .lock()
            .map_err(|_| anyhow!("focus state poisoned"))?;
        let actual = (hwnd as usize, info.hwndFocus as usize);
        if *last != actual {
            *last = actual;
            FOCUS.fetch_add(1, Ordering::AcqRel);
        }
        view["focusedHandle"] = json!(format!("{}", info.hwndFocus as usize));
        view["focusVersion"] = json!(FOCUS.load(Ordering::Acquire));
        view["observedAt"] = json!(now());
        Ok(view)
    }
}
fn guard(args: &Value) -> Result<Value> {
    checkpoint(args)?;
    if args
        .get("expectedPhysicalInputRevision")
        .is_some_and(|v| v.as_u64() != Some(PHYSICAL.load(Ordering::Acquire)))
    {
        bail!("control_busy: physical input revoked the control lease");
    }
    let current = foreground()?;
    if current["windowId"] != args["expectedWindowId"]
        || current["focusVersion"] != args["expectedFocusVersion"]
    {
        bail!("focus_changed: foreground window or focus version changed");
    }
    if let Some(expected) = args.get("expectedWindowBounds") {
        if expected != &current["bounds"] {
            bail!("focus_changed: window geometry changed");
        }
    }
    Ok(current)
}
fn lookup(id: &str) -> Result<HWND> {
    let entries = WINDOWS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| anyhow!("window registry poisoned"))?;
    let raw = entries
        .iter()
        .find(|(_, v)| v.2 == id)
        .map(|(h, _)| *h)
        .ok_or_else(|| anyhow!("focus_changed: unknown or expired window identity"))?;
    drop(entries);
    let hwnd = raw as HWND;
    let view = window(hwnd)?;
    if view["windowId"].as_str() != Some(id) {
        bail!("focus_changed: window identity changed");
    }
    Ok(hwnd)
}
unsafe extern "system" fn enum_window(hwnd: HWND, data: LPARAM) -> i32 {
    let list = &mut *(data as *mut Vec<Value>);
    if list.len() >= 256 {
        return 0;
    }
    if IsWindowVisible(hwnd) != 0 {
        if let Ok(w) = window(hwnd) {
            list.push(w);
        }
    }
    1
}

pub(super) fn execute(action: &str, args: &Value) -> Result<Value> {
    let mut request = args.clone();
    let epoch = match super::bound_epoch(action, args, CANCEL.load(Ordering::Acquire)) {
        Ok(epoch) => epoch,
        Err(error) => return Ok(error_value(error)),
    };
    request["_nativeEpoch"] = json!(epoch);
    let args = &request;
    let result = (|| -> Result<Value> {
        initialize()?;
        if action == "input_release" {
            cancel();
            if ready().is_err() {
                return Ok(
                    json!({"status":"unknown","completedStage":"remote_received","verification":"unavailable","result":{"inputState":"unknown"},"error":{"code":"input_state_unknown","message":"Desktop is not available to confirm owned release injection"},"retryPolicy":"manual_action"}),
                );
            }
        }
        ready()?;
        let mutating = matches!(
            action,
            "input_key"
                | "input_pointer"
                | "input_paste"
                | "clipboard_write"
                | "window_focus"
                | "ui_action"
        );
        let _lock =
            if mutating {
                Some(OP_LOCK.try_lock().map_err(|_| {
                    anyhow!("control_busy: native composite operation already running")
                })?)
            } else {
                None
            };
        match action {
            "window_state" => Ok(ok(
                json!({"foregroundWindow":foreground()?,"physicalInputRevision":PHYSICAL.load(Ordering::Acquire),"legacyMaximumHoldMs":15000,"observedAt":now()}),
                true,
            )),
            "windows_list" => {
                let mut list: Vec<Value> = vec![];
                let enumerated =
                    unsafe { EnumWindows(Some(enum_window), &mut list as *mut _ as LPARAM) };
                if enumerated == 0 && list.len() < 256 {
                    return Ok(fail(
                        "permission_denied",
                        "Window enumeration did not complete",
                    ));
                }
                Ok(ok(
                    json!({"windows":list,"truncated":list.len()>=256,"observedAt":now()}),
                    true,
                ))
            }
            "window_focus" => {
                let hwnd = lookup(args["windowId"].as_str().unwrap())?;
                let owned = held().lock().unwrap_or_else(|e| e.into_inner());
                checkpoint(args)?;
                unsafe {
                    if SetForegroundWindow(hwnd) == 0 {
                        return Ok(fail(
                            "focus_changed",
                            "Windows declined foreground activation",
                        ));
                    }
                }
                drop(owned);
                let observed = foreground()?;
                if observed["windowId"] != args["windowId"] {
                    return Ok(fail("focus_changed", "Requested window is not foreground"));
                }
                Ok(ok(
                    json!({"foregroundWindow":observed,"inputState":"unchanged"}),
                    true,
                ))
            }
            "clipboard_read" => clipboard_read(args),
            "clipboard_write" => clipboard_write(args),
            "input_key" => {
                let view = guard(args)?;
                input_keys(args, &view)
            }
            "input_pointer" => {
                let view = guard(args)?;
                input_pointer(args, &view)
            }
            "input_paste" => paste(args),
            "input_release" => {
                cancel();
                let h = held().lock().unwrap_or_else(|e| e.into_inner());
                if h.failed {
                    Ok(
                        json!({"status":"unknown","completedStage":"os_applied","verification":"unavailable","result":{"inputState":"unknown"},"error":{"code":"input_state_unknown","message":"One or more owned releases were not accepted by Windows"},"retryPolicy":"manual_action"}),
                    )
                } else {
                    Ok(ok(
                        json!({"inputState":"released","releaseEvidence":"all owned key/button-up inputs accepted by SendInput; physical state is not proven"}),
                        false,
                    ))
                }
            }
            "ui_tree" => ui_tree(args),
            "ui_action" => ui_action(args),
            _ => Ok(fail("unsupported", "Unknown native action")),
        }
    })();
    Ok(result.unwrap_or_else(error_value))
}

fn clipboard_read(args: &Value) -> Result<Value> {
    let before = unsafe { GetClipboardSequenceNumber() };
    if before == 0 {
        bail!("permission_denied: clipboard sequence is unavailable");
    }
    let mut clipboard = arboard::Clipboard::new()
        .map_err(|_| anyhow!("permission_denied: cannot open clipboard"))?;
    let raw = clipboard.get_text().map_err(|e| match e {
        arboard::Error::ContentNotAvailable => anyhow!(
            "{}: clipboard has no text",
            if unsafe { CountClipboardFormats() } == 0 {
                "clipboard_empty"
            } else {
                "clipboard_no_text"
            }
        ),
        _ => anyhow!("clipboard_read_failed: cannot read clipboard text"),
    })?;
    let after = unsafe { GetClipboardSequenceNumber() };
    if before != after {
        bail!("clipboard_changed: clipboard changed while being read");
    }
    let text = normalized_clipboard_text(&raw)?;
    if text.is_empty() {
        bail!("clipboard_empty: clipboard text is empty");
    }
    let max = args["maxCharacters"].as_u64().unwrap_or(65536) as usize;
    let truncated = text.chars().count() > max;
    let output: String = text.chars().take(max).collect();
    Ok(ok(
        json!({"text":output,"clipboardRevision":format!("{after}"),"contentId":hex::encode(Sha256::digest(text.as_bytes())),"format":"text/plain","normalization":"CRLF and CR to LF","truncated":truncated,"observedAt":now()}),
        true,
    ))
}
fn clipboard_write(args: &Value) -> Result<Value> {
    let text = normalized_text(args["text"].as_str().unwrap())?;
    if let Some(expected) = args
        .get("expectedClipboardRevision")
        .or_else(|| args.get("clipboardRevision"))
    {
        if expected.as_str() != Some(&unsafe { GetClipboardSequenceNumber() }.to_string()) {
            bail!("clipboard_changed: clipboard precondition changed");
        }
    }
    let mut clip = arboard::Clipboard::new()
        .map_err(|_| anyhow!("permission_denied: cannot open clipboard"))?;
    checkpoint(args)?;
    let checked = (|| -> Result<u32> {
        clip.set_text(text.replace('\n', "\r\n"))
            .map_err(|_| anyhow!("clipboard write failed after opening clipboard"))?;
        let version = unsafe { GetClipboardSequenceNumber() };
        let read = clip
            .get_text()
            .map_err(|_| anyhow!("clipboard write completed but readback failed"))?;
        if version == 0
            || version != unsafe { GetClipboardSequenceNumber() }
            || normalized_clipboard_text(&read)? != text
        {
            bail!("clipboard changed before write readback could be verified");
        }
        Ok(version)
    })();
    let version = match checked {
        Ok(version) => version,
        Err(error) => {
            return Ok(
                json!({"status":"unknown","completedStage":"remote_received","verification":"unavailable","result":{"inputState":"unchanged","clipboardMayHaveChanged":true},"error":{"code":"clipboard_changed","message":error.to_string()},"retryPolicy":"query_first"}),
            )
        }
    };
    Ok(ok(
        json!({"clipboardRevision":version.to_string(),"contentId":hex::encode(Sha256::digest(text.as_bytes())),"utf8Bytes":text.len(),"normalization":"CRLF and CR to LF; Windows clipboard stores CRLF","observedAt":now(),"inputState":"unchanged"}),
        true,
    ))
}
fn key_input(code: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn mouse_input(flags: u32, data: u32, x: i32, y: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn send(input: &INPUT) -> bool {
    unsafe { SendInput(1, input, mem::size_of::<INPUT>() as i32) == 1 }
}
fn release_locked(h: &mut Held) {
    let releases = mem::take(&mut h.releases);
    h.failed = false;
    for r in releases.into_iter().rev() {
        let input = match r {
            Release::Key(k) => key_input(k, true),
            Release::Button(flags) => mouse_input(flags, 0, 0, 0),
        };
        if !send(&input) {
            h.failed = true;
            h.releases.push(r);
        }
    }
}
pub(super) fn cancel() {
    CANCEL.fetch_add(1, Ordering::AcqRel);
    let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
    release_locked(&mut h);
}
pub(super) fn cancellation_status() -> bool {
    // This is only evidence about this lane's tracked SendInput releases. It
    // makes no assertion about physical key state, the manual lane, or desktop
    // availability, and must never retry a release itself.
    let h = held().lock().unwrap_or_else(|e| e.into_inner());
    !h.failed && h.releases.is_empty()
}
pub(super) fn cancellation_revision() -> u64 {
    CANCEL.load(Ordering::Acquire)
}
fn checkpoint(args: &Value) -> Result<()> {
    if args
        .get("expectedPhysicalInputRevision")
        .is_some_and(|v| v.as_u64() != Some(PHYSICAL.load(Ordering::Acquire)))
    {
        bail!("control_busy: physical input revoked the control lease");
    }
    if args["_nativeEpoch"]
        .as_u64()
        .is_some_and(|e| e != CANCEL.load(Ordering::Acquire))
        || args["deadlineMs"].as_u64().is_some_and(|d| d <= now())
    {
        bail!("cancelled: control revoked or expired");
    }
    Ok(())
}
fn begin(args: &Value, view: &Value, max_ms: u64) -> Result<u64> {
    checkpoint(args)?;
    let epoch = args["_nativeEpoch"]
        .as_u64()
        .unwrap_or_else(|| CANCEL.load(Ordering::Acquire));
    let deadline = args["deadlineMs"]
        .as_u64()
        .ok_or_else(|| anyhow!("invalid_argument: bounded control deadline is required"))?;
    if deadline <= now() || deadline > now() + 30_000 {
        bail!("cancelled: control deadline expired or invalid");
    }
    {
        let h = legacy().lock().unwrap_or_else(|e| e.into_inner());
        if h.failed || !h.keys.is_empty() || !h.buttons.is_empty() {
            bail!("input_state_unknown: manual inputs must be released before composite control");
        }
    }
    let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
    if h.failed || !h.releases.is_empty() {
        bail!("input_state_unknown: previous native input is not known released");
    }
    h.epoch = epoch;
    h.deadline = deadline.min(now() + max_ms);
    h.until = Instant::now() + Duration::from_millis(deadline.saturating_sub(now()).min(max_ms));
    h.window = view["nativeHandle"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok(epoch)
}
fn still_current(epoch: u64) -> Result<()> {
    let h = held().lock().unwrap_or_else(|e| e.into_inner());
    if CANCEL.load(Ordering::Acquire) != epoch || (now() >= h.deadline || Instant::now() >= h.until)
    {
        bail!("cancelled: control was revoked or its deadline expired");
    }
    drop(h);
    ready()
}
fn press(epoch: u64, release: Release, input: INPUT) -> Result<()> {
    let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
    if CANCEL.load(Ordering::Acquire) != epoch || (now() >= h.deadline || Instant::now() >= h.until)
    {
        bail!("cancelled: control revoked");
    }
    if !send(&input) {
        bail!("permission_denied: SendInput did not accept input (may be UIPI or desktop availability)");
    }
    h.releases.push(release);
    Ok(())
}
fn finish(count: usize, error: Option<anyhow::Error>) -> Value {
    let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
    release_locked(&mut h);
    let released = !h.failed && h.releases.is_empty();
    if !released || error.is_some() {
        json!({"status":if count>0||!released{"unknown"}else{"failed"},"completedStage":if count>0{"os_applied"}else{"remote_received"},"verification":"unverified","result":{"inputState":if released{"released"}else{"unknown"},"injectedCount":count,"releaseEvidence":"SendInput key/button-up acceptance only; no physical-state guarantee"},"error":{"code":if !released{"input_state_unknown"}else if count>0{"result_unknown"}else{"permission_denied"},"message":error.map(|e|e.to_string()).unwrap_or_else(||"Owned input release failed".into())},"retryPolicy":"query_first"})
    } else {
        ok(
            json!({"inputState":"released","injectedCount":count,"releaseEvidence":"all owned key/button-up inputs accepted by SendInput; physical state is not proven","applicationEffect":"unverified"}),
            false,
        )
    }
}
fn input_keys(args: &Value, view: &Value) -> Result<Value> {
    input_keys_measured(args, view, None)
}
fn input_keys_measured(
    args: &Value,
    view: &Value,
    timings: Option<&mut PasteTimings>,
) -> Result<Value> {
    let keys: Vec<u16> = args["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| key_code(v.as_str().unwrap()))
        .collect::<Result<_>>()?;
    let epoch = begin(args, view, 2000)?;
    still_current(epoch)?;
    guard(args)?;
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|k| key_input(*k, false))
        .chain(keys.iter().rev().map(|k| key_input(*k, true)))
        .collect();
    // One SendInput batch preserves combination order even when Alt/Win changes
    // foreground midway. Track the accepted prefix to clean partial injection.
    let (accepted, injection_started) = {
        let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
        if CANCEL.load(Ordering::Acquire) != epoch
            || (now() >= h.deadline || Instant::now() >= h.until)
        {
            bail!("cancelled: control revoked before input");
        }
        let injection_started = Instant::now();
        let n = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                mem::size_of::<INPUT>() as i32,
            )
        } as usize;
        for key in keys.iter().take(n.min(keys.len())) {
            h.releases.push(Release::Key(*key));
        }
        for _ in keys.iter().rev().take(n.saturating_sub(keys.len())) {
            h.releases.pop();
        }
        (n, injection_started)
    };
    let output=finish(accepted,(accepted!=inputs.len()).then(||anyhow!("result_unknown: SendInput accepted {accepted} of {} events; combination may be partially applied",inputs.len())));
    if output["status"] == "succeeded" {
        if let Some(timings) = timings {
            timings.os_injection = Some(timings.completed(injection_started));
        }
    }
    Ok(output)
}
fn pointer_move(x: i32, y: i32) -> Result<()> {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let (dx, dy) = platform::virtual_position(x, y, left, top, width, height)?;
        if !send(&mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
            dx,
            dy,
        )) {
            bail!("permission_denied: pointer move was not accepted");
        }
    }
    Ok(())
}
fn guarded_pointer_effect(epoch: u64, apply: impl FnOnce() -> Result<()>) -> Result<()> {
    let h = held().lock().unwrap_or_else(|e| e.into_inner());
    if CANCEL.load(Ordering::Acquire) != epoch || now() >= h.deadline || Instant::now() >= h.until {
        bail!("cancelled: control revoked before pointer effect");
    }
    // Cancellation waits for this same mutex before returning its receipt.
    // A move or scroll checked before cancellation cannot run after that receipt.
    apply()
}
fn pointer_target(x: i32, y: i32, view: &Value) -> Result<()> {
    let expected = view["nativeHandle"]
        .as_str()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let actual = unsafe {
        GetAncestor(
            WindowFromPoint(windows_sys::Win32::Foundation::POINT { x, y }),
            2,
        )
    } as usize;
    if actual != expected {
        bail!("focus_changed: pointer anchor is not inside the expected foreground window");
    }
    Ok(())
}
fn pointer_continuation(args: &Value, anchor: &Value) -> Result<Value> {
    checkpoint(args)?;
    let current = foreground()?;
    if current["windowId"] != anchor["windowId"]
        || current["focusedHandle"] != anchor["focusedHandle"]
        || current["bounds"] != anchor["bounds"]
    {
        bail!(
            "focus_changed: window, focused control or geometry changed during pointer operation"
        );
    }
    Ok(current)
}
fn input_pointer(args: &Value, view: &Value) -> Result<Value> {
    let action = args["action"].as_str().unwrap();
    let duration = args["durationMs"].as_u64().unwrap_or(1000);
    let epoch = begin(args, view, duration + 250)?;
    let mut count = 0;
    let result = (|| -> Result<Value> {
        let xy = |v: &Value| {
            (
                (v["x"].as_i64().unwrap()) as i32,
                (v["y"].as_i64().unwrap()) as i32,
            )
        };
        let (x, y) = xy(if action == "drag" {
            &args["from"]
        } else {
            args
        });
        still_current(epoch)?;
        guard(args)?;
        pointer_target(x, y, view)?;
        guarded_pointer_effect(epoch, || pointer_move(x, y))?;
        count += 1;
        if action == "scroll" {
            still_current(epoch)?;
            guard(args)?;
            let delta = args["delta"].as_f64().unwrap();
            let ticks = if args["unit"] == "pixel" {
                delta / 40.0
            } else {
                delta
            };
            if ticks.abs() > 100.0 {
                bail!("invalid_argument: scroll exceeds 100 wheel ticks");
            }
            let units = (ticks * 120.0).round() as i32;
            let horizontal = args["axis"] == "horizontal";
            let actual = if horizontal { units } else { -units };
            guarded_pointer_effect(epoch, || {
                if !send(&mouse_input(
                    if horizontal {
                        MOUSEEVENTF_HWHEEL
                    } else {
                        MOUSEEVENTF_WHEEL
                    },
                    actual as u32,
                    0,
                    0,
                )) {
                    bail!("permission_denied: scroll was not accepted");
                }
                Ok(())
            })?;
            count += 1;
            return Ok(
                json!({"x":x,"y":y,"wheelUnits":actual,"positiveDirection":"right/down","pixelsPerWheelTick":40,"applicationScrollPixels":"unverified"}),
            );
        }
        let (down, up) = match args["button"].as_str().unwrap() {
            "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            _ => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        };
        let clicks = args["clickCount"].as_u64().unwrap_or(1);
        let mut continuation: Option<Value> = None;
        for _ in 0..if action == "drag" { 1 } else { clicks } {
            still_current(epoch)?;
            if let Some(anchor) = continuation.as_ref() {
                pointer_continuation(args, anchor)?;
            } else {
                guard(args)?;
            }
            pointer_target(x, y, view)?;
            press(epoch, Release::Button(up), mouse_input(down, 0, 0, 0))?;
            count += 1;
            // The first press may focus a child of the same window. Bind later
            // steps to that observed child, while physical takeover cancels the
            // operation independently of focus events.
            let current = foreground()?;
            if current["windowId"] != view["windowId"] || current["bounds"] != view["bounds"] {
                bail!("focus_changed: pointer press changed target window");
            }
            continuation = Some(current);
            if action == "drag" {
                let mut points = vec![(x, y)];
                if let Some(path) = args["path"].as_array() {
                    points.extend(path.iter().map(xy));
                }
                points.push(xy(&args["to"]));
                let steps = (duration / 20).max((points.len() - 1) as u64);
                let started = Instant::now();
                for step in 1..=steps {
                    let due = Duration::from_millis(duration).mul_f64(step as f64 / steps as f64);
                    if let Some(wait) = due.checked_sub(started.elapsed()) {
                        thread::sleep(wait);
                    }
                    still_current(epoch)?;
                    pointer_continuation(args, continuation.as_ref().unwrap())?;
                    let progress = step as f64 / steps as f64 * (points.len() - 1) as f64;
                    let segment = (progress.floor() as usize).min(points.len() - 2);
                    let fraction = (progress - segment as f64).clamp(0.0, 1.0);
                    let (a, b) = (points[segment], points[segment + 1]);
                    guarded_pointer_effect(epoch, || {
                        pointer_move(
                            (a.0 as f64 + (b.0 - a.0) as f64 * fraction).round() as i32,
                            (a.1 as f64 + (b.1 - a.1) as f64 * fraction).round() as i32,
                        )
                    })?;
                    count += 1;
                }
            }
            let mut h = held().lock().unwrap_or_else(|e| e.into_inner());
            release_locked(&mut h);
            if h.failed {
                bail!("input_state_unknown: button release not accepted");
            }
        }
        Ok(
            json!({"x":x,"y":y,"coordinateSpace":"physical_pixels","action":action,"targetHit":"unverified"}),
        )
    })();
    let (extra, error) = match result {
        Ok(v) => (v, None),
        Err(e) => (Value::Null, Some(e)),
    };
    let mut output = finish(count, error);
    output["result"]["pointer"] = extra;
    Ok(output)
}

struct HelperJob(windows_sys::Win32::Foundation::HANDLE);
impl HelperJob {
    fn new() -> Result<Self> {
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let handle = CreateJobObjectW(ptr::null(), ptr::null());
            if handle.is_null() {
                bail!("unsupported: UI Automation helper job cannot be created");
            }
            let job = Self(handle);
            let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
            limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            limit.ProcessMemoryLimit = 512 * 1024 * 1024;
            limit.JobMemoryLimit = 768 * 1024 * 1024;
            limit.BasicLimitInformation.ActiveProcessLimit = 4;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &limit as *const _ as *const _,
                mem::size_of_val(&limit) as u32,
            ) == 0
            {
                bail!("unsupported: UI Automation helper limits cannot be established");
            }
            Ok(job)
        }
    }
    fn attach(&self, child: &std::process::Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        if unsafe {
            windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                self.0,
                child.as_raw_handle() as _,
            )
        } == 0
        {
            bail!("unsupported: UI Automation helper cannot join its bounded job");
        }
        Ok(())
    }
}
impl Drop for HelperJob {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn helper(action: &str, args: &Value, view: &Value, focus_bound: bool) -> Result<Value> {
    let mut input = args.clone();
    input["action"] = json!(action);
    for field in [
        "nativeHandle",
        "processId",
        "processStartedAt",
        "focusedHandle",
    ] {
        input[field] = view[field].clone();
    }
    let data = serde_json::to_vec(&input)?;
    run_helper(
        include_str!("uia-helper.ps1"),
        data,
        args,
        view,
        focus_bound,
    )
}

fn run_helper(
    script: &str,
    data: Vec<u8>,
    args: &Value,
    view: &Value,
    focus_bound: bool,
) -> Result<Value> {
    use std::os::windows::process::CommandExt;
    if data.len() > 256 * 1024 {
        bail!("invalid_argument: helper input is too large");
    }
    let mut directory = vec![0u16; 32768];
    let len =
        unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
    if len == 0 || len >= directory.len() {
        bail!("unsupported: Windows system directory unavailable");
    }
    let executable = std::path::PathBuf::from(String::from_utf16_lossy(&directory[..len]))
        .join("WindowsPowerShell/v1.0/powershell.exe");
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    if encoded.len() + 1024 >= 32767 {
        bail!("unsupported: UI Automation helper script exceeds Windows command-line limit");
    }
    if focus_bound {
        checkpoint(args)?;
    }
    let epoch = args["_nativeEpoch"]
        .as_u64()
        .unwrap_or_else(|| CANCEL.load(Ordering::Acquire));
    let focus = view["focusVersion"]
        .as_u64()
        .unwrap_or_else(|| FOCUS.load(Ordering::Acquire));
    let job = HelperJob::new()?;
    let mut child = Command::new(executable)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Mta",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x08000000)
        .spawn()
        .context("unsupported: cannot start UI Automation helper")?;
    if let Err(error) = job.attach(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let mut stdin = child.stdin.take().context("helper stdin unavailable")?;
    let write = thread::spawn(move || {
        let result = stdin.write_all(&data);
        drop(stdin);
        result
    });
    let stdout = child.stdout.take().context("helper stdout unavailable")?;
    let read = thread::spawn(move || {
        let mut output = vec![];
        let result = stdout
            .take((MAX_HELPER_OUTPUT + 1) as u64)
            .read_to_end(&mut output);
        (result, output)
    });
    let stderr = child.stderr.take().context("helper stderr unavailable")?;
    let read_stderr = thread::spawn(move || count_helper_stderr(stderr));
    let started = Instant::now();
    let mut ended = false;
    while started.elapsed() < Duration::from_secs(8) {
        if (focus_bound && CANCEL.load(Ordering::Acquire) != epoch)
            || (focus_bound && FOCUS.load(Ordering::Acquire) != focus)
            || args["deadlineMs"].as_u64().is_some_and(|d| d <= now())
        {
            break;
        }
        if child.try_wait()?.is_some() {
            ended = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    if !ended {
        let _ = child.kill();
    }
    let exit_status = child.wait();
    drop(job); // Kill helper descendants before joining pipe readers.
    let _ = write.join();
    let (read_result, output) = read
        .join()
        .map_err(|_| anyhow!("result_unknown: helper reader stopped"))?;
    let stderr_bytes = read_stderr
        .join()
        .map_err(|_| anyhow!("result_unknown: helper diagnostic reader stopped"))?;
    if !ended {
        bail!("result_unknown: UI Automation helper cancelled or timed out; a write may have taken effect");
    }
    read_result.map_err(|_| anyhow!("result_unknown: helper output read failed"))?;
    let stderr_bytes =
        stderr_bytes.map_err(|_| anyhow!("result_unknown: helper diagnostic read failed"))?;
    let exit_status =
        exit_status.map_err(|_| anyhow!("result_unknown: helper exit status unavailable"))?;
    helper_response(&output, exit_status.code(), stderr_bytes)
}

#[cfg(test)]
#[test]
fn uia_helper_without_console_returns_a_structured_window_rejection() {
    // Runs the embedded script with its real MTA, pipes, job and no-console
    // flags. A null HWND must fail before any provider read or input operation.
    let error = helper(
        "tree",
        &json!({}),
        &json!({"nativeHandle":"0","processId":0,"processStartedAt":"0"}),
        false,
    )
    .unwrap_err()
    .to_string();
    assert!(error.starts_with("stale_element:"), "{error}");
    assert!(error.contains("stage=automation"), "{error}");
}

#[cfg(test)]
#[test]
fn uia_bounds_serialize_as_valid_json_for_empty_and_nonfinite_rectangles() {
    // Exercise the production sanitizer and the Windows PowerShell serializer,
    // including Rect.Empty's +/-Infinity representation, without reading UIA.
    let source = include_str!("uia-helper.ps1");
    let start = source.find("function Bounds(").unwrap();
    let end = start + source[start..].find("function Info(").unwrap();
    let script = [
        "$ErrorActionPreference='Stop'\n$ProgressPreference='SilentlyContinue'\n",
        &source[start..end],
        r#"
$cases=@(
 @{X=-10;Y=20;Width=30;Height=40},
 @{X=[double]::PositiveInfinity;Y=[double]::PositiveInfinity;Width=[double]::NegativeInfinity;Height=[double]::NegativeInfinity},
 @{X=[double]::NaN;Y=0;Width=1;Height=1},
 @{X=0;Y=[double]::NaN;Width=1;Height=1},
 @{X=0;Y=0;Width=[double]::PositiveInfinity;Height=1},
 @{X=0;Y=0;Width=1;Height=[double]::NegativeInfinity}
)
$nodes=@(foreach($r in $cases) { @{visible=$false;bounds=(Bounds $r)} })
$writer=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$writer.Write((@{status='succeeded';result=@{nodes=$nodes}} | ConvertTo-Json -Depth 8 -Compress))
$writer.Flush()
"#,
    ]
    .concat();
    let result = run_helper(&script, b"{}".to_vec(), &json!({}), &json!({}), false).unwrap();
    let nodes = result["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 6);
    assert_eq!(
        nodes[0]["bounds"],
        json!({"x":-10,"y":20,"width":30,"height":40})
    );
    for node in &nodes[1..] {
        assert!(node["bounds"].is_null());
        assert_eq!(node["visible"], false);
    }
}

fn ui_tree(args: &Value) -> Result<Value> {
    let hwnd = lookup(args["windowId"].as_str().unwrap())?;
    let view = window(hwnd)?;
    let mut tree = helper("tree", args, &view, false)?;
    let revision = uuid::Uuid::new_v4().to_string();
    let mut nodes = BTreeMap::new();
    if let Some(list) = tree["nodes"].as_array_mut() {
        for node in list {
            let id = uuid::Uuid::new_v4().to_string();
            node["nodeId"] = json!(id);
            node["windowId"] = args["windowId"].clone();
            nodes.insert(id, node.clone());
        }
    }
    let mut trees = TREES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| anyhow!("tree registry poisoned"))?;
    trees.retain(|_, t| {
        t.created.elapsed() < Duration::from_secs(30)
            && t.window_id != args["windowId"].as_str().unwrap()
    });
    if trees.len() >= 16 {
        trees.clear();
    }
    trees.insert(
        revision.clone(),
        Tree {
            window_id: args["windowId"].as_str().unwrap().into(),
            session_id: args["sessionId"].clone(),
            session_generation: args["sessionGeneration"].clone(),
            created: Instant::now(),
            nodes,
        },
    );
    tree["treeRevision"] = json!(revision);
    tree["expiresInMs"] = json!(30_000);
    tree["windowId"] = args["windowId"].clone();
    tree["observedAt"] = json!(now());
    Ok(ok(tree, true))
}
fn ui_action(args: &Value) -> Result<Value> {
    let view = guard(args)?;
    let node = {
        let trees = TREES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| anyhow!("tree registry poisoned"))?;
        let tree = trees
            .get(args["treeRevision"].as_str().unwrap())
            .filter(|t| {
                t.created.elapsed() < Duration::from_secs(30)
                    && Some(t.window_id.as_str()) == args["expectedWindowId"].as_str()
                    && t.session_id == args["sessionId"]
                    && t.session_generation == args["sessionGeneration"]
            })
            .ok_or_else(|| {
                anyhow!("stale_element: tree revision expired or belongs to another window")
            })?;
        tree.nodes
            .get(args["nodeId"].as_str().unwrap())
            .cloned()
            .ok_or_else(|| anyhow!("stale_element: node does not belong to tree revision"))?
    };
    let mut input = args.clone();
    input["target"] = node;
    input["maxNodes"] = json!(2000);
    input["maxDepth"] = json!(16);
    let action = args["action"].as_str().unwrap();
    let result = helper(action, &input, &view, true);
    // Write attempts invalidate the snapshot regardless of outcome.
    if let Ok(mut trees) = TREES.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        trees.remove(args["treeRevision"].as_str().unwrap());
    }
    match result {
        Ok(mut value) => {
            let verified = value["verification"] == "verified";
            value["inputState"] = json!("unchanged");
            Ok(ok(value, verified))
        }
        Err(e) => {
            let message = e.to_string();
            if [
                "stale_element:",
                "focus_changed:",
                "permission_denied:",
                "unsupported:",
                "invalid_argument:",
                "ambiguous_element:",
            ]
            .iter()
            .any(|p| message.starts_with(p))
            {
                Ok(error_value(e))
            } else {
                Ok(
                    json!({"status":"unknown","completedStage":"remote_received","verification":"unavailable","result":{"inputState":"unchanged"},"error":{"code":"result_unknown","message":message},"retryPolicy":"query_first"}),
                )
            }
        }
    }
}
fn paste(args: &Value) -> Result<Value> {
    let mut timings = PasteTimings::new(args.get("text").is_some());
    let mut output = paste_measured(args, &mut timings).unwrap_or_else(error_value);
    output["result"]["timings"] = timings.value();
    Ok(output)
}
fn paste_measured(args: &Value, timings: &mut PasteTimings) -> Result<Value> {
    let mut view = guard(args)?;
    let text = if let Some(text) = args["text"].as_str() {
        normalized_text(text)?
    } else {
        let read = clipboard_read(&json!({}))?;
        if read["result"]["clipboardRevision"] != args["clipboardRevision"] {
            bail!("clipboard_changed: requested clipboard revision is no longer current");
        }
        read["result"]["text"].as_str().unwrap().into()
    };
    if text.is_empty() {
        bail!("clipboard_empty: empty paste is not performed");
    }
    // A multiline payload itself may execute terminal commands. Require an
    // explicit policy for terminal and unknown targets, including trailing LF.
    let exe = view["executable"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let safe_editor = exe.ends_with("\\notepad.exe")
        || view["className"]
            .as_str()
            .is_some_and(|s| s.starts_with("HwndWrapper[FileMasterTest"));
    if text.contains('\n') && !safe_editor && args["multilinePolicy"] != "allow" {
        bail!("invalid_argument: multiline or trailing newline can execute terminal input; explicit multilinePolicy=allow is required");
    }
    let pre = helper(
        "focused_text",
        &json!({"maxTextLength":65536,"deadlineMs":args["deadlineMs"],"_nativeEpoch":args["_nativeEpoch"]}),
        &view,
        true,
    )
    .ok();
    guard(args)?;
    let clipboard_started = Instant::now();
    let receipt = if args.get("text").is_some() {
        clipboard_write(
            &json!({"text":text,"deadlineMs":args["deadlineMs"],"_nativeEpoch":args["_nativeEpoch"]}),
        )?
    } else {
        clipboard_read(&json!({}))?
    };
    if receipt["status"] != "succeeded" {
        return Ok(receipt);
    }
    if args.get("text").is_none()
        && (receipt["result"]["clipboardRevision"] != args["clipboardRevision"]
            || receipt["result"]["contentId"].as_str()
                != Some(&hex::encode(Sha256::digest(text.as_bytes()))))
    {
        return Ok(fail(
            "clipboard_changed",
            "Confirmed clipboard content changed during target observation; paste was not injected",
        ));
    }
    timings.clipboard_confirmation = Some(timings.completed(clipboard_started));
    let revision = receipt["result"]["clipboardRevision"].clone();
    view = match guard(args) {
        Ok(view) => view,
        Err(error) => {
            let mut failure = error_value(error);
            failure["result"]["clipboardReceipt"] = receipt["result"].clone();
            failure["result"]["pasteInjected"] = json!(false);
            return Ok(failure);
        }
    };
    if revision.as_str() != Some(&unsafe { GetClipboardSequenceNumber() }.to_string()) {
        bail!("clipboard_changed: clipboard changed before paste");
    }
    let mut key_args = args.clone();
    key_args["keys"] = json!(["Ctrl", "V"]);
    let mut outcome = input_keys_measured(&key_args, &view, Some(&mut *timings))?;
    outcome["result"]["clipboardRevision"] = revision.clone();
    outcome["result"]["contentId"] = json!(hex::encode(Sha256::digest(text.as_bytes())));
    outcome["result"]["normalization"] = json!("LF");
    outcome["result"]["enterAppended"] = json!(false);
    if outcome["status"] != "succeeded" {
        return Ok(outcome);
    }
    if revision.as_str() != Some(&unsafe { GetClipboardSequenceNumber() }.to_string()) {
        outcome["status"] = json!("unknown");
        outcome["error"] = json!({"code":"clipboard_changed","message":"Clipboard changed during paste; observe target before retrying"});
        outcome["retryPolicy"] = json!("query_first");
        return Ok(outcome);
    }
    // Only an initially empty focused editor, with the same runtime identity,
    // can be verified by whole-value equality. Otherwise insertion position and
    // selection are unknown, so system injection remains explicitly unverified.
    if let Some(pre) = pre.filter(|p| p["text"].as_str().is_some_and(str::is_empty)) {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if guard(args).is_err() {
                break;
            }
            if let Ok(post) = helper(
                "focused_text",
                &json!({"maxTextLength":65536,"deadlineMs":args["deadlineMs"],"_nativeEpoch":args["_nativeEpoch"]}),
                &view,
                true,
            ) {
                if post["runtimeId"] == pre["runtimeId"]
                    && post["text"]
                        .as_str()
                        .and_then(|s| normalized_text(s).ok())
                        .as_deref()
                        == Some(&text)
                {
                    outcome["completedStage"] = json!("postcondition_verified");
                    outcome["verification"] = json!("verified");
                    outcome["result"]["applicationEffect"] =
                        json!("focused empty editor readback matches normalized payload");
                    timings.postcondition_readback = Some(timings.completed(started));
                    break;
                }
            } else {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(outcome)
}

// Legacy manual key/button events use a separate owned-input ledger and are
// injected outside the capture worker. Their 15-second hold ceiling is checked
// by the same independent watchdog. A stuck capture cannot strand a modifier.
use crate::remote::types::{RemoteDisplay, RemoteInput};
struct LegacyHeld {
    keys: BTreeMap<u16, Instant>,
    buttons: BTreeMap<u32, Instant>,
    window: usize,
    physical: u64,
    failed: bool,
}
static LEGACY: OnceLock<Mutex<LegacyHeld>> = OnceLock::new();
fn legacy() -> &'static Mutex<LegacyHeld> {
    LEGACY.get_or_init(|| {
        Mutex::new(LegacyHeld {
            keys: BTreeMap::new(),
            buttons: BTreeMap::new(),
            window: 0,
            physical: 0,
            failed: false,
        })
    })
}
fn legacy_release(h: &mut LegacyHeld, all: bool) {
    let current = Instant::now();
    let keys: Vec<_> = h
        .keys
        .iter()
        .filter(|(_, d)| all || **d <= current)
        .map(|(k, _)| *k)
        .collect();
    let buttons: Vec<_> = h
        .buttons
        .iter()
        .filter(|(_, d)| all || **d <= current)
        .map(|(k, _)| *k)
        .collect();
    for key in keys {
        if send(&key_input(key, true)) {
            h.keys.remove(&key);
        } else {
            h.failed = true;
        }
    }
    for button in buttons {
        if send(&mouse_input(button, 0, 0, 0)) {
            h.buttons.remove(&button);
        } else {
            h.failed = true;
        }
    }
    if h.keys.is_empty() && h.buttons.is_empty() {
        h.failed = false;
    }
}
fn legacy_watchdog() {
    let mut h = legacy().lock().unwrap_or_else(|e| e.into_inner());
    let expired = h
        .keys
        .values()
        .chain(h.buttons.values())
        .any(|d| *d <= Instant::now());
    let invalid = h.physical != PHYSICAL.load(Ordering::Acquire)
        || unsafe { GetForegroundWindow() } as usize != h.window;
    if (!h.keys.is_empty() || !h.buttons.is_empty()) && (expired || invalid) {
        legacy_clear(&mut h);
    }
}
fn legacy_clear(h: &mut LegacyHeld) {
    let had = !h.keys.is_empty() || !h.buttons.is_empty();
    legacy_release(h, true);
    if had && h.keys.is_empty() && h.buttons.is_empty() {
        MANUAL_RELEASE.fetch_add(1, Ordering::AcqRel);
    }
}
pub(super) fn legacy_release_all() {
    let mut h = legacy().lock().unwrap_or_else(|e| e.into_inner());
    legacy_clear(&mut h);
}
pub(super) fn physical_input_revision() -> Option<u64> {
    initialize().ok().map(|_| PHYSICAL.load(Ordering::Acquire))
}
pub(super) fn manual_release_revision() -> u64 {
    MANUAL_RELEASE.load(Ordering::Acquire)
}
pub(super) fn acknowledge_manual_release(revision: u64) {
    // Called only after the manager cleared logical ownership under input_gate.
    // Never acknowledge a later native release that raced that reconciliation.
    MANUAL_ACK.store(revision, Ordering::Release);
}
fn legacy_key(code: &str) -> Result<u16> {
    match platform::key(code)? {
        enigo::Key::Other(v) => Ok(u16::try_from(v)?),
        enigo::Key::Return => Ok(0x0d),
        _ => bail!("unsupported: legacy key mapping is unavailable"),
    }
}
pub(super) fn legacy_input(input: &RemoteInput, display: &RemoteDisplay) -> Result<()> {
    input.validate()?;
    // A late key-up for an input the watchdog already released is a no-op,
    // including while logical owners are reconciling the release revision.
    match input {
        RemoteInput::Key { code, down: false } => {
            let key = legacy_key(code)?;
            if !legacy()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .keys
                .contains_key(&key)
            {
                return Ok(());
            }
        }
        RemoteInput::PointerButton {
            button,
            down: false,
        } => {
            let up = match button.as_str() {
                "left" => MOUSEEVENTF_LEFTUP,
                "right" => MOUSEEVENTF_RIGHTUP,
                _ => MOUSEEVENTF_MIDDLEUP,
            };
            if !legacy()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .buttons
                .contains_key(&up)
            {
                return Ok(());
            }
        }
        _ => {}
    }
    if matches!(input, RemoteInput::ReleaseAll) {
        legacy_release_all();
        let h = legacy().lock().unwrap_or_else(|e| e.into_inner());
        if h.failed {
            bail!("input_state_unknown: native release was not accepted");
        }
        return Ok(());
    }
    initialize()?;
    ready()?;
    // Display enumeration can call into the graphics stack; keep it outside the
    // owned-input mutex so the watchdog can release keys while it is pending.
    let pointer = if let RemoteInput::PointerMove { x, y } = input {
        let current = super::super::current_display(display)?;
        Some(super::super::pointer_position(&current, *x, *y)?)
    } else {
        None
    };
    let mut h = legacy().lock().unwrap_or_else(|e| e.into_inner());
    if MANUAL_ACK.load(Ordering::Acquire) != MANUAL_RELEASE.load(Ordering::Acquire) {
        bail!("control_busy: owned input was automatically released; synchronize and press again");
    }
    if h.keys
        .values()
        .chain(h.buttons.values())
        .any(|d| *d <= Instant::now())
        || h.physical != PHYSICAL.load(Ordering::Acquire)
        || unsafe { GetForegroundWindow() } as usize != h.window
    {
        let had = !h.keys.is_empty() || !h.buttons.is_empty();
        legacy_clear(&mut h);
        if h.failed {
            bail!("input_state_unknown: previous owned input could not be released");
        }
        if had {
            bail!("control_busy: previous owned input expired or lost focus; press again after observation");
        }
    }
    if h.failed {
        bail!("input_state_unknown: a prior manual input has not been released");
    }
    let physical = PHYSICAL.load(Ordering::Acquire);
    match input {
        RemoteInput::PointerMove { .. } => {
            let (x, y) = pointer.expect("validated pointer coordinates");
            pointer_move(x, y)?;
        }
        RemoteInput::PointerButton { button, down } => {
            let (press, release) = match button.as_str() {
                "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                _ => bail!("invalid_argument: unknown button"),
            };
            if !send(&mouse_input(if *down { press } else { release }, 0, 0, 0)) {
                bail!("permission_denied: manual button input not accepted");
            }
            if *down {
                h.buttons
                    .entry(release)
                    .or_insert(Instant::now() + Duration::from_secs(15));
            } else {
                h.buttons.remove(&release);
            }
        }
        RemoteInput::Key { code, down } => {
            let key = legacy_key(code)?;
            if !send(&key_input(key, !down)) {
                bail!("permission_denied: manual key input not accepted");
            }
            if *down {
                h.keys
                    .entry(key)
                    .or_insert(Instant::now() + Duration::from_secs(15));
            } else {
                h.keys.remove(&key);
            }
        }
        RemoteInput::Scroll { x, y } => {
            for (delta, flags) in [(*x, MOUSEEVENTF_HWHEEL), (-*y, MOUSEEVENTF_WHEEL)] {
                if delta != 0 && !send(&mouse_input(flags, (delta * 120) as u32, 0, 0)) {
                    bail!("permission_denied: manual scroll input not accepted");
                }
            }
        }
        RemoteInput::Paste => {
            legacy_clear(&mut h);
            if h.failed {
                bail!("input_state_unknown: cannot clear owned modifiers before paste");
            }
            let keys = [0xa2u16, 0x56];
            let inputs = [
                key_input(keys[0], false),
                key_input(keys[1], false),
                key_input(keys[1], true),
                key_input(keys[0], true),
            ];
            let count =
                unsafe { SendInput(4, inputs.as_ptr(), mem::size_of::<INPUT>() as i32) } as usize;
            for key in keys.iter().take(count.min(2)) {
                h.keys.insert(*key, Instant::now() + Duration::from_secs(2));
            }
            for key in keys.iter().rev().take(count.saturating_sub(2)) {
                h.keys.remove(key);
            }
            legacy_release(&mut h, true);
            if count != 4 || h.failed {
                bail!("result_unknown: manual paste was only partially injected");
            }
        }
        RemoteInput::ReleaseAll => unreachable!(),
    }
    h.window = unsafe { GetForegroundWindow() } as usize;
    h.physical = physical;
    if PHYSICAL.load(Ordering::Acquire) != physical {
        legacy_clear(&mut h);
        bail!("result_unknown: physical input interrupted manual injection");
    }
    Ok(())
}
