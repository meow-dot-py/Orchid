//! A shell in a pseudoconsole of Windows' own (1809 and later), in its Job
//! Object before it runs (spec 05 §21).

use super::Launch;
use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, SetConsoleCtrlHandler, COORD, HPCON};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// Windows' build number. The page's terminal wraps lines the way its console
/// does, which has changed over the versions.
pub fn windows_build() -> Option<u32> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    static BUILD: std::sync::LazyLock<Option<u32>> = std::sync::LazyLock::new(|| {
        let mut text = [0u16; 32];
        let mut bytes = size_of::<[u16; 32]>() as u32;
        // SAFETY: `text` is as long as `bytes` says.
        let read = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"), w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut bytes)) };
        read.is_ok().then(|| String::from_utf16_lossy(&text)).and_then(|t| t.trim_end_matches('\0').parse().ok())
    });
    *BUILD
}

/// The pseudoconsole. Closing it can wait until all its output was read
/// (before Windows 11 24H2), so that happens on a thread of its own.
struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        let raw = self.0 .0;
        // SAFETY: it is ours, and closed only here.
        std::thread::spawn(move || unsafe { ClosePseudoConsole(HPCON(raw)) });
    }
}

pub struct Pty {
    console: std::sync::Mutex<Option<Console>>,
    job: crate::platform::win_job::WindowsJobObject,
    process: OwnedHandle,
    pid: u32,
}

fn failed(what: &str) -> impl Fn(windows::core::Error) -> io::Error + '_ {
    move |e| io::Error::other(format!("{what}: {e}"))
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both are ours from here on.
    unsafe {
        CreatePipe(&mut read, &mut write, None, 0).map_err(failed("CreatePipe"))?;
        Ok((OwnedHandle::from_raw_handle(read.0), OwnedHandle::from_raw_handle(write.0)))
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut w: Vec<u16> = s.encode_wide().collect();
    if w.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a zero character in a path or an argument"));
    }
    w.push(0);
    Ok(w)
}

/// One argument as Windows programs take them apart again.
fn quoted(arg: &OsStr) -> OsString {
    let text: Vec<u16> = arg.encode_wide().collect();
    let plain = !text.is_empty() && !text.iter().any(|c| matches!(u8::try_from(*c), Ok(b' ' | b'\t' | b'\n' | 0x0b | b'"')));
    if plain {
        return arg.to_os_string();
    }
    let (mut out, mut slashes) = (vec![b'"' as u16], 0);
    for c in text {
        match u8::try_from(c) {
            Ok(b'\\') => slashes += 1,
            Ok(b'"') => {
                out.extend(std::iter::repeat_n(b'\\' as u16, slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
    out.push(b'"' as u16);
    std::os::windows::ffi::OsStringExt::from_wide(&out)
}

/// `NAME=value`, each with its zero, sorted as Windows wants them.
fn environment(add: &[(String, OsString)]) -> io::Result<Vec<u16>> {
    let mut all: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(k, _)| !add.iter().any(|(n, _)| k.eq_ignore_ascii_case(n))).collect();
    all.extend(add.iter().map(|(k, v)| (k.into(), v.clone())));
    all.sort_by_key(|(k, _)| k.to_ascii_uppercase());
    let mut block = Vec::new();
    for (k, v) in all {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(wide(&v)?);
    }
    block.push(0);
    Ok(block)
}

fn size(cols: u16, rows: u16) -> COORD {
    let fit = |n: u16| n.clamp(1, i16::MAX as u16) as i16;
    COORD { X: fit(cols), Y: fit(rows) }
}

/// What the shell is born with: its console.
struct Attributes {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _room: Vec<usize>,
}

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the first call only says how much room it takes.
        unsafe {
            let _ = InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), count, 0, &mut bytes);
            let mut room = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(list, count, 0, &mut bytes).map_err(failed("InitializeProcThreadAttributeList"))?;
            Ok(Self { list, _room: room })
        }
    }

    /// # Safety
    /// `value` must be what `which` asks for, and live as long as the list.
    unsafe fn set(&self, which: u32, value: *const c_void, bytes: usize) -> io::Result<()> {
        UpdateProcThreadAttribute(self.list, 0, which as usize, Some(value), bytes, None, None).map_err(failed("UpdateProcThreadAttribute"))
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized in `new`.
        unsafe { DeleteProcThreadAttributeList(self.list) }
    }
}

impl Pty {
    /// The shell, what it prints, and what is typed into it.
    pub fn open(l: &Launch) -> io::Result<(Self, File, File)> {
        let (their_input, input) = pipe()?;
        let (output, their_output) = pipe()?;
        // SAFETY: the console takes copies of both handles.
        let console = Console(unsafe { CreatePseudoConsole(size(l.cols, l.rows), raw(&their_input), raw(&their_output), 0) }.map_err(failed("CreatePseudoConsole"))?);
        let job = crate::platform::win_job::WindowsJobObject::new(0)?;

        let program = wide(l.program.as_os_str())?;
        let mut line = quoted(l.program.as_os_str());
        for a in &l.args {
            line.push(" ");
            line.push(quoted(OsStr::new(a)));
        }
        let mut line = wide(&line)?;
        let folder = wide(l.folder.as_os_str())?;
        let env = environment(&l.env)?;

        let attributes = Attributes::new(1)?;
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Without this it would get Orchid's own output, where Orchid has one.
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.lpAttributeList = attributes.list;
        let mut made = PROCESS_INFORMATION::default();
        // SAFETY: everything pointed to lives until the call returns.
        unsafe {
            attributes.set(PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, console.0 .0 as *const c_void, size_of::<HPCON>())?;
            // Whoever started Orchid may have told it to ignore Ctrl+C, and
            // every program it starts would get that from it.
            let _ = SetConsoleCtrlHandler(None, false);
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                PWSTR(line.as_mut_ptr()),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                Some(env.as_ptr().cast()),
                PCWSTR(folder.as_ptr()),
                &start.StartupInfo,
                &mut made,
            )
            .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
            let thread = OwnedHandle::from_raw_handle(made.hThread.0);
            let process = OwnedHandle::from_raw_handle(made.hProcess.0);
            // It runs once it is in its job. Not started right in there
            // (PROC_THREAD_ATTRIBUTE_JOB_LIST): Windows refuses that to a
            // program of the Store, as PowerShell 7 can be, while another
            // one of it runs. A second tab would not open.
            if let Err(e) = job.assign_pid(made.dwProcessId) {
                let _ = TerminateProcess(raw(&process), 1);
                return Err(e);
            }
            if ResumeThread(raw(&thread)) == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            let pty = Self { console: std::sync::Mutex::new(Some(console)), job, process, pid: made.dwProcessId };
            Ok((pty, File::from(output), File::from(input)))
        }
    }

    fn console(&self) -> std::sync::MutexGuard<'_, Option<Console>> {
        self.console.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(c) = &*self.console() {
            // SAFETY: open as long as it is in there.
            let _ = unsafe { ResizePseudoConsole(c.0, size(cols, rows)) };
        }
    }

    /// Until the shell has ended: its exit code.
    pub fn wait(&self) -> Option<i32> {
        let mut code = 0;
        // SAFETY: the handle is ours.
        unsafe {
            if WaitForSingleObject(raw(&self.process), INFINITE) != WAIT_OBJECT_0 {
                return None;
            }
            GetExitCodeProcess(raw(&self.process), &mut code).ok()?;
        }
        Some(code as i32)
    }

    /// End everything in it. What was printed can still be read to its end.
    pub fn close(&self) {
        self.job.terminate();
        self.console().take();
    }

    /// Whether something besides the shell runs. Git's `bash` is a program
    /// that starts another `bash`: both are the shell.
    pub fn busy(&self) -> bool {
        let inside = self.job.pids();
        let mut all: Vec<(u32, u32, String)> = Vec::new();
        // SAFETY: a snapshot of our own, closed below.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return inside.len() > 1 };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snapshot, &mut e);
            while more.is_ok() {
                if inside.contains(&e.th32ProcessID) {
                    let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                    all.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..end]).to_lowercase()));
                }
                more = Process32NextW(snapshot, &mut e);
            }
            let _ = CloseHandle(snapshot);
        }
        let Some(mut shell) = all.iter().find(|p| p.0 == self.pid).cloned() else { return !all.is_empty() };
        let mut shells = vec![shell.0];
        while let Some(next) = all.iter().find(|p| p.1 == shell.0 && p.2 == shell.2 && !shells.contains(&p.0)).cloned() {
            shells.push(next.0);
            shell = next;
        }
        all.iter().any(|p| !shells.contains(&p.0) && p.2 != "conhost.exe")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_arrive_as_they_were() {
        for (given, line) in [("-NoLogo", "-NoLogo"), ("", "\"\""), ("a b", "\"a b\""), (r"C:\a b\", r#""C:\a b\\""#), (r#"say "hi""#, r#""say \"hi\"""#), (r#"a\"b"#, r#""a\\\"b""#)] {
            assert_eq!(quoted(OsStr::new(given)), OsStr::new(line));
        }
    }
}
