pub(crate) mod guarded;
use crate::model::*;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

pub const PARTIALS_DIR: &str = ".filemaster-partials";

pub fn is_link(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

pub fn valid_id(id: &str) -> Result<()> {
    let uuid = Uuid::parse_str(id).context("任务或文件 ID 无效")?;
    ensure!(uuid.to_string() == id, "任务或文件 ID 必须是规范 UUID");
    Ok(())
}

fn path_key(path: &str) -> String {
    path.nfc().collect::<String>().to_lowercase()
}

pub fn validate_relative_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && !path.starts_with('/') && !path.ends_with('/'),
        "路径为空或为绝对路径"
    );
    ensure!(
        path.encode_utf16().count() <= 240,
        "相对路径超过跨平台长度限制 (240)"
    );
    for component in path.split('/') {
        ensure!(
            !component.is_empty() && component != "." && component != "..",
            "路径含越界或空目录分量"
        );
        ensure!(
            !component.ends_with('.') && !component.ends_with(' '),
            "名称不能以空格或点结尾"
        );
        ensure!(
            component.len() <= 255 && component.encode_utf16().count() <= 255,
            "名称超过文件系统长度限制"
        );
        ensure!(
            !component
                .chars()
                .any(|c| c.is_control() || "<>:\"\\|?*".contains(c)),
            "名称含 Windows 不支持的字符"
        );
        let name = component.split('.').next().unwrap_or("").to_uppercase();
        let numbered_device = name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
            .map(|n| ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&n))
            .unwrap_or(false);
        ensure!(
            !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&name.as_str())
                && !numbered_device,
            "名称为 Windows 保留设备名"
        );
        ensure!(
            path_key(component) != PARTIALS_DIR,
            "名称与 FileMaster 临时目录冲突"
        );
    }
    Ok(())
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn validate_manifest(manifest: &TransferManifest) -> Result<()> {
    valid_id(&manifest.id)?;
    ensure!(manifest.chunk_size == CHUNK_SIZE, "分块大小与协议不一致");
    ensure!(
        !manifest.entries.is_empty() && manifest.entries.len() <= 100_000,
        "文件清单为空或超过 100000 项"
    );
    let mut ids = HashSet::new();
    let mut paths = HashMap::new();
    let mut total = 0u64;
    let mut errors = Vec::new();
    for entry in &manifest.entries {
        let result = (|| -> Result<()> {
            valid_id(&entry.id)?;
            ensure!(ids.insert(&entry.id), "文件 ID 重复");
            validate_relative_path(&entry.relative_path)?;
            ensure!(
                paths
                    .insert(path_key(&entry.relative_path), entry.kind)
                    .is_none(),
                "目标路径重复或大小写/Unicode 规范化冲突"
            );
            match entry.kind {
                EntryKind::Directory => ensure!(
                    entry.size == 0 && entry.sha256.is_none() && entry.chunk_hashes.is_empty(),
                    "目录不能包含文件数据"
                ),
                EntryKind::File => {
                    ensure!(
                        entry.sha256.as_deref().map(valid_hash).unwrap_or(false),
                        "整文件 SHA-256 无效"
                    );
                    let count = entry.size / CHUNK_SIZE + u64::from(entry.size % CHUNK_SIZE != 0);
                    ensure!(
                        count <= 2_000_000
                            && count == entry.chunk_hashes.len() as u64
                            && entry.chunk_hashes.iter().all(|h| valid_hash(h)),
                        "分块校验清单不完整"
                    );
                    total = total.checked_add(entry.size).context("总文件体积溢出")?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(format!("{}: {error}", entry.relative_path));
        }
    }
    for entry in &manifest.entries {
        let mut path = entry.relative_path.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            if paths.get(&path_key(parent)) != Some(&EntryKind::Directory) {
                errors.push(format!("{}: 缺少父目录或父路径是文件", entry.relative_path));
                break;
            }
            path = parent;
        }
    }
    if total != manifest.total_bytes {
        errors.push("清单总字节数不一致".into());
    }
    ensure!(
        errors.is_empty(),
        "文件清单检查失败：\n{}",
        errors.into_iter().take(100).collect::<Vec<_>>().join("\n")
    );
    ensure!(
        serde_json::to_vec(manifest)?.len() <= CHUNK_SIZE as usize,
        "文件清单超过 8 MiB，请分批发送"
    );
    Ok(())
}

pub fn open_regular(path: &Path, write: bool, create_new: bool) -> Result<File> {
    guarded::Parent::open(path)?.open_regular(write, create_new)
}

pub fn hash_file(path: &Path) -> Result<(u64, String, Vec<String>)> {
    // Compatibility helper for trusted local paths (for example /var on macOS).
    // Authorization-sensitive callers use hash_file_guarded directly.
    let parent = path
        .parent()
        .context("file parent missing")?
        .canonicalize()?;
    hash_file_guarded(&parent.join(path.file_name().context("file name missing")?))
}

pub fn hash_file_guarded(path: &Path) -> Result<(u64, String, Vec<String>)> {
    let mut file = open_regular(path, false, false)?;
    let before = file.metadata()?;
    let mut buffer = vec![0u8; before.len().min(CHUNK_SIZE) as usize];
    let mut whole = Sha256::new();
    let mut chunks = Vec::new();
    let mut total = 0;
    loop {
        let mut length = 0;
        while length < buffer.len() {
            let count = file.read(&mut buffer[length..])?;
            if count == 0 {
                break;
            }
            length += count;
        }
        if length == 0 {
            break;
        }
        whole.update(&buffer[..length]);
        chunks.push(hex::encode(Sha256::digest(&buffer[..length])));
        total += length as u64;
    }
    let after = file.metadata()?;
    ensure!(
        before.len() == total
            && after.len() == total
            && before.modified().ok() == after.modified().ok(),
        "扫描期间文件发生变化: {}",
        path.display()
    );
    let current = open_regular(path, false, false)?;
    ensure!(
        guarded::same_file(&file, &current)?,
        "result_unknown: file identity changed while hashing"
    );
    Ok((total, hex::encode(whole.finalize()), chunks))
}

pub fn prepare(paths: Vec<String>) -> Result<PreparedSelection> {
    prepare_with_progress(paths, |_, _| {})
}

pub fn prepare_with_progress(
    paths: Vec<String>,
    progress: impl Fn(u64, u64),
) -> Result<PreparedSelection> {
    prepare_guarded(paths, progress, false)
}

pub fn prepare_authorized(paths: Vec<String>, roots: &[String]) -> Result<PreparedSelection> {
    authorize_sources(&paths, roots)?;
    prepare_guarded(paths, |_, _| {}, true)
}

fn prepare_guarded(
    paths: Vec<String>,
    progress: impl Fn(u64, u64),
    strict: bool,
) -> Result<PreparedSelection> {
    ensure!(!paths.is_empty(), "请先选择文件或文件夹");
    let mut pending: Vec<(PathBuf, String, EntryKind, u64)> = Vec::new();
    let mut errors = Vec::new();
    let mut total = 0u64;
    for source in paths {
        let source = PathBuf::from(source);
        ensure!(!is_link(&std::fs::symlink_metadata(&source)?), "拒绝源链接");
        let source = if strict {
            source
        } else {
            source.canonicalize()?
        };
        let parent = source.parent().context("不能直接发送磁盘根目录")?;
        for item in walkdir::WalkDir::new(&source)
            .follow_links(false)
            .sort_by_file_name()
        {
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    errors.push(error.to_string());
                    continue;
                }
            };
            let metadata = std::fs::symlink_metadata(item.path())?;
            if is_link(&metadata) || (!metadata.is_file() && !metadata.is_dir()) {
                errors.push(format!(
                    "{}: 不支持链接、目录联接或特殊文件",
                    item.path().display()
                ));
                continue;
            }
            let relative = item
                .path()
                .strip_prefix(parent)?
                .components()
                .map(|part| part.as_os_str().to_str().context("文件名不是有效 Unicode"))
                .collect::<Result<Vec<_>>>()?
                .join("/");
            if let Err(error) = validate_relative_path(&relative) {
                errors.push(format!("{relative}: {error}"));
            }
            let size = if metadata.is_file() {
                metadata.len()
            } else {
                0
            };
            total = total.checked_add(size).context("总文件体积溢出")?;
            pending.push((
                item.path().to_owned(),
                relative,
                if metadata.is_dir() {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                },
                size,
            ));
            ensure!(pending.len() <= 100_000, "一次最多选择 100000 项");
        }
    }
    ensure!(
        errors.is_empty(),
        "无法发送所选内容：\n{}",
        errors.into_iter().take(100).collect::<Vec<_>>().join("\n")
    );
    let mut entries = Vec::new();
    let mut source_paths = BTreeMap::new();
    let mut done = 0;
    progress(0, total);
    for (path, relative_path, kind, size) in pending {
        let id = Uuid::new_v4().to_string();
        let (sha256, chunk_hashes) = if kind == EntryKind::File {
            let (current_size, digest, chunks) = hash_file_guarded(&path)?;
            ensure!(
                current_size == size,
                "扫描期间文件发生变化: {}",
                path.display()
            );
            source_paths.insert(
                id.clone(),
                path.canonicalize()?.to_string_lossy().into_owned(),
            );
            done += size;
            progress(done, total);
            (Some(digest), chunks)
        } else {
            (None, vec![])
        };
        entries.push(Entry {
            id,
            relative_path,
            kind,
            size,
            sha256,
            chunk_hashes,
        });
    }
    let manifest = TransferManifest {
        id: Uuid::new_v4().to_string(),
        entries,
        chunk_size: CHUNK_SIZE,
        total_bytes: total,
    };
    validate_manifest(&manifest)?;
    Ok(PreparedSelection {
        manifest,
        source_paths,
    })
}

pub fn verify_sources(selection: &PreparedSelection) -> Result<()> {
    validate_manifest(&selection.manifest)?;
    for entry in selection
        .manifest
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
    {
        let path = selection
            .source_paths
            .get(&entry.id)
            .context("源文件路径丢失")?;
        let (size, hash, chunks) = hash_file_guarded(Path::new(path))?;
        ensure!(
            size == entry.size
                && Some(&hash) == entry.sha256.as_ref()
                && chunks == entry.chunk_hashes,
            "源文件已变化，请重新添加: {}",
            entry.relative_path
        );
    }
    Ok(())
}

pub fn chunk_length(entry: &Entry, index: u64) -> Result<usize> {
    ensure!(
        entry.kind == EntryKind::File && index < entry.chunk_hashes.len() as u64,
        "分块编号越界"
    );
    Ok((entry.size - index * CHUNK_SIZE).min(CHUNK_SIZE) as usize)
}

pub fn read_chunk(selection: &PreparedSelection, file_id: &str, index: u64) -> Result<Vec<u8>> {
    let entry = selection
        .manifest
        .entries
        .iter()
        .find(|e| e.id == file_id)
        .context("源文件 ID 不存在")?;
    let size = chunk_length(entry, index)?;
    let path = selection
        .source_paths
        .get(file_id)
        .context("源文件路径丢失")?;
    let mut file = open_regular(Path::new(path), false, false)?;
    ensure!(
        file.metadata()?.len() == entry.size,
        "源文件大小发生变化，请重新添加"
    );
    file.seek(SeekFrom::Start(index * CHUNK_SIZE))?;
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes)?;
    if hex::encode(Sha256::digest(&bytes)) != entry.chunk_hashes[index as usize] {
        bail!("源文件内容已变化，请重新添加: {}", entry.relative_path);
    }
    let current = open_regular(Path::new(path), false, false)?;
    ensure!(
        guarded::same_file(&file, &current)?,
        "result_unknown: source identity changed while reading"
    );
    Ok(bytes)
}

/// Validate local sources against an explicit client grant before scanning.
/// Both ancestors and descendants are inspected; canonicalization alone would
/// silently grant access through a symlink or Windows reparse point.
pub fn authorize_sources(paths: &[String], allowed_roots: &[String]) -> Result<()> {
    ensure!(
        !allowed_roots.is_empty(),
        "permission_denied: no source directories authorized"
    );
    let roots = allowed_roots
        .iter()
        .map(|root| {
            let path = Path::new(root);
            ensure!(
                path.is_absolute(),
                "invalid_argument: source grant must be absolute"
            );
            reject_link_ancestors(path)?;
            path.canonicalize().map_err(Into::into)
        })
        .collect::<Result<Vec<PathBuf>>>()?;
    for source in paths {
        let source = Path::new(source);
        ensure!(
            source.is_absolute(),
            "invalid_argument: source must be absolute"
        );
        reject_link_ancestors(source)?;
        let resolved = source.canonicalize()?;
        ensure!(
            roots.iter().any(|root| resolved.starts_with(root)),
            "permission_denied: source is outside authorized roots"
        );
        for item in walkdir::WalkDir::new(&resolved).follow_links(false) {
            let item = item?;
            let metadata = std::fs::symlink_metadata(item.path())?;
            ensure!(
                !is_link(&metadata) && (metadata.is_file() || metadata.is_dir()),
                "permission_denied: linked or special source is not allowed"
            );
        }
    }
    Ok(())
}

pub fn reject_link_ancestors(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "invalid_argument: path must be absolute"
    );
    for ancestor in path.ancestors() {
        let metadata = std::fs::symlink_metadata(ancestor)?;
        ensure!(
            !is_link(&metadata),
            "permission_denied: link/reparse point in source path"
        );
    }
    Ok(())
}
