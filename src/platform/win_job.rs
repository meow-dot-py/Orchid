use std::io;
use std::path::Path;

pub const APP_ID: &str = "Orchid.LocalAIStudio.Desktop";

/// RAII wrapper around a Windows Job Object configured with KILL_ON_JOB_CLOSE.
pub struct WindowsJobObject {
    #[cfg(windows)]
    handle: isize,
    #[cfg(not(windows))]
    _dummy: (),
}

impl WindowsJobObject {
    pub fn new(memory_limit_bytes: usize) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::ffi::c_void;
            use std::mem::size_of;
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            };

            let handle: HANDLE = unsafe { CreateJobObjectW(None, None) }
                .map_err(|e| io::Error::other(format!("CreateJobObjectW: {e}")))?;
            if handle.is_invalid() {
                return Err(io::Error::last_os_error());
            }

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if memory_limit_bytes > 0 {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.ProcessMemoryLimit = memory_limit_bytes;
            }

            let set_res = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if let Err(e) = set_res {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(io::Error::other(format!("SetInformationJobObject: {e}")));
            }

            Ok(Self {
                handle: handle.0 as isize,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = memory_limit_bytes;
            Ok(Self { _dummy: () })
        }
    }

    pub fn is_valid(&self) -> bool {
        #[cfg(windows)]
        {
            self.handle != 0 && self.handle != -1
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    pub fn assign_pid(&self, pid: u32) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::JobObjects::AssignProcessToJobObject;
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };

            if !self.is_valid() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "WindowsJobObject is closed",
                ));
            }
            let job = HANDLE(self.handle as *mut _);
            let proc_handle =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
                    .map_err(|e| io::Error::other(format!("OpenProcess({pid}): {e}")))?;
            let assign_res = unsafe { AssignProcessToJobObject(job, proc_handle) };
            unsafe {
                let _ = CloseHandle(proc_handle);
            }
            assign_res
                .map_err(|e| io::Error::other(format!("AssignProcessToJobObject({pid}): {e}")))
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            Ok(())
        }
    }

    /// End everything in it.
    #[cfg(windows)]
    pub fn terminate(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: the job is ours, and open as long as `self`.
        let _ = unsafe { TerminateJobObject(HANDLE(self.handle as *mut _), 1) };
    }

    /// The programs in it now.
    #[cfg(windows)]
    pub fn pids(&self) -> Vec<u32> {
        use std::mem::size_of;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{JobObjectBasicProcessIdList, QueryInformationJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST};
        const HEAD: usize = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
        // More than fit: the first ones are enough for every use.
        let mut room = vec![0usize; HEAD + 1024];
        // SAFETY: `room` is as long as said, and aligned for the struct.
        unsafe {
            let _ = QueryInformationJobObject(HANDLE(self.handle as *mut _), JobObjectBasicProcessIdList, room.as_mut_ptr().cast(), (room.len() * size_of::<usize>()) as u32, None);
            let list = &*room.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            let n = (list.NumberOfProcessIdsInList as usize).min(room.len() - HEAD);
            room[HEAD..HEAD + n].iter().map(|p| *p as u32).collect()
        }
    }

    pub fn close(&mut self) {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            if self.is_valid() {
                let h = HANDLE(self.handle as *mut _);
                self.handle = 0;
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn set_process_app_id() {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(w!("Orchid.LocalAIStudio.Desktop"));
        }
    }
}

/// Register a friendly `DisplayName` for `APP_ID` under HKCU so Windows toast
/// notifications show "Orchid" instead of the raw AppUserModelID even without
/// a Start Menu shortcut. Skipped in portable/Keiki mode to keep zero-trace.
pub fn register_app_id_display_name() {
    #[cfg(windows)]
    {
        use windows::core::{w, HSTRING};
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
            REG_OPTION_NON_VOLATILE, REG_SZ,
        };
        unsafe {
            let mut hkey = HKEY::default();
            let key = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{APP_ID}"));
            let res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &key,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            );
            if res.is_ok() {
                let value: Vec<u16> = "Orchid\0".encode_utf16().collect();
                let bytes = std::slice::from_raw_parts(
                    value.as_ptr() as *const u8,
                    value.len() * std::mem::size_of::<u16>(),
                );
                let _ = RegSetValueExW(hkey, w!("DisplayName"), 0, REG_SZ, Some(bytes));
                let _ = RegCloseKey(hkey);
            }
        }
    }
}

pub fn set_shortcut_app_id(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{GUID, HSTRING, PROPVARIANT};
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IPropertyStore, SHGetPropertyStoreFromParsingName, GPS_READWRITE, PROPERTYKEY,
        };

        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lnk"))
            .unwrap_or(false);
        if !is_lnk || !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected an existing Windows shortcut (.lnk)",
            ));
        }

        // The Shell rejects `\\?\` paths (E_INVALIDARG), which canonicalize returns.
        let canon = crate::platform::paths::strip_verbatim(&std::fs::canonicalize(path)?);
        let path_h = HSTRING::from(canon.as_os_str());

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let res: Result<(), windows::core::Error> = (|| {
                let store: IPropertyStore =
                    SHGetPropertyStoreFromParsingName(&path_h, None, GPS_READWRITE)?;
                let key = PROPERTYKEY {
                    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
                    pid: 5,
                };
                let pv = PROPVARIANT::from(APP_ID);
                store.SetValue(&key, &pv)?;
                store.Commit()?;
                Ok(())
            })();
            CoUninitialize();
            res.map_err(|e| io::Error::other(format!("Shortcut AppID: {e}")))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}
