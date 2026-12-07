//! Current-user native credential storage. All accesses to a single item are
//! serialized; remote protocol handlers never receive the stored bytes.
use super::{lock, validate_hex_id, SecretStore, MAX_SECRET_BYTES, VAULT_SERVICE};
use anyhow::{anyhow, ensure, Result};
use std::sync::Mutex;

pub(super) struct NativeSecretStore {
    device_id: String,
    access: Mutex<()>,
}

impl NativeSecretStore {
    pub(super) fn new(device_id: &str) -> Self {
        Self {
            device_id: device_id.to_owned(),
            access: Mutex::new(()),
        }
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for NativeSecretStore {
    fn load(&self) -> Result<Option<Vec<u8>>> {
        let _guard = lock(&self.access)?;
        validate_hex_id(&self.device_id)?;
        let entry = keyring::Entry::new(VAULT_SERVICE, &self.device_id)
            .map_err(|_| anyhow!("无法打开系统远控凭据"))?;
        match entry.get_secret() {
            Ok(bytes) => {
                ensure!(bytes.len() <= MAX_SECRET_BYTES, "系统远控凭据超过上限");
                Ok(Some(bytes))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(anyhow!("无法读取系统远控凭据")),
        }
    }
    fn save(&self, secret: &[u8]) -> Result<()> {
        let _guard = lock(&self.access)?;
        validate_hex_id(&self.device_id)?;
        ensure!(
            !secret.is_empty() && secret.len() <= MAX_SECRET_BYTES,
            "系统远控凭据长度无效"
        );
        keyring::Entry::new(VAULT_SERVICE, &self.device_id)
            .map_err(|_| anyhow!("无法打开系统远控凭据"))?
            .set_secret(secret)
            .map_err(|_| anyhow!("无法保存系统远控凭据"))
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use std::ptr;
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_NOT_FOUND},
        Security::Credentials::{
            CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
            CRED_TYPE_GENERIC,
        },
    };
    use zeroize::Zeroizing;

    struct OwnedCredential(*mut CREDENTIALW);
    impl Drop for OwnedCredential {
        fn drop(&mut self) {
            // SAFETY: this pointer was allocated by a successful CredReadW and
            // is owned only by this guard.
            unsafe { CredFree(self.0.cast()) };
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    impl SecretStore for NativeSecretStore {
        fn load(&self) -> Result<Option<Vec<u8>>> {
            let _guard = lock(&self.access)?;
            validate_hex_id(&self.device_id)?;
            let target = wide(&format!("{VAULT_SERVICE}:{}", self.device_id));
            let mut raw = ptr::null_mut();
            // SAFETY: target is NUL terminated and raw is a valid output pointer.
            if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
                // SAFETY: called immediately after the failed Windows operation.
                let error = unsafe { GetLastError() };
                return if error == ERROR_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(anyhow!("无法读取系统远控凭据"))
                };
            }
            ensure!(!raw.is_null(), "系统远控凭据响应无效");
            let owned = OwnedCredential(raw);
            // SAFETY: a successful CredReadW returned an owned CREDENTIALW.
            let credential = unsafe { &*owned.0 };
            let length = credential.CredentialBlobSize as usize;
            ensure!(
                length > 0 && length <= MAX_SECRET_BYTES && !credential.CredentialBlob.is_null(),
                "系统远控凭据长度无效"
            );
            // SAFETY: Windows owns a CredentialBlobSize-byte allocation until
            // the OwnedCredential guard calls CredFree after this copy.
            let bytes =
                unsafe { std::slice::from_raw_parts(credential.CredentialBlob, length) }.to_vec();
            Ok(Some(bytes))
        }

        fn save(&self, secret: &[u8]) -> Result<()> {
            let _guard = lock(&self.access)?;
            validate_hex_id(&self.device_id)?;
            ensure!(
                !secret.is_empty() && secret.len() <= MAX_SECRET_BYTES,
                "系统远控凭据长度无效"
            );
            let mut target = wide(&format!("{VAULT_SERVICE}:{}", self.device_id));
            let mut user = wide(&self.device_id);
            let mut bytes = Zeroizing::new(secret.to_vec());
            // SAFETY: CREDENTIALW is a C data structure whose pointer fields
            // allow NULL, and whose zero scalar fields have defined meanings.
            let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
            credential.Type = CRED_TYPE_GENERIC;
            credential.TargetName = target.as_mut_ptr();
            credential.CredentialBlobSize = bytes.len() as u32;
            credential.CredentialBlob = bytes.as_mut_ptr();
            // Persist only for this user on this computer, without domain roaming.
            credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
            credential.UserName = user.as_mut_ptr();
            // SAFETY: all pointer fields remain valid for this synchronous call.
            ensure!(
                unsafe { CredWriteW(&credential, 0) } != 0,
                "无法保存系统远控凭据"
            );
            Ok(())
        }
    }
}
