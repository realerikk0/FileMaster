//! Local screenshots are independent from remote-control permissions and streams.
use crate::{files, media::main_window, service::Service};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Manager, State};

#[derive(Clone, Serialize)]
pub struct ScreenshotPreview {
    pub id: String,
    pub peer_device_id: String,
    pub path: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Serialize)]
pub struct CommittedScreenshot {
    pub peer_device_id: String,
    pub path: String,
}

#[derive(Default)]
pub struct ScreenshotState {
    busy: AtomicBool,
    initialized: AtomicBool,
    pending: Mutex<HashMap<String, ScreenshotPreview>>,
    committed: Mutex<HashMap<String, CommittedScreenshot>>,
    #[cfg(windows)]
    selection: Mutex<Option<WindowsSelection>>,
}

struct CaptureGuard<'a>(&'a AtomicBool);
impl Drop for CaptureGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn private_directories(root: &Path, state: &ScreenshotState) -> Result<(PathBuf, PathBuf)> {
    let staging = root.join("screenshots").join("staging");
    let permanent = root.join("screenshots").join("attachments");
    std::fs::create_dir_all(&staging)?;
    std::fs::create_dir_all(&permanent)?;
    ensure!(
        staging.canonicalize()? == staging && permanent.canonicalize()? == permanent,
        "截图目录不能是符号链接或目录联接"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            staging.parent().unwrap(),
            staging.as_path(),
            permanent.as_path(),
        ] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    if !state.initialized.swap(true, Ordering::SeqCst) {
        // Only unconfirmed captures are disposable after a restart. Confirmed
        // captures are stable source files for history and interrupted sends.
        for entry in std::fs::read_dir(&staging)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok((staging, permanent))
}

fn valid_peer(id: &str) -> Result<()> {
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "设备身份无效"
    );
    Ok(())
}

#[tauri::command]
pub async fn capture_screenshot(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: State<'_, Arc<Service>>,
    state: State<'_, Arc<ScreenshotState>>,
    peer_device_id: String,
) -> Result<Option<ScreenshotPreview>, String> {
    main_window(&window).map_err(|e| e.to_string())?;
    valid_peer(&peer_device_id).map_err(|e| e.to_string())?;
    service
        .network
        .pairing
        .ensure(&peer_device_id)
        .map_err(|e| e.to_string())?;
    ensure_capture_idle(&state).map_err(|e| e.to_string())?;
    let _guard = CaptureGuard(&state.busy);
    let (staging, _) =
        private_directories(&service.store.root, &state).map_err(|e| e.to_string())?;
    let id = uuid::Uuid::new_v4().to_string();
    let output = staging.join(format!("{id}.png"));
    #[cfg(target_os = "macos")]
    check_screen_permission().map_err(|e| e.to_string())?;
    window.hide().map_err(|e| e.to_string())?;
    // Let the compositor remove the main window before freezing the desktop.
    tokio::time::sleep(std::time::Duration::from_millis(160)).await;
    let captured = platform_capture(&app, &state, &output).await;
    let _ = window.show();
    let _ = window.set_focus();
    if let Err(error) = captured {
        let _ = std::fs::remove_file(&output);
        return Err(format!("{error:#}"));
    }
    if !captured.unwrap_or(false) || !output.is_file() {
        let _ = std::fs::remove_file(output);
        return Ok(None);
    }
    let (width, height) = image::image_dimensions(&output).map_err(|e| e.to_string())?;
    let preview = ScreenshotPreview {
        id: id.clone(),
        peer_device_id,
        path: output.to_string_lossy().into_owned(),
        width,
        height,
    };
    app.asset_protocol_scope()
        .allow_file(&output)
        .map_err(|e| e.to_string())?;
    state
        .pending
        .lock()
        .map_err(|_| "截图状态异常")?
        .insert(id, preview.clone());
    Ok(Some(preview))
}

fn ensure_capture_idle(state: &ScreenshotState) -> Result<()> {
    ensure!(
        !state.busy.swap(true, Ordering::SeqCst),
        "正在截图，请先完成或取消当前截图"
    );
    Ok(())
}

#[tauri::command]
pub fn commit_screenshot(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: State<'_, Arc<Service>>,
    state: State<'_, Arc<ScreenshotState>>,
    id: String,
) -> Result<CommittedScreenshot, String> {
    main_window(&window).map_err(|e| e.to_string())?;
    files::valid_id(&id).map_err(|e| e.to_string())?;
    let mut committed = state.committed.lock().map_err(|_| "截图状态异常")?;
    if let Some(result) = committed.get(&id) {
        return Ok(result.clone());
    }
    let mut pending = state.pending.lock().map_err(|_| "截图状态异常")?;
    let preview = pending
        .get(&id)
        .context("截图已取消或过期")
        .map_err(|e| e.to_string())?;
    let (_, permanent) =
        private_directories(&service.store.root, &state).map_err(|e| e.to_string())?;
    let target = permanent.join(format!("{id}.png"));
    files::open_regular(Path::new(&preview.path), false, false).map_err(|e| e.to_string())?;
    if target.exists() {
        return Err("截图已确认".into());
    }
    std::fs::rename(&preview.path, &target).map_err(|e| e.to_string())?;
    let _ = app.asset_protocol_scope().forbid_file(&preview.path);
    app.asset_protocol_scope()
        .allow_file(&target)
        .map_err(|e| e.to_string())?;
    let result = CommittedScreenshot {
        peer_device_id: preview.peer_device_id.clone(),
        path: target.to_string_lossy().into_owned(),
    };
    committed.insert(id.clone(), result.clone());
    pending.remove(&id);
    Ok(result)
}

#[tauri::command]
pub fn discard_screenshot(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, Arc<ScreenshotState>>,
    id: String,
) -> Result<(), String> {
    main_window(&window).map_err(|e| e.to_string())?;
    files::valid_id(&id).map_err(|e| e.to_string())?;
    if let Some(preview) = state
        .pending
        .lock()
        .map_err(|_| "截图状态异常")?
        .remove(&id)
    {
        let _ = app.asset_protocol_scope().forbid_file(&preview.path);
        match std::fs::remove_file(preview.path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn check_screen_permission() -> Result<()> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
    }
    unsafe {
        if !CGPreflightScreenCaptureAccess() {
            ensure!(
                CGRequestScreenCaptureAccess(),
                "请在系统设置 → 隐私与安全性 → 屏幕录制中允许 FileMaster 截图，再重试"
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn platform_capture(
    _: &tauri::AppHandle,
    _: &ScreenshotState,
    output: &Path,
) -> Result<bool> {
    let child = tokio::process::Command::new("/usr/sbin/screencapture")
        .args(["-i", "-s", "-x", "-t", "png"])
        .arg(output)
        .kill_on_drop(true)
        .output();
    let result = tokio::time::timeout(std::time::Duration::from_secs(300), child)
        .await
        .context("截图已超时，请重新截图")?
        .context("无法启动系统截图")?;
    if output.is_file() && output.metadata()?.len() > 0 {
        return Ok(true);
    }
    // The native interactive picker returns 1 when Escape cancels selection.
    if result.status.code() == Some(1) {
        return Ok(false);
    }
    let detail = String::from_utf8_lossy(&result.stderr);
    ensure!(detail.trim().is_empty(), "系统截图失败：{}", detail.trim());
    Ok(false)
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn platform_capture(_: &tauri::AppHandle, _: &ScreenshotState, _: &Path) -> Result<bool> {
    anyhow::bail!("此平台暂不支持截图")
}

#[derive(Clone, Deserialize)]
pub struct CropRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(any(windows, test))]
fn crop_bounds(rect: &CropRect, width: u32, height: u32) -> Result<(u32, u32, u32, u32)> {
    ensure!(
        [rect.x, rect.y, rect.width, rect.height]
            .iter()
            .all(|value| value.is_finite()),
        "截图区域无效"
    );
    ensure!(
        rect.x >= 0.0 && rect.y >= 0.0 && rect.width > 0.0 && rect.height > 0.0,
        "请框选截图区域"
    );
    ensure!(
        rect.x + rect.width <= f64::from(width) + 0.5
            && rect.y + rect.height <= f64::from(height) + 0.5,
        "截图区域超出显示器"
    );
    let x = rect.x.floor() as u32;
    let y = rect.y.floor() as u32;
    let right = (rect.x + rect.width).ceil().min(f64::from(width)) as u32;
    let bottom = (rect.y + rect.height).ceil().min(f64::from(height)) as u32;
    ensure!(right > x && bottom > y, "截图区域过小");
    Ok((x, y, right - x, bottom - y))
}

#[derive(Clone, Serialize)]
pub struct ScreenshotSurface {
    pub path: String,
    pub width: u32,
    pub height: u32,
}

#[cfg(windows)]
struct WindowsSurface {
    image: image::RgbaImage,
    info: ScreenshotSurface,
    x: i32,
    y: i32,
}
#[cfg(windows)]
struct WindowsSelection {
    surfaces: HashMap<String, WindowsSurface>,
    answer: Option<tokio::sync::oneshot::Sender<Option<(String, CropRect)>>>,
}

#[tauri::command]
pub fn get_screenshot_surface(
    window: tauri::WebviewWindow,
    state: State<'_, Arc<ScreenshotState>>,
) -> Result<ScreenshotSurface, String> {
    #[cfg(windows)]
    {
        let selected = state.selection.lock().map_err(|_| "截图状态异常")?;
        let session = selected.as_ref().ok_or("截图已结束")?;
        return session
            .surfaces
            .get(window.label())
            .map(|surface| surface.info.clone())
            .ok_or("截图窗口无效".into());
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state);
        Err("此平台使用系统截图".into())
    }
}

#[tauri::command]
pub fn finish_screenshot(
    window: tauri::WebviewWindow,
    state: State<'_, Arc<ScreenshotState>>,
    rect: Option<CropRect>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let mut selected = state.selection.lock().map_err(|_| "截图状态异常")?;
        let session = selected.as_mut().ok_or("截图已结束")?;
        let surface = session.surfaces.get(window.label()).ok_or("截图窗口无效")?;
        if let Some(rect) = &rect {
            crop_bounds(rect, surface.info.width, surface.info.height)
                .map_err(|e| e.to_string())?;
        }
        let answer = session.answer.take().ok_or("截图已结束")?;
        let _ = answer.send(rect.map(|rect| (window.label().to_owned(), rect)));
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state, rect);
        Err("此平台使用系统截图".into())
    }
}

#[cfg(windows)]
async fn platform_capture(
    app: &tauri::AppHandle,
    state: &ScreenshotState,
    output: &Path,
) -> Result<bool> {
    let output_dir = output.parent().context("截图目录无效")?.to_path_buf();
    let id = uuid::Uuid::new_v4().to_string();
    let surfaces =
        tauri::async_runtime::spawn_blocking(move || capture_windows_surfaces(&output_dir, &id))
            .await??;
    let (sender, answer) = tokio::sync::oneshot::channel();
    let windows: Vec<_> = surfaces
        .iter()
        .map(|(label, surface)| (label.clone(), surface.info.clone(), surface.x, surface.y))
        .collect();
    *state
        .selection
        .lock()
        .map_err(|_| anyhow::anyhow!("截图状态异常"))? = Some(WindowsSelection {
        surfaces,
        answer: Some(sender),
    });
    let result: Result<bool> = async {
        for (label, info, x, y) in &windows {
            app.asset_protocol_scope().allow_file(&info.path)?;
            let overlay = tauri::WebviewWindowBuilder::new(
                app,
                label,
                tauri::WebviewUrl::App("index.html?screenshot=1".into()),
            )
            .title("FileMaster 截图")
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .visible(false)
            .disable_drag_drop_handler()
            .build()?;
            overlay.set_position(tauri::PhysicalPosition::new(*x, *y))?;
            overlay.set_size(tauri::PhysicalSize::new(info.width, info.height))?;
            let selection_state = app.state::<Arc<ScreenshotState>>().inner().clone();
            overlay.on_window_event(move |event| {
                if matches!(
                    event,
                    tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                ) {
                    if let Ok(mut active) = selection_state.selection.lock() {
                        if let Some(sender) = active
                            .as_mut()
                            .and_then(|selection| selection.answer.take())
                        {
                            let _ = sender.send(None);
                        }
                    }
                }
            });
            overlay.show()?;
            overlay.set_focus()?;
        }
        let choice = tokio::time::timeout(std::time::Duration::from_secs(300), answer)
            .await
            .context("截图已超时")?
            .context("截图已取消")?;
        let Some((label, rect)) = choice else {
            return Ok(false);
        };
        ensure!(
            windows_desktop_active(),
            "当前桌面已锁定或进入安全桌面，请解锁后重试"
        );
        let mut selected = state
            .selection
            .lock()
            .map_err(|_| anyhow::anyhow!("截图状态异常"))?;
        let session = selected.as_mut().context("截图已结束")?;
        let surface = session.surfaces.get(&label).context("截图显示器已断开")?;
        let (x, y, width, height) = crop_bounds(&rect, surface.info.width, surface.info.height)?;
        image::imageops::crop_imm(&surface.image, x, y, width, height)
            .to_image()
            .save(output)?;
        Ok(true)
    }
    .await;
    for (label, info, _, _) in windows {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.close();
        }
        let _ = app.asset_protocol_scope().forbid_file(&info.path);
        let _ = std::fs::remove_file(info.path);
    }
    *state
        .selection
        .lock()
        .map_err(|_| anyhow::anyhow!("截图状态异常"))? = None;
    result
}

#[cfg(windows)]
fn capture_windows_surfaces(directory: &Path, id: &str) -> Result<HashMap<String, WindowsSurface>> {
    use windows_sys::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    struct DpiGuard(*mut core::ffi::c_void);
    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }
    let _dpi = DpiGuard(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    });
    struct IncompleteFiles(Vec<PathBuf>);
    impl Drop for IncompleteFiles {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let mut incomplete = IncompleteFiles(Vec::new());
    ensure!(
        windows_desktop_active(),
        "当前桌面已锁定或进入安全桌面，请解锁后重试"
    );
    let mut surfaces = HashMap::new();
    let monitors = xcap::Monitor::all()?;
    ensure!(monitors.len() <= 16, "显示器数量过多，暂无法截图");
    let mut pixels = 0u64;
    for (index, monitor) in monitors.into_iter().enumerate() {
        pixels += u64::from(monitor.width()?) * u64::from(monitor.height()?);
        ensure!(
            pixels <= 128 * 1024 * 1024,
            "显示器总分辨率过大，暂无法截图"
        );
        let image = monitor.capture_image()?;
        let label = format!("screenshot-{id}-{index}");
        let path = directory.join(format!("{label}.png"));
        incomplete.0.push(path.clone());
        image.save(&path)?;
        let info = ScreenshotSurface {
            path: path.to_string_lossy().into_owned(),
            width: image.width(),
            height: image.height(),
        };
        surfaces.insert(
            label,
            WindowsSurface {
                image,
                info,
                x: monitor.x()?,
                y: monitor.y()?,
            },
        );
    }
    ensure!(
        windows_desktop_active(),
        "捕获过程中桌面已锁定或进入安全桌面"
    );
    ensure!(!surfaces.is_empty(), "没有可截图的显示器");
    incomplete.0.clear();
    Ok(surfaces)
}

#[cfg(windows)]
fn windows_desktop_active() -> bool {
    use windows_sys::Win32::System::{
        RemoteDesktop::{
            ProcessIdToSessionId, WTSActive, WTSConnectState, WTSFreeMemory,
            WTSQuerySessionInformationW,
        },
        StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS,
            UOI_NAME,
        },
        Threading::GetCurrentProcessId,
    };
    unsafe {
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return false;
        }
        let mut data = std::ptr::null_mut();
        let mut size = 0;
        if WTSQuerySessionInformationW(
            std::ptr::null_mut(),
            session,
            WTSConnectState,
            &mut data,
            &mut size,
        ) == 0
        {
            return false;
        }
        let active = !data.is_null()
            && size as usize >= std::mem::size_of::<i32>()
            && std::ptr::read_unaligned(data.cast::<i32>()) == WTSActive;
        WTSFreeMemory(data.cast());
        if !active {
            return false;
        }
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let mut name = [0u16; 128];
        let mut needed = 0;
        let success = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            std::mem::size_of_val(&name) as u32,
            &mut needed,
        ) != 0;
        CloseDesktop(desktop);
        let end = name
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(name.len());
        success && String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_coordinates_are_physical_and_bounded() {
        let rect = CropRect {
            x: 20.2,
            y: 30.1,
            width: 400.2,
            height: 300.1,
        };
        assert_eq!(crop_bounds(&rect, 1920, 1080).unwrap(), (20, 30, 401, 301));
        assert!(crop_bounds(
            &CropRect {
                x: -1.0,
                ..rect.clone()
            },
            1920,
            1080
        )
        .is_err());
        assert!(crop_bounds(
            &CropRect {
                x: f64::NAN,
                ..rect.clone()
            },
            1920,
            1080
        )
        .is_err());
        assert!(crop_bounds(
            &CropRect {
                width: 4000.0,
                ..rect.clone()
            },
            1920,
            1080
        )
        .is_err());
        assert!(crop_bounds(
            &CropRect {
                height: 0.0,
                ..rect
            },
            1920,
            1080
        )
        .is_err());
    }
    #[test]
    fn capture_guard_releases_after_failure() {
        let state = ScreenshotState::default();
        ensure_capture_idle(&state).unwrap();
        assert!(ensure_capture_idle(&state).is_err());
        drop(CaptureGuard(&state.busy));
        assert!(ensure_capture_idle(&state).is_ok());
    }

    #[test]
    fn restart_cleans_only_unconfirmed_captures() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let first = ScreenshotState::default();
        let (staging, permanent) = private_directories(&root, &first).unwrap();
        let unconfirmed = staging.join("pending.png");
        let confirmed = permanent.join("sent.png");
        std::fs::write(&unconfirmed, "pending").unwrap();
        std::fs::write(&confirmed, "sent").unwrap();
        private_directories(&root, &first).unwrap();
        assert!(unconfirmed.exists());
        private_directories(&root, &ScreenshotState::default()).unwrap();
        assert!(!unconfirmed.exists());
        assert!(confirmed.exists());
    }
}
