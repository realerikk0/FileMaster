use std::{mem, ptr};

use anyhow::{bail, Context, Result};
use enigo::{Enigo, Key};
use image::RgbaImage;
use windows_sys::Win32::{
    System::{
        RemoteDesktop::{
            ProcessIdToSessionId, WTSActive, WTSConnectState, WTSFreeMemory,
            WTSQuerySessionInformationW,
        },
        StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS,
            UOI_NAME,
        },
        Threading::GetCurrentProcessId,
    },
    UI::{
        HiDpi::{
            AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext,
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        },
        Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
            MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
        },
        WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        },
    },
};

use crate::remote::types::{PermissionStatus, RemoteDisplay};

pub(super) fn initialize_thread() {
    // Only this native worker changes its DPI context. Tauri's main/UI threads
    // keep their existing awareness setting.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn ensure_dpi_context() -> Result<()> {
    initialize_thread();
    if unsafe {
        AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
    } == 0
    {
        bail!("无法建立 Windows 物理像素 DPI 上下文");
    }
    Ok(())
}

fn session_active() -> bool {
    unsafe {
        let mut session_id = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) == 0 {
            return false;
        }
        let mut data = ptr::null_mut();
        let mut size = 0;
        if WTSQuerySessionInformationW(
            ptr::null_mut(),
            session_id,
            WTSConnectState,
            &mut data,
            &mut size,
        ) == 0
        {
            return false;
        }
        let active = !data.is_null()
            && size as usize >= mem::size_of::<i32>()
            && ptr::read_unaligned(data.cast::<i32>()) == WTSActive;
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
            mem::size_of_val(&name) as u32,
            &mut needed,
        ) != 0;
        CloseDesktop(desktop);
        let end = name.iter().position(|&ch| ch == 0).unwrap_or(name.len());
        success && String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
    }
}

pub(super) fn permissions() -> PermissionStatus {
    let session_active = session_active();
    PermissionStatus {
        supported: true,
        screen_recording: true,
        accessibility: true,
        session_active,
        error: (!session_active)
            .then(|| "当前桌面已锁定、断开或进入 UAC 安全桌面，远程控制已暂停".into()),
    }
}

pub(super) fn request_permissions() -> Result<()> {
    Ok(())
}

pub(super) fn displays() -> Result<Vec<RemoteDisplay>> {
    ensure_dpi_context()?;
    xcap::Monitor::all()?
        .into_iter()
        .map(|monitor| {
            Ok(RemoteDisplay {
                id: monitor.id()?.to_string(),
                name: monitor.friendly_name().or_else(|_| monitor.name())?,
                x: monitor.x()?,
                y: monitor.y()?,
                width: monitor.width()?,
                height: monitor.height()?,
                scale_factor: f64::from(monitor.scale_factor()?),
                is_primary: monitor.is_primary()?,
            })
        })
        .collect()
}

pub(super) fn capture(display: &RemoteDisplay) -> Result<RgbaImage> {
    ensure_dpi_context()?;
    if !session_active() {
        bail!("当前桌面已锁定或进入 UAC 安全桌面");
    }
    let id: u32 = display.id.parse().context("显示器编号无效")?;
    let monitor = xcap::Monitor::all()?
        .into_iter()
        .find(|monitor| monitor.id().ok() == Some(id))
        .context("显示器已断开")?;
    let frame = monitor.capture_image().context("屏幕捕获失败")?;
    // A session may switch while GDI is reading. Never transmit the result from
    // an unavailable desktop as if it were a usable current frame.
    if !session_active() {
        bail!("捕获过程中桌面已锁定或进入 UAC 安全桌面");
    }
    Ok(frame)
}

pub(super) fn stop_capture() {}

pub(super) fn move_pointer(_: &mut Enigo, x: i32, y: i32) -> Result<()> {
    ensure_dpi_context()?;
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let (dx, dy) = virtual_position(x, y, left, top, width, height)?;
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        if SendInput(1, &input, mem::size_of::<INPUT>() as i32) != 1 {
            bail!("鼠标输入被系统阻止，请确认远端窗口未以管理员身份运行");
        }
    }
    Ok(())
}

pub(super) fn virtual_position(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(i32, i32)> {
    if width <= 1 || height <= 1 {
        bail!("虚拟桌面尺寸无效");
    }
    let dx = i64::from(x) - i64::from(left);
    let dy = i64::from(y) - i64::from(top);
    if dx < 0 || dy < 0 || dx >= i64::from(width) || dy >= i64::from(height) {
        bail!("鼠标坐标超出虚拟桌面");
    }
    Ok((
        ((dx * 65_535 + i64::from(width - 1) / 2) / i64::from(width - 1)) as i32,
        ((dy * 65_535 + i64::from(height - 1) / 2) / i64::from(height - 1)) as i32,
    ))
}

pub(super) fn key(code: &str) -> Result<Key> {
    if code.len() == 4 && code.starts_with("Key") && code.as_bytes()[3].is_ascii_uppercase() {
        return Ok(Key::Other(u32::from(code.as_bytes()[3])));
    }
    if code.len() == 6 && code.starts_with("Digit") && code.as_bytes()[5].is_ascii_digit() {
        return Ok(Key::Other(u32::from(code.as_bytes()[5])));
    }
    if let Some(number) = code
        .strip_prefix('F')
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=24).contains(value))
    {
        return Ok(Key::Other(0x70 + number - 1));
    }
    let native = match code {
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Enter" => 0x0d,
        "Pause" => 0x13,
        "CapsLock" => 0x14,
        "Escape" => 0x1b,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "PrintScreen" => 0x2c,
        "Insert" => 0x2d,
        "Delete" => 0x2e,
        "MetaLeft" => 0x5b,
        "MetaRight" => 0x5c,
        "ContextMenu" => 0x5d,
        "Numpad0" => 0x60,
        "Numpad1" => 0x61,
        "Numpad2" => 0x62,
        "Numpad3" => 0x63,
        "Numpad4" => 0x64,
        "Numpad5" => 0x65,
        "Numpad6" => 0x66,
        "Numpad7" => 0x67,
        "Numpad8" => 0x68,
        "Numpad9" => 0x69,
        "NumpadMultiply" => 0x6a,
        "NumpadAdd" => 0x6b,
        "NumpadSubtract" => 0x6d,
        "NumpadDecimal" => 0x6e,
        "NumpadDivide" => 0x6f,
        "NumLock" => 0x90,
        "ScrollLock" => 0x91,
        "ShiftLeft" => 0xa0,
        "ShiftRight" => 0xa1,
        "ControlLeft" => 0xa2,
        "ControlRight" => 0xa3,
        "AltLeft" => 0xa4,
        "AltRight" => 0xa5,
        "Semicolon" => 0xba,
        "Equal" => 0xbb,
        "Comma" => 0xbc,
        "Minus" => 0xbd,
        "Period" => 0xbe,
        "Slash" => 0xbf,
        "Backquote" => 0xc0,
        "BracketLeft" => 0xdb,
        "Backslash" => 0xdc,
        "BracketRight" => 0xdd,
        "Quote" => 0xde,
        "IntlBackslash" => 0xe2,
        // VK_RETURN covers both Enter variants in this first implementation.
        "NumpadEnter" => return Ok(Key::Return),
        _ => bail!("不支持的键盘按键：{code}"),
    };
    Ok(Key::Other(native))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn virtual_coordinates_include_left_monitor() {
        assert_eq!(
            virtual_position(-1920, 0, -1920, 0, 3840, 1080).unwrap(),
            (0, 0)
        );
        assert_eq!(
            virtual_position(1919, 1079, -1920, 0, 3840, 1080).unwrap(),
            (65535, 65535)
        );
        assert!(virtual_position(-1921, 0, -1920, 0, 3840, 1080).is_err());
    }
}
