//! Local attachment access. UI callers identify recorded entries, never arbitrary paths.
use crate::{
    files,
    model::{Direction, EntryKind, TransferRecord, TransferState},
    service::Service,
    storage::Store,
};
use anyhow::{ensure, Context, Result};
use image::{ImageReader, Limits};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    io::{BufReader, Seek},
    path::PathBuf,
    sync::Arc,
};
use tauri::{Manager, State};
use tauri_plugin_opener::OpenerExt;

#[derive(Clone, Debug, Serialize)]
pub struct AttachmentView {
    pub entry_id: String,
    pub name: String,
    pub kind: String,
    pub path: Option<String>,
    pub thumbnail_path: Option<String>,
    pub available: bool,
    pub error: Option<String>,
}

pub(crate) fn main_window(window: &tauri::WebviewWindow) -> Result<()> {
    ensure!(window.label() == "main", "请在主窗口访问聊天附件");
    Ok(())
}

fn attachment_kind(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" | "jpg" | "jpeg" | "gif" | "webp" => "image",
        "mp3" | "wav" | "ogg" | "m4a" | "aac" | "flac" | "opus" => "audio",
        "mp4" | "m4v" | "mov" | "webm" | "ogv" => "video",
        _ => "file",
    }
}

/// Returns only a regular, local file belonging to an existing visible task.
/// Partial received files and replaced symlinks must never become media URLs.
pub(crate) fn resolve_attachment(store: &Store, task_id: &str, entry_id: &str) -> Result<PathBuf> {
    files::valid_id(task_id)?;
    files::valid_id(entry_id)?;
    ensure!(!store.history_meta(task_id)?.hidden, "这条历史记录已清除");
    let task: TransferRecord = store
        .get(&format!("task:{task_id}"))?
        .context("传输记录不存在")?;
    let entry = task
        .manifest
        .entries
        .iter()
        .find(|entry| entry.id == entry_id)
        .context("附件不存在")?;
    ensure!(
        entry.kind == EntryKind::File,
        "此条目是文件夹，请查看文件清单"
    );
    files::validate_relative_path(&entry.relative_path)?;
    let (path, base) = match task.direction {
        Direction::Send => (
            PathBuf::from(
                task.source_paths
                    .get(entry_id)
                    .context("源文件位置未记录")?,
            ),
            None,
        ),
        Direction::Receive => {
            ensure!(
                task.state == TransferState::Completed,
                "文件尚未完成接收与校验"
            );
            ensure!(
                task.published_files.contains(&entry.id),
                "附件尚未完成校验与发布"
            );
            let recorded = PathBuf::from(task.target_dir.context("接收位置未记录")?);
            ensure!(recorded.is_absolute(), "接收位置不是绝对路径");
            // Check the stored path before canonicalizing: otherwise a replaced
            // task root (or any ancestor) could silently become a different root.
            for ancestor in recorded.ancestors() {
                let metadata = std::fs::symlink_metadata(ancestor)
                    .context("接收文件夹已移动、删除或不可读")?;
                ensure!(
                    metadata.is_dir() && !files::is_link(&metadata),
                    "接收目录已被链接替换"
                );
            }
            let base = recorded.canonicalize().context("接收文件夹已移动或删除")?;
            ensure!(base == recorded, "接收目录位置已变化");
            let planned = task.target_paths.get(entry_id).map(PathBuf::from);
            let receipted = task
                .remote_receipt
                .as_ref()
                .and_then(|receipt| receipt.files.iter().find(|file| file.file_id == entry_id))
                .map(|file| PathBuf::from(&file.absolute_path));
            let actual = match (planned, receipted) {
                (Some(planned), Some(receipted)) => {
                    ensure!(planned == receipted, "附件路径与接收校验收据不一致");
                    planned
                }
                (Some(planned), None) => planned,
                (None, Some(receipted)) => receipted,
                // Existing pre-receipt tasks used only the manifest path.
                (None, None) => base.join(&entry.relative_path),
            };
            ensure!(
                actual.is_absolute() && actual.starts_with(&base),
                "附件超出接收目录"
            );
            (actual, Some(base))
        }
    };
    // Store paths are canonical when the manifest is created. Re-resolving must
    // not silently follow a replacement link into a different directory.
    let canonical = path
        .canonicalize()
        .context("本地文件已移动、删除或不可读")?;
    ensure!(
        canonical == path,
        "附件路径已被链接替换，请在系统文件管理器中检查"
    );
    if let Some(base) = base {
        ensure!(canonical.starts_with(base), "附件超出接收目录");
    }
    let file = files::open_regular(&canonical, false, false)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "附件不是普通文件");
    ensure!(
        metadata.len() == entry.size,
        "本地文件内容已变化，请使用系统文件管理器检查"
    );
    Ok(canonical)
}

fn make_thumbnail(store: &Store, path: &std::path::Path) -> Result<PathBuf> {
    let mut file = files::open_regular(path, false, false)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.len() <= 128 * 1024 * 1024,
        "图片过大，请使用系统应用打开"
    );
    let key = format!(
        "{}:{}:{:?}",
        path.display(),
        metadata.len(),
        metadata.modified()?
    );
    let cache = store.root.join("media-thumbnails");
    std::fs::create_dir_all(&cache)?;
    ensure!(cache.canonicalize()? == cache, "预览缓存目录不能是链接");
    let target = cache.join(format!(
        "{}.png",
        hex::encode(Sha256::digest(key.as_bytes()))
    ));
    if target.exists() {
        files::open_regular(&target, false, false)?;
        return Ok(target);
    }
    let (width, height) = ImageReader::new(BufReader::new(file.try_clone()?))
        .with_guessed_format()?
        .into_dimensions()
        .context("图片格式不支持或图片已损坏")?;
    ensure!(
        u64::from(width) * u64::from(height) <= 64 * 1024 * 1024,
        "图片像素过多，请使用系统应用打开"
    );
    file.rewind()?;
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().context("图片格式不支持或图片已损坏")?;
    let thumbnail = decoded.thumbnail(480, 360);
    let temporary = cache.join(format!("{}.png", uuid::Uuid::new_v4()));
    let write = (|| -> Result<()> {
        let mut output = files::open_regular(&temporary, true, true)?;
        thumbnail.write_to(&mut output, image::ImageFormat::Png)?;
        output.sync_all()?;
        std::fs::rename(&temporary, &target)?;
        Ok(())
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    write?;
    Ok(target)
}

fn describe_attachment(store: &Store, task_id: &str, entry_id: &str) -> Result<AttachmentView> {
    files::valid_id(task_id)?;
    files::valid_id(entry_id)?;
    ensure!(!store.history_meta(task_id)?.hidden, "这条历史记录已清除");
    let task: TransferRecord = store
        .get(&format!("task:{task_id}"))?
        .context("传输记录不存在")?;
    let entry = task
        .manifest
        .entries
        .iter()
        .find(|entry| entry.id == entry_id)
        .context("附件不存在")?;
    let mut view = AttachmentView {
        entry_id: entry.id.clone(),
        name: entry.relative_path.clone(),
        kind: attachment_kind(&entry.relative_path).into(),
        path: None,
        thumbnail_path: None,
        available: false,
        error: None,
    };
    match resolve_attachment(store, task_id, entry_id) {
        Ok(path) => {
            view.available = true;
            if view.kind != "file" {
                if view.kind == "image" {
                    match make_thumbnail(store, &path) {
                        Ok(thumbnail) => {
                            view.thumbnail_path = Some(thumbnail.to_string_lossy().into_owned())
                        }
                        Err(error) => {
                            view.kind = "file".into();
                            view.error = Some(error.to_string());
                        }
                    }
                }
                if view.kind != "file" {
                    view.path = Some(path.to_string_lossy().into_owned());
                }
            }
        }
        Err(error) => view.error = Some(error.to_string()),
    }
    Ok(view)
}

#[tauri::command]
pub async fn get_attachment(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: State<'_, Arc<Service>>,
    task_id: String,
    entry_id: String,
) -> Result<AttachmentView, String> {
    main_window(&window).map_err(|error| error.to_string())?;
    let store = service.store.clone();
    let view = tauri::async_runtime::spawn_blocking(move || {
        describe_attachment(&store, &task_id, &entry_id)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    for path in [&view.path, &view.thumbnail_path].into_iter().flatten() {
        app.asset_protocol_scope()
            .allow_file(path)
            .map_err(|error| error.to_string())?;
    }
    Ok(view)
}

#[tauri::command]
pub fn open_attachment(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    service: State<'_, Arc<Service>>,
    task_id: String,
    entry_id: String,
    reveal: bool,
) -> Result<(), String> {
    main_window(&window).map_err(|error| error.to_string())?;
    let path = resolve_attachment(&service.store, &task_id, &entry_id)
        .map_err(|error| error.to_string())?;
    if reveal {
        app.opener().reveal_item_in_dir(path)
    } else {
        app.opener()
            .open_path(path.to_string_lossy().into_owned(), None::<&str>)
    }
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PeerEndpoint;
    use std::collections::BTreeMap;

    fn fixture() -> (tempfile::TempDir, Store, TransferRecord) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.txt");
        std::fs::write(&source, "hello").unwrap();
        let prepared = files::prepare(vec![source.to_string_lossy().into_owned()]).unwrap();
        let store = Store::new(&root.path().join("state")).unwrap();
        let task = TransferRecord {
            id: prepared.manifest.id.clone(),
            direction: Direction::Send,
            state: TransferState::Completed,
            manifest: prepared.manifest,
            peer: PeerEndpoint {
                address: "127.0.0.1:39871".into(),
                device_id: "a".repeat(64),
                fingerprint: "a".repeat(64),
                device_name: "Peer".into(),
            },
            source_paths: prepared.source_paths,
            target_dir: None,
            options: Default::default(),
            target_paths: Default::default(),
            remote_receipt: None,
            remote_partial_directory: None,
            completed_chunks: vec![],
            published_files: vec![],
            completed_bytes: 5,
            created_at: 1,
            error: None,
        };
        store.put_task(&task).unwrap();
        (root, store, task)
    }

    #[test]
    fn recorded_file_only_and_missing_file_keeps_description() {
        let (_root, store, task) = fixture();
        let entry = &task.manifest.entries[0];
        let path = resolve_attachment(&store, &task.id, &entry.id).unwrap();
        assert!(resolve_attachment(&store, &task.id, &uuid::Uuid::new_v4().to_string()).is_err());
        assert!(resolve_attachment(&store, "../../escape", &entry.id).is_err());
        std::fs::remove_file(path).unwrap();
        let view = describe_attachment(&store, &task.id, &entry.id).unwrap();
        assert!(!view.available);
        assert_eq!(view.name, "source.txt");
        assert!(view.error.is_some());
    }

    #[test]
    fn receiver_requires_completed_published_file() {
        let (root, store, mut task) = fixture();
        task.direction = Direction::Receive;
        task.source_paths = BTreeMap::new();
        task.target_dir = Some(
            root.path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        task.state = TransferState::Transferring;
        store.put_task(&task).unwrap();
        let id = &task.manifest.entries[0].id;
        assert!(resolve_attachment(&store, &task.id, id).is_err());
        task.state = TransferState::Completed;
        task.published_files.push(id.clone());
        store.put_task(&task).unwrap();
        assert!(resolve_attachment(&store, &task.id, id).is_ok());
    }

    #[test]
    fn completed_receiver_still_requires_published_entry() {
        let (root, store, mut task) = fixture();
        task.direction = Direction::Receive;
        task.source_paths.clear();
        task.target_dir = Some(
            root.path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        assert_eq!(task.state, TransferState::Completed);
        store.put_task(&task).unwrap();
        assert!(resolve_attachment(&store, &task.id, &task.manifest.entries[0].id).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn replaced_receive_root_and_ancestor_are_rejected() {
        for replace_ancestor in [false, true] {
            let (root, store, mut task) = fixture();
            let base = root.path().canonicalize().unwrap();
            let container = base.join("container");
            let target = container.join("received");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("source.txt"), "hello").unwrap();
            task.direction = Direction::Receive;
            task.source_paths.clear();
            task.target_dir = Some(target.to_string_lossy().into_owned());
            let entry_id = task.manifest.entries[0].id.clone();
            task.published_files.push(entry_id.clone());
            store.put_task(&task).unwrap();
            assert!(resolve_attachment(&store, &task.id, &entry_id).is_ok());
            let redirected = base.join("redirected");
            if replace_ancestor {
                std::fs::rename(&container, &redirected).unwrap();
                std::os::unix::fs::symlink(&redirected, &container).unwrap();
            } else {
                std::fs::rename(&target, &redirected).unwrap();
                std::os::unix::fs::symlink(&redirected, &target).unwrap();
            }
            assert!(resolve_attachment(&store, &task.id, &entry_id).is_err());
        }
    }

    #[test]
    fn renamed_receive_attachment_uses_actual_path_not_equal_length_original() {
        let (root, store, mut task) = fixture();
        let base = root.path().canonicalize().unwrap();
        let original = base.join("source.txt");
        let renamed = base.join("source (1).txt");
        std::fs::write(&original, b"world").unwrap();
        std::fs::write(&renamed, b"hello").unwrap();
        let entry_id = task.manifest.entries[0].id.clone();
        task.direction = Direction::Receive;
        task.source_paths.clear();
        task.target_dir = Some(base.to_string_lossy().into_owned());
        task.published_files.push(entry_id.clone());
        task.target_paths
            .insert(entry_id.clone(), renamed.to_string_lossy().into_owned());
        store.put_task(&task).unwrap();
        let resolved = resolve_attachment(&store, &task.id, &entry_id).unwrap();
        assert_eq!(resolved, renamed);
        assert_eq!(std::fs::read(resolved).unwrap(), b"hello");
        assert_eq!(std::fs::read(original).unwrap(), b"world");
    }

    #[test]
    fn renamed_receive_attachment_cannot_escape_recorded_destination() {
        let (root, store, mut task) = fixture();
        let base = root.path().canonicalize().unwrap();
        let target = base.join("received");
        std::fs::create_dir(&target).unwrap();
        let entry_id = task.manifest.entries[0].id.clone();
        task.direction = Direction::Receive;
        task.source_paths.clear();
        task.target_dir = Some(target.to_string_lossy().into_owned());
        task.published_files.push(entry_id.clone());
        task.target_paths.insert(
            entry_id.clone(),
            base.join("source.txt").to_string_lossy().into_owned(),
        );
        store.put_task(&task).unwrap();
        assert!(resolve_attachment(&store, &task.id, &entry_id)
            .unwrap_err()
            .to_string()
            .contains("超出接收目录"));
    }

    #[test]
    fn active_content_is_not_embedded() {
        assert_eq!(attachment_kind("preview.HTML"), "file");
        assert_eq!(attachment_kind("drawing.svg"), "file");
        assert_eq!(attachment_kind("photo.PNG"), "image");
    }

    #[test]
    fn replaced_contents_do_not_preview_as_original_attachment() {
        let (_root, store, task) = fixture();
        let entry = &task.manifest.entries[0];
        let path = resolve_attachment(&store, &task.id, &entry.id).unwrap();
        std::fs::write(path, "changed content").unwrap();
        assert!(resolve_attachment(&store, &task.id, &entry.id).is_err());
    }

    #[test]
    fn hidden_history_is_not_readable_and_thumbnail_is_bounded() {
        let (root, store, task) = fixture();
        store
            .clear_history(Some(std::slice::from_ref(&task.id)))
            .unwrap();
        assert!(resolve_attachment(&store, &task.id, &task.manifest.entries[0].id).is_err());
        let source = root.path().canonicalize().unwrap().join("large.png");
        image::RgbaImage::new(960, 720).save(&source).unwrap();
        let thumbnail = make_thumbnail(&store, &source).unwrap();
        assert_eq!(image::image_dimensions(&thumbnail).unwrap(), (480, 360));
        assert_eq!(make_thumbnail(&store, &source).unwrap(), thumbnail);
    }

    #[cfg(unix)]
    #[test]
    fn replaced_symlink_is_rejected() {
        let (root, store, task) = fixture();
        let entry = &task.manifest.entries[0];
        let path = resolve_attachment(&store, &task.id, &entry.id).unwrap();
        let other = root.path().join("other.txt");
        std::fs::write(&other, "private").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(other, path).unwrap();
        assert!(resolve_attachment(&store, &task.id, &entry.id).is_err());
    }
}
