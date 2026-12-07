use crate::{
    model::Settings,
    network::PeerView,
    service::{SelectionView, Service, Snapshot, TaskDetail},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
static EXIT_CLEANUP: AtomicBool = AtomicBool::new(false);
static EXIT_READY: AtomicBool = AtomicBool::new(false);
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    Manager, State,
};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

type AppState<'a> = State<'a, Arc<Service>>;
type CommandResult<T> = Result<T, String>;
fn command_error(e: anyhow::Error) -> String {
    format!("{e:#}")
}

#[tauri::command]
fn get_snapshot(service: AppState<'_>) -> CommandResult<Snapshot> {
    service.snapshot().map_err(command_error)
}

fn main_window(window: &tauri::WebviewWindow) -> CommandResult<()> {
    if window.label() != "main" {
        return Err("请在 FileMaster 主窗口操作".into());
    }
    Ok(())
}

#[tauri::command]
fn get_conversation(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
    before: Option<String>,
    limit: Option<usize>,
) -> CommandResult<crate::service::ConversationPage> {
    main_window(&window)?;
    service
        .conversation(&device_id, before.as_deref(), limit.unwrap_or(50))
        .map_err(command_error)
}
#[tauri::command]
fn save_draft(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
    text: String,
) -> CommandResult<()> {
    main_window(&window)?;
    service
        .store
        .save_draft(&device_id, &text)
        .map_err(command_error)
}
#[tauri::command]
fn mark_conversation_read(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
    through: u64,
) -> CommandResult<()> {
    main_window(&window)?;
    service
        .store
        .mark_conversation_read(&device_id, through)
        .map_err(command_error)
}
#[tauri::command]
async fn send_text(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
    id: String,
    text: String,
) -> CommandResult<crate::model::ChatMessage> {
    main_window(&window)?;
    service
        .send_text(&device_id, &id, &text)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn send_paths(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
    paths: Vec<String>,
) -> CommandResult<String> {
    main_window(&window)?;
    service
        .inner()
        .send_paths(&device_id, paths)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn reconnect_device(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
) -> CommandResult<PeerView> {
    main_window(&window)?;
    service
        .reconnect_device(&device_id)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn pair_device(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    address: String,
    code: String,
) -> CommandResult<PeerView> {
    main_window(&window)?;
    service
        .pair_device(&address, &code)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn create_pairing_code(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
) -> CommandResult<crate::pairing::PairingCode> {
    main_window(&window)?;
    let pairing = service.network.pairing.clone();
    tokio::task::spawn_blocking(move || pairing.generate_code())
        .await
        .map_err(|e| e.to_string())?
        .map_err(command_error)
}
#[tauri::command]
async fn cancel_pairing_code(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
) -> CommandResult<()> {
    main_window(&window)?;
    let pairing = service.network.pairing.clone();
    tokio::task::spawn_blocking(move || pairing.cancel_code())
        .await
        .map_err(|e| e.to_string())?
        .map_err(command_error)
}
#[tauri::command]
async fn get_pairing_code_status(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
) -> CommandResult<crate::pairing::PairingCodeStatus> {
    main_window(&window)?;
    let pairing = service.network.pairing.clone();
    tokio::task::spawn_blocking(move || pairing.code_status())
        .await
        .map_err(|e| e.to_string())?
        .map_err(command_error)
}
#[tauri::command]
async fn unpair_device(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
) -> CommandResult<()> {
    main_window(&window)?;
    service
        .inner()
        .unpair_device(&device_id)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn connect_peer(service: AppState<'_>, address: String) -> CommandResult<PeerView> {
    service.connect(&address).await.map_err(command_error)
}
#[tauri::command]
fn get_task_details(service: AppState<'_>, id: String) -> CommandResult<TaskDetail> {
    service.task_details(&id).map_err(command_error)
}
#[tauri::command]
fn clear_history(service: AppState<'_>, ids: Option<Vec<String>>) -> CommandResult<usize> {
    service.clear_history(ids.as_deref()).map_err(command_error)
}
#[tauri::command]
async fn prepare_paths(service: AppState<'_>, paths: Vec<String>) -> CommandResult<SelectionView> {
    service
        .inner()
        .prepare_paths(paths)
        .await
        .map_err(command_error)
}
#[tauri::command]
fn clear_selection(service: AppState<'_>) -> CommandResult<()> {
    service.clear_selection().map_err(command_error)
}
#[tauri::command]
async fn start_transfer(service: AppState<'_>) -> CommandResult<String> {
    service
        .inner()
        .start_transfer()
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn control_transfer(service: AppState<'_>, id: String, action: String) -> CommandResult<()> {
    service
        .inner()
        .control_transfer(&id, &action)
        .await
        .map_err(command_error)
}
#[tauri::command]
fn save_settings(service: AppState<'_>, settings: Settings) -> CommandResult<()> {
    // Autostart is an OS setting changed only through set_autostart, not arbitrary JSON.
    let mut settings = settings;
    settings.autostart = service.store.settings().map_err(command_error)?.autostart;
    service.save_settings(settings).map_err(command_error)
}
#[tauri::command]
async fn refresh_public_ip(service: AppState<'_>) -> CommandResult<Option<String>> {
    service.refresh_public_ip().await.map_err(command_error)
}
#[tauri::command]
fn open_receive_dir(
    app: tauri::AppHandle,
    service: AppState<'_>,
    path: Option<String>,
) -> CommandResult<()> {
    let path = service.allowed_open_path(path).map_err(command_error)?;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn set_autostart(app: tauri::AppHandle, service: AppState<'_>, enabled: bool) -> CommandResult<()> {
    if enabled {
        app.autolaunch().enable()
    } else {
        app.autolaunch().disable()
    }
    .map_err(|e| e.to_string())?;
    let mut settings = service.store.settings().map_err(command_error)?;
    settings.autostart = app.autolaunch().is_enabled().map_err(|e| e.to_string())?;
    service.save_settings(settings).map_err(command_error)
}

fn remote_window(window: &tauri::WebviewWindow, id: &str) -> CommandResult<()> {
    if window.label() != format!("remote-{id}") {
        return Err("远控窗口与会话不匹配".into());
    }
    Ok(())
}
#[tauri::command]
fn get_remote_status(service: AppState<'_>) -> crate::remote::types::RemoteStatus {
    service.remote.status()
}
#[tauri::command]
async fn set_remote_enabled(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    enabled: bool,
) -> CommandResult<()> {
    if window.label() != "main" {
        return Err("请在主窗口更改远控设置".into());
    }
    service
        .remote
        .set_enabled(enabled)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn request_remote_permissions(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
) -> CommandResult<()> {
    if window.label() != "main" {
        return Err("请在主窗口申请系统权限".into());
    }
    service
        .remote
        .request_permissions()
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn connect_remote(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    device_id: String,
) -> CommandResult<String> {
    if window.label() != "main" {
        return Err("请在主窗口发起远控".into());
    }
    let peer = service
        .reconnect_device(&device_id)
        .await
        .map_err(command_error)?;
    if !peer.paired || !peer.remote_supported {
        return Err("请先配对设备，并确认双方已升级至0.5.0".into());
    }
    let id = service
        .remote
        .connect(peer.peer)
        .await
        .map_err(command_error)?;
    let label = format!("remote-{id}");
    let result = tauri::WebviewWindowBuilder::new(
        &app,
        &label,
        tauri::WebviewUrl::App(format!("index.html?remote={id}").into()),
    )
    .title("FileMaster · 远程控制")
    .inner_size(1200.0, 800.0)
    .min_inner_size(800.0, 600.0)
    .disable_drag_drop_handler()
    .build();
    if let Err(error) = result {
        service.remote.disconnect(Some(&id)).await;
        return Err(error.to_string());
    }
    Ok(id)
}
#[tauri::command]
async fn disconnect_remote(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: Option<String>,
) -> CommandResult<()> {
    if window.label() == "remote-activity" {
        if id.is_some() {
            return Err("状态浮窗只能断开本机的被控连接".into());
        }
        // Capture exact host IDs: a newly started outgoing session must never
        // be disconnected by an old activity-window click.
        let hosts = service.remote.status().sessions;
        for session in hosts.into_iter().filter(|s| s.role == "host") {
            service.remote.disconnect(Some(&session.id)).await;
        }
        return Ok(());
    }
    if window.label() != "main" {
        remote_window(&window, id.as_deref().ok_or("缺少会话标识")?)?;
    }
    service.remote.disconnect(id.as_deref()).await;
    Ok(())
}
#[tauri::command]
async fn remote_input(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
    input: crate::remote::types::RemoteInput,
    revision: Option<u64>,
) -> CommandResult<()> {
    remote_window(&window, &id)?;
    service
        .remote
        .input(&id, input, revision)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn select_remote_display(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
    display_id: String,
) -> CommandResult<()> {
    remote_window(&window, &id)?;
    service
        .remote
        .select_display(&id, display_id)
        .await
        .map_err(command_error)
}
#[tauri::command]
fn remote_frame(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
) -> CommandResult<tauri::ipc::Response> {
    remote_window(&window, &id)?;
    Ok(tauri::ipc::Response::new(
        service.remote.frame(&id).map_err(command_error)?,
    ))
}
#[tauri::command]
async fn remote_clipboard_get(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
) -> CommandResult<String> {
    remote_window(&window, &id)?;
    service
        .remote
        .clipboard(&id, None)
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn remote_clipboard_set(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
    text: String,
) -> CommandResult<()> {
    remote_window(&window, &id)?;
    service
        .remote
        .clipboard(&id, Some(text))
        .await
        .map_err(command_error)?;
    Ok(())
}

#[derive(Default)]
struct AutomationServer {
    handle: tokio::sync::RwLock<Option<Arc<crate::mcp::ServerHandle>>>,
    error: std::sync::Mutex<Option<String>>,
}
#[tauri::command]
async fn remote_operation(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
    action: String,
    args: serde_json::Value,
) -> CommandResult<serde_json::Value> {
    remote_window(&window, &id)?;
    if args["sessionId"] != id {
        return Err("操作目标与窗口不匹配".into());
    }
    service
        .remote
        .automation(&action, args, "desktop-ui")
        .await
        .map_err(command_error)
}
#[tauri::command]
async fn open_remote_transfer_folder(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    transfer_id: String,
) -> CommandResult<serde_json::Value> {
    main_window(&window)?;
    let task = service.task_details(&transfer_id).map_err(command_error)?;
    let session = service
        .remote
        .status()
        .sessions
        .into_iter()
        .find(|s| s.role == "controller" && s.peer_device_id == task.peer_device_id)
        .ok_or("请先连接该目标设备的远控会话")?;
    service.remote.automation("open_transfer_folder",serde_json::json!({"sessionId":session.id,"sessionGeneration":session.session_generation,"requestId":uuid::Uuid::new_v4().to_string(),"transferId":transfer_id}),"desktop-ui").await.map_err(command_error)
}
#[tauri::command]
fn show_main_window(app: tauri::AppHandle) -> CommandResult<()> {
    let window = app.get_webview_window("main").ok_or("主窗口不可用")?;
    window.show().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())
}
#[tauri::command]
fn show_remote_window(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    id: String,
) -> CommandResult<()> {
    main_window(&window)?;
    if !service
        .remote
        .status()
        .sessions
        .iter()
        .any(|s| s.id == id && s.role == "controller")
    {
        return Err("远控会话不存在".into());
    }
    let viewer = app
        .get_webview_window(&format!("remote-{id}"))
        .ok_or("远控窗口不可用")?;
    viewer.show().map_err(|e| e.to_string())?;
    viewer.set_focus().map_err(|e| e.to_string())
}
#[tauri::command]
async fn mcp_status(
    window: tauri::WebviewWindow,
    state: State<'_, Arc<AutomationServer>>,
) -> CommandResult<serde_json::Value> {
    main_window(&window)?;
    let handle = state.handle.read().await.clone();
    match handle {
        Some(h) => Ok(
            serde_json::json!({"ready":true,"endpoint":h.endpoint(),"clients":h.list_grants().await}),
        ),
        None => Ok(
            serde_json::json!({"ready":false,"error":state.error.lock().unwrap().clone(),"clients":[]}),
        ),
    }
}
#[tauri::command]
async fn mcp_grant(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    state: State<'_, Arc<AutomationServer>>,
    grant: crate::mcp::ClientGrant,
) -> CommandResult<crate::mcp::GrantedClient> {
    main_window(&window)?;
    let sessions = service.remote.status().sessions;
    if !grant.session_ids.iter().all(|id| {
        sessions.iter().any(|s| {
            &s.id == id && s.role == "controller" && s.state == "active" && s.operation_version >= 1
        })
    }) {
        return Err("只能授权当前已连接并支持操作协议的远控会话".into());
    }
    for transfer_id in &grant.transfer_ids {
        let belongs = sessions
            .iter()
            .filter(|s| grant.session_ids.contains(&s.id))
            .any(|s| {
                service
                    .automation_transfer_status(&s.peer_device_id, transfer_id)
                    .is_ok()
            });
        if !belongs {
            return Err("继承的传输必须属于所选会话的目标设备".into());
        }
    }
    let handle = state
        .handle
        .read()
        .await
        .clone()
        .ok_or("本机MCP服务未就绪")?;
    handle.grant(grant).await.map_err(command_error)
}
#[tauri::command]
async fn mcp_revoke(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    state: State<'_, Arc<AutomationServer>>,
    client_id: String,
) -> CommandResult<serde_json::Value> {
    main_window(&window)?;
    let handle = state
        .handle
        .read()
        .await
        .clone()
        .ok_or("本机MCP服务未就绪")?;
    service
        .store
        .put(&format!("mcp:revoked:{client_id}"), &true)
        .map_err(command_error)?;
    let removed = handle.revoke(&client_id).await;
    let remote = service.remote.release_client(&client_id).await;
    Ok(serde_json::json!({"localAuthorizationRevoked":removed,"remote":remote}))
}
#[tauri::command]
fn confirm_remote_input_recovery(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    confirmed: bool,
) -> CommandResult<()> {
    main_window(&window)?;
    if !confirmed {
        return Err("请先人工检查本机键鼠状态".into());
    }
    service
        .remote
        .confirm_input_recovery()
        .map_err(command_error)
}
#[tauri::command]
fn remote_target_grants(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    peer_id: String,
) -> CommandResult<std::collections::BTreeMap<String, bool>> {
    main_window(&window)?;
    service
        .receiver
        .target_root_grants(&peer_id)
        .map_err(command_error)
}
#[tauri::command]
fn authorize_remote_target(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    peer_id: String,
    path: String,
    allow_replace: bool,
) -> CommandResult<()> {
    main_window(&window)?;
    service
        .receiver
        .authorize_target_root(&peer_id, std::path::Path::new(&path), allow_replace)
        .map_err(command_error)
}
#[tauri::command]
fn revoke_remote_target(
    window: tauri::WebviewWindow,
    service: AppState<'_>,
    peer_id: String,
    path: String,
) -> CommandResult<()> {
    main_window(&window)?;
    service
        .receiver
        .revoke_target_root(&peer_id, &path)
        .map_err(command_error)
}

pub fn run() {
    let autostart = tauri_plugin_autostart::Builder::new();
    #[cfg(target_os = "macos")]
    let autostart = autostart.macos_launcher(tauri_plugin_autostart::MacosLauncher::LaunchAgent);
    tauri::Builder::default()
        .manage(Arc::new(crate::screenshot::ScreenshotState::default()))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(autostart.build())
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            get_conversation,
            save_draft,
            mark_conversation_read,
            send_text,
            send_paths,
            reconnect_device,
            pair_device,
            create_pairing_code,
            cancel_pairing_code,
            get_pairing_code_status,
            unpair_device,
            crate::media::get_attachment,
            crate::media::open_attachment,
            crate::screenshot::capture_screenshot,
            crate::screenshot::commit_screenshot,
            crate::screenshot::discard_screenshot,
            crate::screenshot::get_screenshot_surface,
            crate::screenshot::finish_screenshot,
            connect_peer,
            get_task_details,
            clear_history,
            prepare_paths,
            clear_selection,
            start_transfer,
            control_transfer,
            save_settings,
            refresh_public_ip,
            open_receive_dir,
            set_autostart,
            get_remote_status,
            set_remote_enabled,
            request_remote_permissions,
            connect_remote,
            disconnect_remote,
            remote_input,
            select_remote_display,
            remote_frame,
            remote_clipboard_get,
            remote_clipboard_set,
            remote_operation,
            show_main_window,
            show_remote_window,
            open_remote_transfer_folder,
            mcp_status,
            mcp_grant,
            mcp_revoke,
            confirm_remote_input_recovery,
            remote_target_grants,
            authorize_remote_target,
            revoke_remote_target
        ])
        .setup(|app| {
            let service = match Service::new(&app.path().app_data_dir()?) {
                Ok(service) => service,
                Err(error) => {
                    // Portable Windows executables have no console. Explain a
                    // duplicate launch instead of silently failing or opening
                    // a second window backed by the running instance's data.
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.hide();
                    }
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(format!("{error:#}"))
                        .title("FileMaster 无法启动")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            let mut settings = service.store.settings()?;
            settings.autostart = app.autolaunch().is_enabled().unwrap_or(false);
            service.save_settings(settings)?;
            app.manage(service.clone());
            let automation = Arc::new(AutomationServer::default());
            app.manage(automation.clone());
            let automation_service = service.clone();
            tauri::async_runtime::spawn(async move {
                let runtime = automation_service.store.root.join("mcp-runtime");
                let dispatcher: crate::mcp::Dispatcher = Arc::new(move |tool, args, grant| {
                    let service = automation_service.clone();
                    Box::pin(crate::automation::dispatch(service, tool, args, grant))
                });
                match crate::mcp::IpcServer::start(runtime, dispatcher).await {
                    Ok(handle) => {
                        *automation.handle.write().await = Some(Arc::new(handle));
                    }
                    Err(error) => {
                        *automation.error.lock().unwrap() = Some(error.to_string());
                    }
                }
            });
            // Subscribe before the receiver starts accepting connections.
            crate::desktop_notifications::start(app.handle().clone(), service.clone());
            tauri::async_runtime::spawn(async move {
                if let Err(e) = service.start() {
                    *service.server_error.lock().unwrap() = Some(format!("{e:#}"));
                }
            });
            let show = MenuItem::with_id(app, "show", "打开 FileMaster", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出 FileMaster", true, None::<&str>)?;
            let remote_status = MenuItem::with_id(
                app,
                "remote_status",
                "远程控制：未连接",
                false,
                None::<&str>,
            )?;
            let remote_stop =
                MenuItem::with_id(app, "remote_stop", "断开全部远程控制", false, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &remote_status, &remote_stop, &quit])?;
            let remote_service = app.state::<Arc<Service>>().inner().clone();
            let activity = tauri::WebviewWindowBuilder::new(
                app,
                "remote-activity",
                tauri::WebviewUrl::App("index.html?remoteActivity=1".into()),
            )
            .title("FileMaster · 协同操作状态")
            .inner_size(440.0, 210.0)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .decorations(false)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .skip_taskbar(true)
            .focused(false)
            .focusable(false)
            .accept_first_mouse(true)
            .visible(false)
            .disable_drag_drop_handler()
            .build()?;
            if let Some(monitor) = activity.primary_monitor()? {
                let scale = monitor.scale_factor();
                let origin = monitor.position();
                let size = monitor.size();
                let _ = activity.set_position(tauri::LogicalPosition::new(
                    f64::from(origin.x) / scale + f64::from(size.width) / scale - 460.0,
                    f64::from(origin.y) / scale + 48.0,
                ));
            }
            tauri::async_runtime::spawn(async move {
                let mut activity_visible = false;
                loop {
                    let status = remote_service.remote.status();
                    let hosts = status.sessions.iter().filter(|s| s.role == "host").count();
                    if (hosts > 0) != activity_visible {
                        let result = if hosts > 0 {
                            activity.show()
                        } else {
                            activity.hide()
                        };
                        if result.is_ok() {
                            activity_visible = hosts > 0;
                        }
                    }
                    let text = status
                        .session
                        .as_ref()
                        .map(|s| {
                            if s.role == "host" {
                                let active: Vec<_> = s
                                    .participants
                                    .iter()
                                    .filter(|p| p.active)
                                    .map(|p| p.name.chars().take(24).collect::<String>())
                                    .collect();
                                format!(
                                    "协同被控：{hosts} 人 · {}",
                                    if active.is_empty() {
                                        "当前无人操作".into()
                                    } else {
                                        format!("操作中：{}", active.join("、"))
                                    }
                                )
                            } else {
                                format!("正在控制：{}", s.peer_name)
                            }
                        })
                        .unwrap_or_else(|| "远程控制：未连接".into());
                    let _ = remote_status.set_text(text);
                    let _ = remote_stop.set_enabled(!status.sessions.is_empty());
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
            });
            let mut tray = TrayIconBuilder::new()
                .tooltip("FileMaster · 局域网文件直传")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "remote_stop" => {
                        let service = app.state::<Arc<Service>>().inner().clone();
                        tauri::async_runtime::spawn(async move {
                            service.remote.disconnect(None).await;
                        });
                    }
                    "quit" => {
                        let service = app.state::<Arc<Service>>().inner().clone();
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            service.remote.disconnect(None).await;
                            app.exit(0);
                        });
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                } else if window.label() == "remote-activity" {
                    // Keep the host-side participant indicator visible while
                    // the main window is hidden. Its stop button ends sessions.
                    api.prevent_close();
                } else if let Some(id) = window.label().strip_prefix("remote-") {
                    let id = id.to_owned();
                    let service = window.state::<Arc<Service>>().inner().clone();
                    tauri::async_runtime::spawn(async move {
                        service.remote.disconnect(Some(&id)).await;
                    });
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("FileMaster 初始化失败")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { ref api, code, .. } = event {
                if !EXIT_READY.load(Ordering::Acquire) {
                    api.prevent_exit();
                    if !EXIT_CLEANUP.swap(true, Ordering::AcqRel) {
                        let service = app.try_state::<Arc<Service>>().map(|s| s.inner().clone());
                        let handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(service) = service {
                                service.remote.shutdown_async().await;
                            }
                            EXIT_READY.store(true, Ordering::Release);
                            handle.exit(code.unwrap_or(0));
                        });
                    }
                }
            }
            if let tauri::RunEvent::Exit = event {
                if let Some(service) = app.try_state::<Arc<Service>>() {
                    service.remote.shutdown();
                }
            }
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (app, event);
            }
        });
}
