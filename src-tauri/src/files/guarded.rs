//! File operations relative to opened, non-link parent directories. Unix uses
//! dirfd operations; Windows keeps ancestor handles without FILE_SHARE_DELETE.
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::File,
    path::{Component, Path, PathBuf},
};

pub struct Parent {
    parent_path: PathBuf,
    name: OsString,
    handles: Vec<File>,
}

impl Parent {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute(),
            "permission_denied: managed path must be absolute"
        );
        let parent_path = path.parent().context("path has no parent")?.to_path_buf();
        let name = path.file_name().context("path has no filename")?.to_owned();
        let handles = open_directory_chain(&parent_path)?;
        Ok(Self {
            parent_path,
            name,
            handles,
        })
    }

    fn directory(&self) -> &File {
        self.handles.last().expect("absolute directory has root")
    }

    pub fn verify(&self) -> Result<()> {
        let current = open_directory_chain(&self.parent_path)?;
        ensure!(
            same_file(
                self.directory(),
                current.last().context("missing directory")?
            )?,
            "result_unknown: parent directory moved during operation"
        );
        Ok(())
    }

    pub fn open_regular(&self, write: bool, create_new: bool) -> Result<File> {
        #[cfg(unix)]
        let file = {
            use std::os::{
                fd::{AsRawFd, FromRawFd},
                unix::ffi::OsStrExt,
            };
            let name = std::ffi::CString::new(self.name.as_bytes())?;
            let access = if write { libc::O_RDWR } else { libc::O_RDONLY };
            let create = if create_new {
                libc::O_CREAT | libc::O_EXCL
            } else {
                0
            };
            let flags = access | create | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            // SAFETY: name is terminated, parent fd lives through this call,
            // and the returned owned descriptor is wrapped exactly once.
            let fd =
                unsafe { libc::openat(self.directory().as_raw_fd(), name.as_ptr(), flags, 0o600) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            unsafe { File::from_raw_fd(fd) }
        };
        #[cfg(windows)]
        let file = {
            use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
            OpenOptions::new()
                .read(true)
                .write(write)
                .create_new(create_new)
                .custom_flags(0x00200000)
                .share_mode(if write { 1 } else { 1 | 4 })
                .open(self.parent_path.join(&self.name))?
        };
        ensure!(
            file.metadata()?.is_file() && !super::is_link(&file.metadata()?),
            "permission_denied: not a regular file"
        );
        self.verify()?;
        Ok(file)
    }

    pub fn create_directory(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
            let name = std::ffi::CString::new(self.name.as_bytes())?;
            if unsafe { libc::mkdirat(self.directory().as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(windows)]
        std::fs::create_dir(self.parent_path.join(&self.name))?;
        self.verify()
    }

    pub fn remove(&self, directory: bool) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
            let name = std::ffi::CString::new(self.name.as_bytes())?;
            if unsafe {
                libc::unlinkat(
                    self.directory().as_raw_fd(),
                    name.as_ptr(),
                    if directory { libc::AT_REMOVEDIR } else { 0 },
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(windows)]
        if directory {
            std::fs::remove_dir(self.parent_path.join(&self.name))?;
        } else {
            std::fs::remove_file(self.parent_path.join(&self.name))?;
        }
        self.verify()
    }
}

pub fn open_directory_chain(path: &Path) -> Result<Vec<File>> {
    ensure!(
        path.is_absolute(),
        "permission_denied: directory must be absolute"
    );
    #[cfg(unix)]
    {
        use std::os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        };
        let mut handles = vec![File::open("/")?];
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(part) => {
                    let part = std::ffi::CString::new(part.as_bytes())?;
                    let fd = unsafe {
                        libc::openat(
                            handles.last().unwrap().as_raw_fd(),
                            part.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if fd < 0 {
                        return Err(std::io::Error::last_os_error()).with_context(|| {
                            format!("permission_denied: cannot pin directory {}", path.display())
                        });
                    }
                    handles.push(unsafe { File::from_raw_fd(fd) });
                }
                _ => anyhow::bail!("permission_denied: non-normal directory component"),
            }
        }
        Ok(handles)
    }
    #[cfg(windows)]
    {
        use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
        let mut current = PathBuf::new();
        let mut handles = Vec::new();
        for component in path.components() {
            ensure!(
                !matches!(component, Component::ParentDir | Component::CurDir),
                "permission_denied: non-normal directory component"
            );
            current.push(component.as_os_str());
            if matches!(component, Component::Prefix(_)) {
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(0x02000000 | 0x00200000)
                .share_mode(1 | 2)
                .open(&current)?;
            ensure!(
                file.metadata()?.is_dir() && !super::is_link(&file.metadata()?),
                "permission_denied: directory link/reparse point"
            );
            handles.push(file);
        }
        ensure!(!handles.is_empty(), "directory root missing");
        Ok(handles)
    }
}

pub fn directory_has_entries(path: &Path) -> Result<bool> {
    let chain = open_directory_chain(path)?;
    #[cfg(unix)]
    let has_entries = {
        use std::os::fd::AsRawFd;
        // fdopendir owns only the duplicate; the pinned chain remains alive for
        // the identity check. /dev/fd/N is not a directory alias on macOS.
        let duplicate = unsafe {
            libc::dup(
                chain
                    .last()
                    .context("directory handle missing")?
                    .as_raw_fd(),
            )
        };
        if duplicate < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let directory = unsafe { libc::fdopendir(duplicate) };
        if directory.is_null() {
            let error = std::io::Error::last_os_error();
            unsafe {
                libc::close(duplicate);
            }
            return Err(error.into());
        }
        struct Directory(*mut libc::DIR);
        impl Drop for Directory {
            fn drop(&mut self) {
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let directory = Directory(directory);
        loop {
            #[cfg(target_os = "macos")]
            let errno = unsafe { libc::__error() };
            #[cfg(target_os = "linux")]
            let errno = unsafe { libc::__errno_location() };
            unsafe {
                *errno = 0;
            }
            let entry = unsafe { libc::readdir(directory.0) };
            if entry.is_null() {
                if unsafe { *errno } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                break false;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                break true;
            }
        }
    };
    #[cfg(windows)]
    let has_entries = std::fs::read_dir(path)?.next().transpose()?.is_some();
    let current = open_directory_chain(path)?;
    ensure!(
        same_file(chain.last().unwrap(), current.last().unwrap())?,
        "result_unknown: directory moved while observing residuals"
    );
    Ok(has_entries)
}

pub fn same_file(left: &File, right: &File) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (a, b) = (left.metadata()?, right.metadata()?);
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut a: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let mut b: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetFileInformationByHandle(left.as_raw_handle(), &mut a) } != 0
                && unsafe { GetFileInformationByHandle(right.as_raw_handle(), &mut b) } != 0,
            "file identity unavailable"
        );
        Ok(a.dwVolumeSerialNumber == b.dwVolumeSerialNumber
            && a.nFileIndexHigh == b.nFileIndexHigh
            && a.nFileIndexLow == b.nFileIndexLow)
    }
}

pub fn rename_noreplace(source: &Path, target: &Path) -> Result<()> {
    let from = Parent::open(source)?;
    let to = Parent::open(target)?;
    #[cfg(unix)]
    {
        use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
        let a = std::ffi::CString::new(from.name.as_bytes())?;
        let b = std::ffi::CString::new(to.name.as_bytes())?;
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(
                from.directory().as_raw_fd(),
                a.as_ptr(),
                to.directory().as_raw_fd(),
                b.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::renameat2(
                from.directory().as_raw_fd(),
                a.as_ptr(),
                to.directory().as_raw_fd(),
                b.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let a: Vec<_> = source.as_os_str().encode_wide().chain(Some(0)).collect();
        let b: Vec<_> = target.as_os_str().encode_wide().chain(Some(0)).collect();
        ensure!(
            unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0x8) } != 0,
            "path_conflict: cannot publish without overwrite: {}",
            std::io::Error::last_os_error()
        );
    }
    from.verify()?;
    to.verify()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn directory_observation_handles_empty_and_nonempty_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(!directory_has_entries(&root).unwrap());
        std::fs::write(root.join("partial"), b"bytes").unwrap();
        assert!(directory_has_entries(&root).unwrap());
        std::fs::remove_file(root.join("partial")).unwrap();
        assert!(!directory_has_entries(&root).unwrap());
    }

    #[test]
    fn parent_swap_cannot_redirect_a_file_creation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let active = root.join("active");
        let moved = root.join("moved");
        let outside = root.join("outside");
        std::fs::create_dir(&active).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let parent = Parent::open(&active.join("partial")).unwrap();
        std::fs::rename(&active, &moved).unwrap();
        symlink(&outside, &active).unwrap();
        assert!(parent.open_regular(true, true).is_err());
        assert!(!outside.join("partial").exists());
        assert!(moved.join("partial").exists());
    }

    #[test]
    fn parent_swap_cannot_redirect_a_directory_creation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let active = root.join("active");
        let moved = root.join("moved");
        let outside = root.join("outside");
        std::fs::create_dir(&active).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let parent = Parent::open(&active.join("child")).unwrap();
        std::fs::rename(&active, &moved).unwrap();
        symlink(&outside, &active).unwrap();
        assert!(parent.create_directory().is_err());
        assert!(!outside.join("child").exists());
        assert!(moved.join("child").exists());
    }

    #[test]
    fn no_replace_rename_preserves_a_concurrent_target() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::write(root.join("source"), b"new").unwrap();
        std::fs::write(root.join("target"), b"other writer").unwrap();
        assert!(rename_noreplace(&root.join("source"), &root.join("target")).is_err());
        assert_eq!(std::fs::read(root.join("target")).unwrap(), b"other writer");
        assert_eq!(std::fs::read(root.join("source")).unwrap(), b"new");
    }

    #[test]
    fn fifo_is_rejected_without_blocking_and_symlink_ancestors_are_rejected() {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let fifo = root.join("fifo");
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert!(Parent::open(&fifo)
            .unwrap()
            .open_regular(false, false)
            .is_err());
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, root.join("alias")).unwrap();
        assert!(Parent::open(&root.join("alias/file")).is_err());
    }
}
