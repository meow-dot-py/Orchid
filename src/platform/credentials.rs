//! Credential store for provider API keys (spec 03 §1): Windows Credential
//! Manager, target `Orchid/<provider-id>`. Keiki (portable) keeps keys in
//! memory only. Keys are never written to JSON and never returned by the API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const TARGET_PREFIX: &str = "Orchid/";

#[derive(Clone)]
pub struct CredentialStore {
    /// `true` = memory only (Keiki, tests).
    memory_only: bool,
    mem: Arc<Mutex<HashMap<String, String>>>,
}

impl CredentialStore {
    /// Outside Windows keys stay in memory until a keyring backend exists.
    pub fn new(memory_only: bool) -> Self {
        Self { memory_only: memory_only || !cfg!(windows), mem: Arc::default() }
    }

    pub fn get(&self, provider_id: &str) -> Option<String> {
        if let Some(k) = self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(provider_id) {
            return Some(k.clone());
        }
        if self.memory_only {
            return None;
        }
        let key = os::read(&format!("{TARGET_PREFIX}{provider_id}"))?;
        Some(key)
    }

    pub fn has(&self, provider_id: &str) -> bool {
        self.get(provider_id).is_some_and(|k| !k.is_empty())
    }

    pub fn set(&self, provider_id: &str, key: &str) -> Result<(), String> {
        if self.memory_only {
            self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(provider_id.to_string(), key.to_string());
            return Ok(());
        }
        os::write(&format!("{TARGET_PREFIX}{provider_id}"), key)
    }

    pub fn delete(&self, provider_id: &str) -> Result<(), String> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).remove(provider_id);
        if self.memory_only {
            return Ok(());
        }
        os::delete(&format!("{TARGET_PREFIX}{provider_id}"))
    }
}

#[cfg(windows)]
mod os {
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    pub fn read(target: &str) -> Option<String> {
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: CredReadW fills `ptr` on success; it is freed with CredFree.
        unsafe {
            CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, 0, &mut ptr).ok()?;
            let cred = &*ptr;
            let bytes = std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            let key = String::from_utf8(bytes.to_vec()).ok();
            CredFree(ptr as *const _);
            key
        }
    }

    pub fn write(target: &str, key: &str) -> Result<(), String> {
        let mut target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
        let mut user_w: Vec<u16> = "orchid".encode_utf16().chain(std::iter::once(0)).collect();
        let mut blob = key.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_mut_ptr()),
            Comment: PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(user_w.as_mut_ptr()),
        };
        // SAFETY: every pointer in `cred` outlives the call.
        unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("Credential Manager: {e}"))
    }

    pub fn delete(target: &str) -> Result<(), String> {
        // SAFETY: plain call with an owned wide string.
        match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, 0) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(e) => Err(format!("Credential Manager: {e}")),
        }
    }
}

#[cfg(not(windows))]
mod os {
    pub fn read(_: &str) -> Option<String> {
        None
    }
    pub fn write(_: &str, _: &str) -> Result<(), String> {
        Err("No OS credential store on this platform".into())
    }
    pub fn delete(_: &str) -> Result<(), String> {
        Ok(())
    }
}
