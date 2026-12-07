use std::{ffi::CStr, os::raw::c_char};

use anyhow::{bail, Context, Result};
use enigo::{Coordinate, Enigo, Key, Mouse};
use image::RgbaImage;

use crate::remote::types::{PermissionStatus, RemoteDisplay};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DisplayInfo {
    id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    primary: u8,
    builtin: u8,
}

extern "C" {
    fn fm_remote_permissions() -> u32;
    fn fm_remote_request_permissions();
    fn fm_remote_displays(displays: *mut DisplayInfo, capacity: usize) -> i32;
    fn fm_remote_capture(
        display: u32,
        buffer: *mut u8,
        capacity: usize,
        width: *mut u32,
        height: *mut u32,
        error: *mut c_char,
        error_capacity: usize,
    ) -> i32;
    fn fm_remote_stop_capture();
}

pub(super) fn initialize_thread() {}

pub(super) fn permissions() -> PermissionStatus {
    // This only reads permission/session state and is safe before SCK exists.
    let flags = unsafe { fm_remote_permissions() };
    let supported = flags & 1 != 0;
    let screen_recording = flags & 2 != 0;
    let accessibility = flags & 4 != 0;
    let session_active = flags & 8 != 0;
    let error = if !supported {
        Some("允许控制本机需要 macOS 13 或更新版本".into())
    } else if !session_active {
        Some("本机已锁屏或当前登录会话不可用".into())
    } else if !screen_recording && !accessibility {
        Some("请在系统设置中授予 FileMaster 屏幕录制和辅助功能权限".into())
    } else if !screen_recording {
        Some("请在系统设置中授予 FileMaster 屏幕录制权限，必要时重启应用".into())
    } else if !accessibility {
        Some("请在系统设置中授予 FileMaster 辅助功能权限".into())
    } else {
        None
    };
    PermissionStatus {
        supported,
        screen_recording,
        accessibility,
        session_active,
        error,
    }
}

pub(super) fn request_permissions() -> Result<()> {
    if !permissions().supported {
        bail!("允许控制本机需要 macOS 13 或更新版本");
    }
    unsafe { fm_remote_request_permissions() };
    Ok(())
}

pub(super) fn displays() -> Result<Vec<RemoteDisplay>> {
    let mut native = [DisplayInfo::default(); 64];
    let count = unsafe { fm_remote_displays(native.as_mut_ptr(), native.len()) };
    if count < 0 || count as usize > native.len() {
        bail!("无法读取显示器列表");
    }
    Ok(native[..count as usize]
        .iter()
        .enumerate()
        .map(|(index, display)| RemoteDisplay {
            id: display.id.to_string(),
            name: format!(
                "{} {}",
                if display.builtin != 0 {
                    "内建显示器"
                } else {
                    "显示器"
                },
                index + 1
            ),
            x: display.x,
            y: display.y,
            width: display.width,
            height: display.height,
            scale_factor: display.scale,
            is_primary: display.primary != 0,
        })
        .collect())
}

pub(super) fn capture(display: &RemoteDisplay) -> Result<RgbaImage> {
    let id = display.id.parse().context("显示器编号无效")?;
    let mut error = [0 as c_char; 512];
    let mut width = 0;
    let mut height = 0;
    let capacity = 1920 * 1080 * 4;
    let mut pixels: Vec<u8> = Vec::with_capacity(capacity);
    let result = unsafe {
        fm_remote_capture(
            id,
            pixels.as_mut_ptr(),
            capacity,
            &mut width,
            &mut height,
            error.as_mut_ptr(),
            error.len(),
        )
    };
    if result != 0 {
        let error = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        bail!("屏幕捕获失败：{error}");
    }
    let length = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|length| *length > 0 && *length <= capacity)
        .context("屏幕捕获尺寸无效")?;
    // The bridge writes exactly width * height * 4 initialized BGRA bytes.
    unsafe { pixels.set_len(length) };
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    RgbaImage::from_raw(width, height, pixels).context("屏幕捕获数据不完整")
}

pub(super) fn stop_capture() {
    unsafe { fm_remote_stop_capture() };
}

pub(super) fn move_pointer(enigo: &mut Enigo, x: i32, y: i32) -> Result<()> {
    enigo.move_mouse(x, y, Coordinate::Abs)?;
    Ok(())
}

pub(super) fn key(code: &str) -> Result<Key> {
    // macOS hardware codes, matching KeyboardEvent.code's physical US positions.
    // Input-method text is transferred explicitly through the text clipboard.
    let native = match code {
        "KeyA" => 0,
        "KeyS" => 1,
        "KeyD" => 2,
        "KeyF" => 3,
        "KeyH" => 4,
        "KeyG" => 5,
        "KeyZ" => 6,
        "KeyX" => 7,
        "KeyC" => 8,
        "KeyV" => 9,
        "IntlBackslash" => 10,
        "KeyB" => 11,
        "KeyQ" => 12,
        "KeyW" => 13,
        "KeyE" => 14,
        "KeyR" => 15,
        "KeyY" => 16,
        "KeyT" => 17,
        "Digit1" => 18,
        "Digit2" => 19,
        "Digit3" => 20,
        "Digit4" => 21,
        "Digit6" => 22,
        "Digit5" => 23,
        "Equal" => 24,
        "Digit9" => 25,
        "Digit7" => 26,
        "Minus" => 27,
        "Digit8" => 28,
        "Digit0" => 29,
        "BracketRight" => 30,
        "KeyO" => 31,
        "KeyU" => 32,
        "BracketLeft" => 33,
        "KeyI" => 34,
        "KeyP" => 35,
        "Enter" => 36,
        "KeyL" => 37,
        "KeyJ" => 38,
        "Quote" => 39,
        "KeyK" => 40,
        "Semicolon" => 41,
        "Backslash" => 42,
        "Comma" => 43,
        "Slash" => 44,
        "KeyN" => 45,
        "KeyM" => 46,
        "Period" => 47,
        "Tab" => 48,
        "Space" => 49,
        "Backquote" => 50,
        "Backspace" => 51,
        "Escape" => 53,
        "MetaRight" => 54,
        "MetaLeft" => 55,
        "ShiftLeft" => 56,
        "CapsLock" => 57,
        "AltLeft" => 58,
        "ControlLeft" => 59,
        "ShiftRight" => 60,
        "AltRight" => 61,
        "ControlRight" => 62,
        "Fn" => 63,
        "F17" => 64,
        "NumpadDecimal" => 65,
        "NumpadMultiply" => 67,
        "NumpadAdd" => 69,
        "NumLock" => 71,
        "NumpadDivide" => 75,
        "NumpadEnter" => 76,
        "NumpadSubtract" => 78,
        "F18" => 79,
        "F19" => 80,
        "NumpadEqual" => 81,
        "Numpad0" => 82,
        "Numpad1" => 83,
        "Numpad2" => 84,
        "Numpad3" => 85,
        "Numpad4" => 86,
        "Numpad5" => 87,
        "Numpad6" => 88,
        "Numpad7" => 89,
        "F20" => 90,
        "Numpad8" => 91,
        "Numpad9" => 92,
        "IntlYen" => 93,
        "IntlRo" => 94,
        "F5" => 96,
        "F6" => 97,
        "F7" => 98,
        "F3" => 99,
        "F8" => 100,
        "F9" => 101,
        "F11" => 103,
        "F13" => 105,
        "F16" => 106,
        "F14" => 107,
        "F10" => 109,
        "F12" => 111,
        "F15" => 113,
        "Insert" | "Help" => 114,
        "Home" => 115,
        "PageUp" => 116,
        "Delete" => 117,
        "F4" => 118,
        "End" => 119,
        "F2" => 120,
        "PageDown" => 121,
        "F1" => 122,
        "ArrowLeft" => 123,
        "ArrowRight" => 124,
        "ArrowDown" => 125,
        "ArrowUp" => 126,
        _ => bail!("不支持的键盘按键：{code}"),
    };
    Ok(Key::Other(native))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_keys_distinguish_modifiers_and_keypad_enter() {
        assert_ne!(key("MetaLeft").unwrap(), key("MetaRight").unwrap());
        assert_ne!(key("Enter").unwrap(), key("NumpadEnter").unwrap());
        assert_eq!(key("KeyV").unwrap(), Key::Other(9));
        assert!(key("Unidentified").is_err());
    }
}
