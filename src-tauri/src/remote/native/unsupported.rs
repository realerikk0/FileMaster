use crate::remote::types::{PermissionStatus, RemoteDisplay};
use anyhow::{bail, Result};
use enigo::{Enigo, Key};
use image::RgbaImage;

pub(super) fn initialize_thread() {}
pub(super) fn permissions() -> PermissionStatus {
    PermissionStatus {
        supported: false,
        screen_recording: false,
        accessibility: false,
        session_active: false,
        error: Some("本系统暂不支持被远程控制".into()),
    }
}
pub(super) fn request_permissions() -> Result<()> {
    bail!("本系统暂不支持被远程控制")
}
pub(super) fn displays() -> Result<Vec<RemoteDisplay>> {
    bail!("本系统暂不支持被远程控制")
}
pub(super) fn capture(_: &RemoteDisplay) -> Result<RgbaImage> {
    bail!("本系统暂不支持被远程控制")
}
pub(super) fn stop_capture() {}
pub(super) fn move_pointer(_: &mut Enigo, _: i32, _: i32) -> Result<()> {
    bail!("本系统暂不支持被远程控制")
}
pub(super) fn key(_: &str) -> Result<Key> {
    bail!("本系统暂不支持被远程控制")
}
