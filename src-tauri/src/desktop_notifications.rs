use crate::{receiver::ReceiveCompleted, service::Service};
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::error::RecvError;

pub fn start(app: AppHandle, service: Arc<Service>) {
    let mut completed = service.receiver.subscribe_completed();
    tauri::async_runtime::spawn(async move {
        loop {
            let event = match completed.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(count)) => {
                    eprintln!("FileMaster: skipped {count} queued receive notifications");
                    continue;
                }
                Err(RecvError::Closed) => break,
            };
            let enabled = match service.store.settings() {
                Ok(settings) => settings.receive_notifications,
                Err(error) => {
                    eprintln!("FileMaster: cannot read notification preference: {error:#}");
                    continue;
                }
            };
            if !enabled {
                continue;
            }
            // Delivery is best effort. Neither the webview nor the OS may turn
            // an already committed receive into a failed transfer.
            if let Err(error) = app.emit("receive-completed", &event) {
                eprintln!("FileMaster: cannot emit receive notification: {error}");
            }
            #[cfg(target_os = "windows")]
            if !matches!(
                tauri::utils::platform::bundle_type(),
                Some(
                    tauri::utils::config::BundleType::Nsis | tauri::utils::config::BundleType::Msi
                )
            ) {
                show_portable_reminder(&app);
                continue;
            }
            // A successful API call is not proof that the OS displayed a toast:
            // notification settings and Do Not Disturb remain under OS control.
            if let Err(error) = app
                .notification()
                .builder()
                .title("文件接收完成")
                .body(notification_body(&event))
                .show()
            {
                eprintln!("FileMaster: cannot request system notification: {error}");
            }
        }
    });
}

#[cfg(target_os = "windows")]
fn show_portable_reminder(app: &AppHandle) {
    use tauri::{Manager, UserAttentionType};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};

    // Windows toast registration belongs to the installed app. A portable EXE
    // instead reveals its in-app card and flashes the taskbar without activating
    // the window or stealing keyboard focus from the user's current application.
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = handle.get_webview_window("main") {
            if let Ok(hwnd) = window.hwnd() {
                // SAFETY: the live Tauri window owns this HWND, and this closure
                // runs on its UI thread. No pointer is retained beyond the call.
                unsafe { ShowWindow(hwnd.0 as _, SW_SHOWNOACTIVATE) };
            }
            let _ = window.request_user_attention(Some(UserAttentionType::Informational));
        }
    });
}

fn notification_body(event: &ReceiveCompleted) -> String {
    format!(
        "来自 {} · {} 个文件\n{}",
        display_text(&event.peer_name, 40),
        event.file_count,
        display_text(&event.name, 80),
    )
}

fn display_text(value: &str, limit: usize) -> String {
    let clean = value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect::<String>();
    let clean = clean.trim();
    let mut result = clean.chars().take(limit).collect::<String>();
    if clean.chars().count() > limit {
        result.push('…');
    }
    if result.is_empty() {
        result.push_str("未命名");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_text_is_bounded_and_cannot_inject_lines() {
        let event = ReceiveCompleted {
            id: "receipt".into(),
            name: "文件😀".repeat(100),
            peer_name: "  发送\n电脑\u{202e}  ".into(),
            file_count: 3,
            total_bytes: 42,
            target_dir: "/private/receive/path".into(),
        };
        let body = notification_body(&event);
        assert!(body.starts_with("来自 发送电脑 · 3 个文件\n"));
        assert_eq!(body.lines().count(), 2);
        assert_eq!(body.lines().nth(1).unwrap().chars().count(), 81);
        assert!(!body.contains(&event.target_dir));
    }
}
