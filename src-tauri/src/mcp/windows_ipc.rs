//! Windows IPC is a local named pipe with a protected DACL for this token's SID.
use super::*;
use std::{
    ffi::c_void,
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn with_sid<T>(f: impl FnOnce(PSID) -> Result<T>) -> Result<T> {
    unsafe {
        let mut token = ptr::null_mut();
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0,
            "cannot inspect process token"
        );
        let mut n = 0;
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut n);
        // usize-backed allocation preserves TOKEN_USER/PSID alignment.
        let mut storage = vec![0usize; (n as usize).div_ceil(std::mem::size_of::<usize>())];
        let ok = GetTokenInformation(token, TokenUser, storage.as_mut_ptr().cast(), n, &mut n);
        CloseHandle(token);
        ensure!(ok != 0, "cannot read token SID");
        f((*(storage.as_ptr().cast::<TOKEN_USER>())).User.Sid)
    }
}
fn security() -> Result<Local> {
    with_sid(|sid| unsafe {
        let mut text = ptr::null_mut();
        ensure!(
            ConvertSidToStringSidW(sid, &mut text) != 0,
            "cannot format SID"
        );
        let allocation = Local(text.cast());
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1
        }
        let sid = String::from_utf16(std::slice::from_raw_parts(text, n))?;
        drop(allocation);
        let sddl = wide(format!("O:{sid}D:P(A;;GA;;;{sid})"));
        let mut sd = ptr::null_mut();
        ensure!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut()
            ) != 0,
            "cannot create current-user security descriptor"
        );
        Ok(Local(sd))
    })
}
fn attributes(sd: &Local) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    }
}

pub(super) fn verify_private(path: &Path, meta: &std::fs::Metadata) -> Result<()> {
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "IPC/config cannot be a reparse point"
    );
    with_sid(|sid| unsafe {
        let mut owner = ptr::null_mut();
        let mut dacl = ptr::null_mut();
        let mut sd = ptr::null_mut();
        let result = GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        );
        ensure!(result == 0, "cannot verify IPC/config DACL");
        let _allocation = Local(sd);
        ensure!(
            !owner.is_null() && EqualSid(owner, sid) != 0 && !dacl.is_null(),
            "IPC/config owner or DACL is unsafe"
        );
        let mut own_access = false;
        for index in 0..(*dacl).AceCount as u32 {
            let mut ace = ptr::null_mut();
            ensure!(
                GetAce(dacl, index, &mut ace) != 0,
                "cannot inspect DACL entry"
            );
            // ACCESS_ALLOWED_ACE_TYPE is 0. Reject unfamiliar ACE layouts instead of guessing.
            let allowed = &*(ace.cast::<ACCESS_ALLOWED_ACE>());
            ensure!(allowed.Header.AceType == 0, "unexpected IPC/config ACE");
            let ace_sid = (&allowed.SidStart as *const u32).cast_mut().cast();
            ensure!(
                EqualSid(ace_sid, sid) != 0,
                "IPC/config grants another identity access"
            );
            own_access = true;
        }
        ensure!(own_access, "IPC/config has no owner access");
        Ok(())
    })
}
pub(super) fn private_directory(path: &Path) -> Result<()> {
    if !path.exists() {
        let sd = security()?;
        let attrs = attributes(&sd);
        ensure!(
            unsafe { CreateDirectoryW(wide(path).as_ptr(), &attrs) } != 0,
            "cannot create private IPC directory"
        );
    }
    let m = std::fs::symlink_metadata(path)?;
    ensure!(m.is_dir(), "IPC directory must be a directory");
    verify_private(path, &m)
}
// Holding each directory without FILE_SHARE_DELETE prevents it being replaced
// between the reparse check and opening its child. Reparse points are never traversed.
fn private_parents(path: &Path) -> Result<Vec<std::fs::File>> {
    use std::path::{Component, Prefix};
    ensure!(path.is_absolute(), "private file path must be absolute");
    ensure!(
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_))),
        "private file must be on a local volume"
    );
    ensure!(
        !path.components().any(|p| matches!(p, Component::ParentDir)),
        "private file cannot contain parent traversal"
    );
    let mut parents = path.ancestors().skip(1).collect::<Vec<_>>();
    parents.reverse();
    let mut handles = Vec::new();
    for parent in parents {
        ensure!(parent.is_absolute(), "invalid private file parent");
        let handle = unsafe {
            CreateFileW(
                wide(parent).as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("cannot lock private file parent");
        }
        let file = unsafe { std::fs::File::from_raw_handle(handle) };
        let meta = file.metadata()?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "private file parent cannot be a reparse point"
        );
        handles.push(file);
    }
    Ok(handles)
}
pub(crate) fn private_read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let _parents = private_parents(path)?;
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("cannot open private file");
    }
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() <= limit as u64
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "private file must be a bounded non-reparse regular file"
    );
    with_sid(|sid| unsafe {
        let mut owner = ptr::null_mut();
        let mut dacl = ptr::null_mut();
        let mut sd = ptr::null_mut();
        let result = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        );
        ensure!(result == 0, "cannot verify opened private file DACL");
        let _sd = Local(sd);
        ensure!(
            !owner.is_null() && EqualSid(owner, sid) != 0 && !dacl.is_null(),
            "private file owner or DACL is unsafe"
        );
        ensure!((*dacl).AceCount > 0, "private file has no owner access");
        for index in 0..(*dacl).AceCount as u32 {
            let mut ace = ptr::null_mut();
            ensure!(
                GetAce(dacl, index, &mut ace) != 0,
                "cannot inspect private file DACL"
            );
            let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            ensure!(allowed.Header.AceType == 0, "unexpected private file ACE");
            ensure!(
                EqualSid((&allowed.SidStart as *const u32).cast_mut().cast(), sid) != 0,
                "private file grants another identity access"
            );
        }
        Ok(())
    })?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "private file exceeds limit");
    Ok(bytes)
}
pub(crate) fn private_write_new(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let _parents = private_parents(path)?;
    let sd = security()?;
    let attrs = attributes(&sd);
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            GENERIC_WRITE,
            0,
            &attrs,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    ensure!(
        handle != INVALID_HANDLE_VALUE,
        "cannot create private client configuration"
    );
    let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}
fn new_pipe(
    endpoint: &str,
    first: bool,
) -> Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let sd = security()?;
    let mut attrs = attributes(&sd);
    Ok(unsafe {
        tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                endpoint,
                (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
            )?
    })
}
pub(super) async fn start_listener(
    _dir: &Path,
    grants: Grants,
    dispatch: Dispatcher,
) -> Result<(String, JoinHandle<()>)> {
    let endpoint = format!(r"\\.\pipe\FileMaster-MCP-{}", uuid::Uuid::new_v4());
    let mut server = new_pipe(&endpoint, true)?;
    let address = endpoint.clone();
    let task = tokio::spawn(async move {
        let limit = Arc::new(Semaphore::new(16));
        loop {
            if server.connect().await.is_err() {
                break;
            }
            let Ok(next) = new_pipe(&address, false) else {
                break;
            };
            let connected = std::mem::replace(&mut server, next);
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                drop(connected);
                continue;
            };
            let grants = grants.clone();
            let dispatch = dispatch.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = handle(connected, grants, dispatch).await;
            });
        }
    });
    Ok((endpoint, task))
}
pub(super) async fn connect(
    endpoint: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    ensure!(
        endpoint.starts_with(r"\\.\pipe\FileMaster-MCP-") && !endpoint[4..].contains(r"\\"),
        "invalid local pipe name"
    );
    Ok(tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint)?)
}
