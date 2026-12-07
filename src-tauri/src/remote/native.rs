//! Capture and legacy clipboard objects stay on one worker. Windows input has
//! independent owned-input ledgers and watchdogs; UI Automation runs in a bounded
//! helper process, so neither capture nor a hung provider can strand held input.

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, RgbaImage};

use crate::remote::types::{
    CapturedFrame, DesktopBackend, PermissionStatus, RemoteDisplay, RemoteInput,
    MAX_CLIPBOARD_BYTES,
};

#[cfg(target_os = "macos")]
#[path = "native/macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "native/windows.rs"]
mod platform;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[path = "native/unsupported.rs"]
mod platform;

mod operations;

pub fn execute_native_operation(
    action: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value> {
    operations::execute(action, args)
}

/// Cancels pending native composite inputs and asks the independent watchdog
/// to release only keys/buttons owned by the composite-operation lane.
pub fn cancel_native_operations() {
    operations::cancel();
}

/// Reads the composite lane's release evidence without sending more input or
/// consulting the desktop/session APIs. Call after cancellation while the
/// caller still excludes a new lease.
pub fn cancellation_status() -> Option<bool> {
    operations::cancellation_status()
}

pub fn physical_input_revision() -> Option<u64> {
    operations::physical_input_revision()
}

pub fn manual_release_revision() -> u64 {
    operations::manual_release_revision()
}

pub fn acknowledge_manual_release(revision: u64) {
    operations::acknowledge_manual_release(revision);
}

const RPC_TIMEOUT: Duration = Duration::from_secs(12);
const CAPTURE_IDLE: Duration = Duration::from_secs(2);

type Reply<T> = mpsc::Sender<Result<T>>;

enum Request {
    Displays(Reply<Vec<RemoteDisplay>>),
    Capture(RemoteDisplay, Reply<CapturedFrame>),
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Input(RemoteInput, RemoteDisplay, Reply<()>),
    ClipboardGet(Reply<String>),
    ClipboardSet(String, Reply<()>),
    EndSession,
}

struct QueuedRequest {
    generation: u64,
    deadline: Instant,
    request: Request,
}

impl Request {
    fn reject(self) {
        let error = || anyhow!("远程桌面操作已取消或超时");
        match self {
            Self::Displays(reply) => {
                let _ = reply.send(Err(error()));
            }
            Self::Capture(_, reply) => {
                let _ = reply.send(Err(error()));
            }
            Self::Input(_, _, reply) | Self::ClipboardSet(_, reply) => {
                let _ = reply.send(Err(error()));
            }
            Self::ClipboardGet(reply) => {
                let _ = reply.send(Err(error()));
            }
            Self::EndSession => {}
        }
    }
}

struct NativeDesktop {
    sender: mpsc::SyncSender<QueuedRequest>,
    cleanup: mpsc::Sender<Reply<()>>,
    generation: Arc<AtomicU64>,
}

pub fn create() -> Arc<dyn DesktopBackend> {
    let (sender, receiver) = mpsc::sync_channel(32);
    let (cleanup, cleanup_receiver) = mpsc::channel();
    let generation = Arc::new(AtomicU64::new(0));
    let worker_generation = generation.clone();
    // If thread creation fails the disconnected channel reports a normal backend
    // error; it must not prevent the existing file transfer application starting.
    let _ = thread::Builder::new()
        .name("filemaster-remote-desktop".into())
        .spawn(move || Worker::new().run(receiver, cleanup_receiver, worker_generation));
    Arc::new(NativeDesktop {
        sender,
        cleanup,
        generation,
    })
}

impl NativeDesktop {
    fn call<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.sender
            .try_send(QueuedRequest {
                generation: self.generation.load(Ordering::Acquire),
                deadline: Instant::now() + RPC_TIMEOUT,
                request: request(tx),
            })
            .map_err(|_| anyhow!("远程桌面服务繁忙或已停止"))?;
        rx.recv_timeout(RPC_TIMEOUT)
            .context("远程桌面操作超时或服务已停止")?
    }
}

impl DesktopBackend for NativeDesktop {
    fn acknowledge_manual_release(&self, revision: u64) {
        acknowledge_manual_release(revision);
    }

    fn manual_release_revision(&self) -> u64 {
        manual_release_revision()
    }

    fn physical_input_revision(&self) -> Option<u64> {
        physical_input_revision()
    }

    fn operation(&self, action: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
        execute_native_operation(action, args)
    }

    fn cancel_operations(&self) {
        cancel_native_operations();
    }

    fn cancellation_status(&self) -> Option<bool> {
        cancellation_status()
    }

    fn cancellation_revision(&self) -> Option<u64> {
        operations::cancellation_revision()
    }

    fn permissions(&self) -> PermissionStatus {
        platform::permissions()
    }

    fn request_permissions(&self) -> Result<()> {
        platform::request_permissions()
    }

    fn displays(&self) -> Result<Vec<RemoteDisplay>> {
        self.call(Request::Displays)
    }

    fn capture(&self, display: &RemoteDisplay) -> Result<CapturedFrame> {
        self.call(|reply| Request::Capture(display.clone(), reply))
    }

    fn input(&self, input: &RemoteInput, display: &RemoteDisplay) -> Result<()> {
        #[cfg(target_os = "windows")]
        return operations::legacy_input(input, display);
        #[cfg(not(target_os = "windows"))]
        self.call(|reply| Request::Input(input.clone(), display.clone(), reply))
    }

    fn release_all(&self) {
        // Windows owned-input cleanup is independent of capture worker progress.
        cancel_native_operations();
        #[cfg(target_os = "windows")]
        operations::legacy_release_all();
        // Invalidate queued native work immediately, even when its queue is full.
        // This is a wakeup only: the worker checks the generation on every request
        // and at least every 250 ms while idle.
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        // A separate cleanup mailbox cannot be crowded out by pointer events.
        // Wait for the worker's acknowledgement before app exit/display changes.
        let (acknowledge, completed) = mpsc::channel();
        if self.cleanup.send(acknowledge).is_err() {
            return;
        }
        let _ = self.sender.try_send(QueuedRequest {
            generation,
            deadline: Instant::now() + RPC_TIMEOUT,
            request: Request::EndSession,
        });
        let _ = completed.recv_timeout(RPC_TIMEOUT);
    }

    fn clipboard_get(&self) -> Result<String> {
        self.call(Request::ClipboardGet)
    }

    fn clipboard_set(&self, text: &str) -> Result<()> {
        check_clipboard_text(text)?;
        self.call(|reply| Request::ClipboardSet(text.into(), reply))
    }
}

struct Worker {
    enigo: Option<Enigo>,
    clipboard: Option<arboard::Clipboard>,
    keys: BTreeSet<String>,
    buttons: BTreeSet<String>,
    last_capture: Option<Instant>,
}

impl Worker {
    fn new() -> Self {
        platform::initialize_thread();
        Self {
            enigo: None,
            clipboard: None,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            last_capture: None,
        }
    }

    fn run(
        mut self,
        receiver: mpsc::Receiver<QueuedRequest>,
        cleanup: mpsc::Receiver<Reply<()>>,
        generation: Arc<AtomicU64>,
    ) {
        let mut active_generation = generation.load(Ordering::Acquire);
        loop {
            self.complete_cleanup(&cleanup);
            let pending = receiver.recv_timeout(Duration::from_millis(250));
            self.complete_cleanup(&cleanup);
            let current_generation = generation.load(Ordering::Acquire);
            if active_generation != current_generation {
                self.end_session();
                active_generation = current_generation;
            }
            let request = match pending {
                Ok(queued)
                    if queued.generation == current_generation
                        && queued.deadline >= Instant::now() =>
                {
                    Some(queued.request)
                }
                Ok(queued) => {
                    queued.request.reject();
                    None
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => None,
            };
            match request {
                Some(Request::Displays(reply)) => {
                    let _ = reply.send(platform::displays());
                }
                Some(Request::Capture(display, reply)) => {
                    let result = self.capture(&display);
                    let cancelled = generation.load(Ordering::Acquire) != active_generation;
                    if cancelled {
                        self.end_session();
                    }
                    // A capture failure belongs to one display. Its native
                    // stream handles recovery; retain other displays and input.
                    let _ = reply.send(if cancelled {
                        Err(anyhow!("远程会话已结束"))
                    } else {
                        result
                    });
                }
                Some(Request::Input(input, display, reply)) => {
                    // The session manager owns per-participant key/button
                    // cleanup. A single failed input cannot release other users.
                    let result = self.input(&input, &display);
                    let _ = reply.send(result);
                }
                Some(Request::ClipboardGet(reply)) => {
                    let result = self.clipboard_get();
                    let _ = reply.send(result);
                }
                Some(Request::ClipboardSet(text, reply)) => {
                    let result = self.clipboard_set(text);
                    let _ = reply.send(result);
                }
                Some(Request::EndSession) | None => {}
            }
            if self
                .last_capture
                .is_some_and(|last| last.elapsed() > CAPTURE_IDLE)
            {
                self.stop_capture();
            }
        }
        self.end_session();
        self.complete_cleanup(&cleanup);
    }

    fn complete_cleanup(&mut self, cleanup: &mpsc::Receiver<Reply<()>>) {
        let waiting: Vec<_> = cleanup.try_iter().collect();
        if !waiting.is_empty() {
            self.end_session();
            for reply in waiting {
                let _ = reply.send(Ok(()));
            }
        }
    }

    fn ready(&self) -> Result<()> {
        let status = platform::permissions();
        if !status.supported
            || !status.screen_recording
            || !status.accessibility
            || !status.session_active
        {
            bail!(status
                .error
                .unwrap_or_else(|| "远端桌面当前不可控制".into()));
        }
        Ok(())
    }

    fn capture(&mut self, display: &RemoteDisplay) -> Result<CapturedFrame> {
        self.ready()?;
        let current = current_display(display)?;
        let frame = platform::capture(&current)?;
        let encoded = encode_frame(frame)?;
        self.last_capture = Some(Instant::now());
        Ok(encoded)
    }

    fn enigo(&mut self) -> Result<&mut Enigo> {
        if self.enigo.is_none() {
            self.enigo = Some(
                Enigo::new(&Settings {
                    open_prompt_to_get_permissions: false,
                    release_keys_when_dropped: true,
                    ..Settings::default()
                })
                .map_err(|error| anyhow!("无法初始化远程输入：{error}"))?,
            );
        }
        Ok(self.enigo.as_mut().expect("initialized above"))
    }

    fn input(&mut self, input: &RemoteInput, display: &RemoteDisplay) -> Result<()> {
        input.validate()?;
        if matches!(input, RemoteInput::ReleaseAll) {
            self.release_inputs();
            return Ok(());
        }
        self.ready()?;
        match input {
            RemoteInput::PointerMove { x, y } => {
                let display = current_display(display)?;
                let (x, y) = pointer_position(&display, *x, *y)?;
                platform::move_pointer(self.enigo()?, x, y)?;
            }
            RemoteInput::PointerButton { button, down } => {
                let native = mouse_button(button)?;
                self.enigo()?.button(native, direction(*down))?;
                if *down {
                    self.buttons.insert(button.clone());
                } else {
                    self.buttons.remove(button);
                }
            }
            RemoteInput::Scroll { x, y } => {
                if x.unsigned_abs() > 100 || y.unsigned_abs() > 100 {
                    bail!("滚轮步数超出范围");
                }
                let enigo = self.enigo()?;
                if *x != 0 {
                    enigo.scroll(*x, Axis::Horizontal)?;
                }
                if *y != 0 {
                    enigo.scroll(*y, Axis::Vertical)?;
                }
            }
            RemoteInput::Key { code, down } => {
                let key = platform::key(code)?;
                // Enigo stores every Press in its held list. Release before a
                // repeated keydown so autorepeat cannot grow that list forever.
                if *down && self.keys.contains(code) {
                    self.enigo()?.key(key, Direction::Release)?;
                }
                self.enigo()?.key(key, direction(*down))?;
                if *down {
                    self.keys.insert(code.clone());
                } else {
                    self.keys.remove(code);
                }
            }
            RemoteInput::Paste => {
                self.release_inputs();
                let modifier = if cfg!(target_os = "macos") {
                    Key::Meta
                } else {
                    Key::Control
                };
                let paste_key = platform::key("KeyV")?;
                let enigo = self.enigo()?;
                enigo.key(modifier, Direction::Press)?;
                let pasted = enigo.key(paste_key, Direction::Click);
                let released = enigo.key(modifier, Direction::Release);
                pasted?;
                released?;
            }
            RemoteInput::ReleaseAll => unreachable!(),
        }
        Ok(())
    }

    fn release_inputs(&mut self) {
        if let Some(enigo) = self.enigo.as_mut() {
            for code in &self.keys {
                if let Ok(key) = platform::key(code) {
                    let _ = enigo.key(key, Direction::Release);
                }
            }
            for button in &self.buttons {
                if let Ok(button) = mouse_button(button) {
                    let _ = enigo.button(button, Direction::Release);
                }
            }
        }
        self.keys.clear();
        self.buttons.clear();
    }

    fn end_session(&mut self) {
        self.release_inputs();
        self.enigo = None;
        self.stop_capture();
    }

    fn stop_capture(&mut self) {
        // Capture lifetime is independent of held inputs: slow frame consumers
        // or a removed monitor must not silently release another participant.
        self.last_capture = None;
        platform::stop_capture();
    }

    fn clipboard(&mut self) -> Result<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = Some(arboard::Clipboard::new().context("无法打开文字剪贴板")?);
        }
        Ok(self.clipboard.as_mut().expect("initialized above"))
    }

    fn clipboard_get(&mut self) -> Result<String> {
        self.ready()?;
        let text = self
            .clipboard()?
            .get_text()
            .context("剪贴板中没有可读取的文字")?;
        check_clipboard_text(&text)?;
        Ok(text)
    }

    fn clipboard_set(&mut self, text: String) -> Result<()> {
        self.ready()?;
        check_clipboard_text(&text)?;
        self.clipboard()?
            .set_text(text)
            .context("无法写入文字剪贴板")
    }
}

fn current_display(expected: &RemoteDisplay) -> Result<RemoteDisplay> {
    let current = platform::displays()?
        .into_iter()
        .find(|display| display.id == expected.id)
        .context("显示器已断开，请重新连接")?;
    if (current.x, current.y, current.width, current.height)
        != (expected.x, expected.y, expected.width, expected.height)
    {
        bail!("显示器布局已改变，请重新连接");
    }
    Ok(current)
}

fn pointer_position(display: &RemoteDisplay, x: f64, y: f64) -> Result<(i32, i32)> {
    if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        bail!("鼠标坐标必须位于显示器内");
    }
    if display.width == 0 || display.height == 0 {
        bail!("显示器尺寸无效");
    }
    let px = i64::from(display.x) + (x * f64::from(display.width - 1)).round() as i64;
    let py = i64::from(display.y) + (y * f64::from(display.height - 1)).round() as i64;
    Ok((i32::try_from(px)?, i32::try_from(py)?))
}

fn encode_frame(frame: RgbaImage) -> Result<CapturedFrame> {
    if frame.width() == 0 || frame.height() == 0 {
        bail!("屏幕捕获返回了空画面");
    }
    let (width, height) = frame_size(frame.width(), frame.height());
    let frame = if (width, height) != frame.dimensions() {
        image::imageops::resize(&frame, width, height, FilterType::Triangle)
    } else {
        frame
    };
    let rgb = image::DynamicImage::ImageRgba8(frame).to_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 70).encode_image(&rgb)?;
    Ok(CapturedFrame {
        jpeg,
        width,
        height,
    })
}

fn frame_size(width: u32, height: u32) -> (u32, u32) {
    let ratio = (1920.0 / f64::from(width))
        .min(1080.0 / f64::from(height))
        .min(1.0);
    (
        (f64::from(width) * ratio).floor().max(1.0) as u32,
        (f64::from(height) * ratio).floor().max(1.0) as u32,
    )
}

fn check_clipboard_text(text: &str) -> Result<()> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        bail!("文字剪贴板最多支持 64 KiB");
    }
    if text.contains('\0') {
        bail!("文字剪贴板不能包含 NUL 字符");
    }
    Ok(())
}

fn direction(down: bool) -> Direction {
    if down {
        Direction::Press
    } else {
        Direction::Release
    }
}

fn mouse_button(button: &str) -> Result<Button> {
    Ok(match button {
        "left" => Button::Left,
        "right" => Button::Right,
        "middle" => Button::Middle,
        "back" => Button::Back,
        "forward" => Button::Forward,
        _ => bail!("不支持的鼠标按钮"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_cleanup_preserves_held_inputs_until_explicit_session_cleanup() {
        let mut worker = Worker {
            enigo: None,
            clipboard: None,
            keys: BTreeSet::from(["ShiftLeft".into()]),
            buttons: BTreeSet::from(["left".into()]),
            last_capture: Some(Instant::now()),
        };
        worker.stop_capture();
        assert!(worker.last_capture.is_none());
        assert!(worker.keys.contains("ShiftLeft"));
        assert!(worker.buttons.contains("left"));
        worker.end_session();
        assert!(worker.keys.is_empty());
        assert!(worker.buttons.is_empty());
    }

    #[test]
    fn ending_session_waits_for_cleanup_even_when_event_queue_is_full() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        sender
            .send(QueuedRequest {
                generation: 0,
                deadline: Instant::now() + RPC_TIMEOUT,
                request: Request::EndSession,
            })
            .unwrap();
        let (cleanup, cleanup_receiver) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let backend = NativeDesktop {
            sender,
            cleanup,
            generation: generation.clone(),
        };
        let (finished, completion) = mpsc::channel();
        let thread = thread::spawn(move || {
            backend.release_all();
            finished.send(()).unwrap();
        });
        let acknowledgement = cleanup_receiver
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(generation.load(Ordering::Acquire), 1);
        assert!(
            completion.try_recv().is_err(),
            "release_all returned before native cleanup"
        );
        acknowledgement.send(Ok(())).unwrap();
        completion.recv_timeout(Duration::from_secs(2)).unwrap();
        thread.join().unwrap();
    }

    fn display() -> RemoteDisplay {
        RemoteDisplay {
            id: "1".into(),
            name: "test".into(),
            x: -1920,
            y: -100,
            width: 1920,
            height: 1080,
            scale_factor: 2.0,
            is_primary: false,
        }
    }

    #[test]
    fn normalized_coordinates_cover_negative_monitor_bounds() {
        assert_eq!(
            pointer_position(&display(), 0.0, 0.0).unwrap(),
            (-1920, -100)
        );
        assert_eq!(pointer_position(&display(), 1.0, 1.0).unwrap(), (-1, 979));
        assert_eq!(pointer_position(&display(), 0.5, 0.5).unwrap(), (-960, 440));
        for coordinate in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            assert!(pointer_position(&display(), coordinate, 0.5).is_err());
        }
    }

    #[test]
    fn encoding_preserves_aspect_ratio_and_produces_jpeg() {
        assert_eq!(frame_size(3840, 2160), (1920, 1080));
        assert_eq!(frame_size(1080, 1920), (607, 1080));
        assert_eq!(frame_size(640, 480), (640, 480));
        let result = encode_frame(RgbaImage::from_pixel(
            20,
            10,
            image::Rgba([50, 100, 200, 255]),
        ))
        .unwrap();
        let decoded = image::load_from_memory(&result.jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (20, 10));
    }

    #[test]
    fn clipboard_retains_unicode_and_rejects_unrepresentable_text() {
        assert!(check_clipboard_text("中文🙂\nsecond\tline").is_ok());
        assert!(check_clipboard_text("a\0b").is_err());
        assert!(check_clipboard_text(&"x".repeat(MAX_CLIPBOARD_BYTES + 1)).is_err());
    }
}
