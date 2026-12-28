//! The few Win32 calls the Windows client needs, declared in tree
//! (#3105 farmd-tray-dashboard). `kind = "raw-dylib"` means no
//! import library has to exist on the machine that builds this, and
//! no dependency joins the crate for six functions.
//!
//! Only the calls themselves are `cfg(windows)`. Judging a token
//! file's security descriptor is pure byte parsing, so the Linux
//! suite runs that judgement against synthetic descriptors rather
//! than leaving the one security decision here to a machine the
//! tests don't have.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::{ffi::c_void, ffi::OsStr};

#[cfg(windows)]
#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetUserNameW(buffer: *mut u16, len: *mut u32) -> i32;
}

#[cfg(windows)]
pub(crate) fn process_username() -> Option<String> {
    // UNLEN + 1, including the terminator. Query the actual process
    // account because services need not have USERNAME set.
    let mut name = [0; 257];
    let mut len = name.len() as u32;
    if unsafe { GetUserNameW(name.as_mut_ptr(), &mut len) } == 0 || len <= 1 {
        return None;
    }
    String::from_utf16(&name[..len as usize - 1]).ok()
}

/// Resolve a Windows system executable under `%SystemRoot%\System32` so
/// `CreateProcessW` never searches the executable's directory (e.g.
/// `Downloads\`) before the OS system folder (HIGH-6).
#[cfg(any(windows, test))]
pub(crate) fn system32_exe(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(name)
}

/// Resolve an inbox Windows OpenSSH executable under
/// `%SystemRoot%\System32\OpenSSH` (falling back to `%SystemRoot%\System32`
/// if not present there), never resolving from CWD/Downloads (HIGH-6).
#[cfg(any(windows, test))]
pub(crate) fn system32_openssh_exe(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let openssh = root.join("System32").join("OpenSSH").join(name);
    if openssh.is_file() {
        openssh
    } else {
        root.join("System32").join(name)
    }
}

/// A NUL-terminated UTF-16 string, the shape every call below wants.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The same for a path, without going through UTF-8: a Windows path
/// may hold code units no `str` can carry, and a token file is
/// exactly where losing the path would matter.
#[cfg(windows)]
pub(crate) fn wide_os(s: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
#[link(name = "bcrypt", kind = "raw-dylib")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32;
}
#[cfg(windows)]
#[link(name = "shell32", kind = "raw-dylib")]
unsafe extern "system" {
    // The real return is an HINSTANCE, a pointer-sized handle whose
    // value is only ever compared against 32. Declaring it `isize`
    // keeps that comparison honest without inventing a handle type.
    fn ShellExecuteW(
        window: *mut c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
    ) -> isize;
    fn SHQueryUserNotificationState(pquns: *mut u32) -> i32;
}
#[cfg(windows)]
#[link(name = "pdh", kind = "raw-dylib")]
unsafe extern "system" {
    fn PdhOpenQueryW(data_source: *const u16, user_data: usize, query: *mut *mut c_void) -> u32;
    fn PdhAddEnglishCounterW(
        query: *mut c_void,
        full_counter_path: *const u16,
        user_data: usize,
        counter: *mut *mut c_void,
    ) -> u32;
    fn PdhCollectQueryData(query: *mut c_void) -> u32;
    fn PdhGetFormattedCounterArrayW(
        counter: *mut c_void,
        format: u32,
        buffer_size: *mut u32,
        item_count: *mut u32,
        item_buffer: *mut PdhFmtCounterValueItemW,
    ) -> u32;
    fn PdhCloseQuery(query: *mut c_void) -> u32;
}

#[cfg(windows)]
#[repr(C)]
struct PdhFmtCounterValue {
    c_status: u32,
    _pad: u32,
    double_value: f64,
}

#[cfg(windows)]
#[repr(C)]
struct PdhFmtCounterValueItemW {
    sz_name: *mut u16,
    fmt_value: PdhFmtCounterValue,
}
#[cfg(windows)]
#[link(name = "user32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetForegroundWindow() -> *mut c_void;
    fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
    fn MonitorFromWindow(window: *mut c_void, flags: u32) -> *mut c_void;
    fn GetWindowRect(window: *mut c_void, rect: *mut DesktopRect) -> i32;
    fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;

    fn GetLastInputInfo(plii: *mut LastInputInfo) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct LastInputInfo {
    cb_size: u32,
    dw_time: u32,
}

#[cfg(windows)]
#[repr(C)]
struct FileTime {
    low_date_time: u32,
    high_date_time: u32,
}

#[cfg(windows)]
#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn FreeConsole() -> i32;
    fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn GetLastError() -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetStdHandle(std_handle: u32) -> *mut c_void;
    fn SetHandleInformation(object: *mut c_void, mask: u32, flags: u32) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
    fn WTSGetActiveConsoleSessionId() -> u32;
    fn GetTickCount() -> u32;
    fn FileTimeToLocalFileTime(file_time: *const FileTime, local_file_time: *mut FileTime) -> i32;
    fn FileTimeToSystemTime(file_time: *const FileTime, system_time: *mut SystemTime) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, th32_process_id: u32) -> *mut c_void;
    fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
    fn GetPriorityClass(process: *mut c_void) -> u32;
    fn SetPriorityClass(process: *mut c_void, priority_class: u32) -> i32;
    fn QueryFullProcessImageNameW(
        process: *mut c_void,
        flags: u32,
        exe_name: *mut u16,
        size: *mut u32,
    ) -> i32;
    fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
    fn CloseHandle(object: *mut c_void) -> i32;
    fn CreateMutexW(
        attributes: *const SecurityAttributes,
        initial_owner: i32,
        name: *const u16,
    ) -> *mut c_void;
    fn ReleaseMutex(mutex: *mut c_void) -> i32;
    fn CreateFileW(
        file_name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *const SecurityAttributes,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut c_void,
    ) -> *mut c_void;
    fn WriteFile(
        file: *mut c_void,
        buffer: *const u8,
        bytes_to_write: u32,
        bytes_written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn FlushFileBuffers(file: *mut c_void) -> i32;
    fn MoveFileExW(existing_file: *const u16, new_file: *const u16, flags: u32) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[cfg(windows)]
#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[cfg(windows)]
#[repr(C)]
struct TokenUser {
    user: SidAndAttributes,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}
#[cfg(windows)]
#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(
        name: *const u16,
        object_type: u32,
        info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn GetSecurityDescriptorLength(descriptor: *mut c_void) -> u32;
    fn OpenProcessToken(
        process_handle: *mut c_void,
        desired_access: u32,
        token_handle: *mut *mut c_void,
    ) -> i32;
    fn GetTokenInformation(
        token_handle: *mut c_void,
        token_info_class: u32,
        token_info: *mut c_void,
        token_info_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_sd: *const u16,
        sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
    fn StartServiceCtrlDispatcherW(table: *const ServiceTableEntryW) -> i32;
    fn RegisterServiceCtrlHandlerExW(
        service_name: *const u16,
        handler_proc: unsafe extern "system" fn(u32, u32, *mut c_void, *mut c_void) -> u32,
        context: *mut c_void,
    ) -> *mut c_void;
    fn SetServiceStatus(status_handle: *mut c_void, status: *const ServiceStatus) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct ServiceTableEntryW {
    service_name: *const u16,
    service_proc: Option<unsafe extern "system" fn(u32, *mut *mut u16)>,
}

#[cfg(windows)]
#[repr(C)]
struct ServiceStatus {
    dw_service_type: u32,
    dw_current_state: u32,
    dw_controls_accepted: u32,
    dw_win32_exit_code: u32,
    dw_service_specific_exit_code: u32,
    dw_check_point: u32,
    dw_wait_hint: u32,
}

/// Fill `bytes` from the system generator, the `/dev/urandom` of
/// this platform. A failure refuses rather than falling back to
/// anything weaker, since both callers mint a secret.
#[cfg(windows)]
pub(crate) fn random_bytes(bytes: &mut [u8]) -> Result<(), String> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    if bytes.is_empty() {
        return Ok(());
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| "random-unavailable: more random bytes than one call can make".to_string())?;
    // SAFETY: a null algorithm with the system-preferred flag is
    // the documented spelling, and the buffer is `len` bytes of a
    // live slice that nothing else touches during the call.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "random-unavailable: BCryptGenRandom failed with NTSTATUS {:#010x}",
            status as u32
        ))
    }
}

/// Open a page in the reader's browser. Only an http or https URL
/// gets through, because `ShellExecuteW` will happily run a program
/// it's handed instead, and the URL isn't in any refusal here: the
/// ones this client opens carry a single-use handoff code.
#[cfg(windows)]
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    const SW_SHOWNORMAL: i32 = 1;
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.contains('\0') {
        return Err("open-url-refused: only an http or https URL opens in a browser".into());
    }
    let (operation, file) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and live across the
    // call; the null window, parameters, and directory are all
    // documented as acceptable.
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Above 32 is success, and anything at or below it is the error
    // code itself rather than a handle.
    if code > 32 {
        Ok(())
    } else {
        Err(format!(
            "open-url-failed: ShellExecuteW returned {code}, so no browser took the page"
        ))
    }
}

/// Give the console back. A tray started from a `.cmd` would
/// otherwise keep a console window for as long as it lives, and
/// having no console to free is exactly as good, so the result
/// isn't worth a refusal.
#[cfg(windows)]
pub(crate) fn detach_console() {
    // SAFETY: no arguments, and the call only detaches this process.
    let _ = unsafe { FreeConsole() };
}

/// Whether Windows created a fresh console solely for this process —
/// the tell for double-clicking `farmd.exe` in Explorer rather than
/// running it from an existing terminal or subprocess.
#[cfg(windows)]
pub(crate) fn launched_from_shell() -> bool {
    let mut pids = [0u32; 2];
    // SAFETY: `pids` has room for 2 entries, matching `count`.
    unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) == 1 }
}

/// Milliseconds since the last mouse or keyboard input in the current
/// interactive Windows session, via `GetLastInputInfo`.
#[cfg(windows)]
pub(crate) fn last_input_idle_ms() -> Option<u64> {
    let mut lii = LastInputInfo {
        cb_size: std::mem::size_of::<LastInputInfo>() as u32,
        dw_time: 0,
    };
    // SAFETY: `cb_size` matches `LastInputInfo` and the struct lives for the call.
    if unsafe { GetLastInputInfo(&mut lii) } == 0 {
        return None;
    }
    let now_tick = unsafe { GetTickCount() };
    Some(u64::from(now_tick.wrapping_sub(lii.dw_time)))
}

/// Pure helper deciding whether another interactive session currently owns
/// the physical console (Windows fast user switching).
#[allow(dead_code)]
pub(crate) fn console_owned_by_other_session(
    my_session: Option<u32>,
    active_console_session: u32,
) -> bool {
    const NO_ACTIVE_CONSOLE: u32 = 0xFFFF_FFFF;
    if active_console_session == NO_ACTIVE_CONSOLE {
        return false;
    }
    match my_session {
        Some(mine) => active_console_session != mine,
        None => false,
    }
}

/// Return this process's Windows interactive session ID.
#[cfg(windows)]
pub(crate) fn current_session_id() -> Option<u32> {
    let mut id = 0u32;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) } != 0 {
        Some(id)
    } else {
        None
    }
}

/// Whether this Windows process is currently running elevated (Administrator).
#[cfg(windows)]
pub(crate) fn is_process_elevated() -> bool {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION: u32 = 20;
    let mut token: *mut c_void = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return false;
    }
    let mut elevated: u32 = 0;
    let mut needed: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TOKEN_ELEVATION,
            (&mut elevated as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
            &mut needed,
        )
    } != 0;
    unsafe { CloseHandle(token) };
    ok && elevated != 0
}

/// Launch a fresh elevated copy of this executable via UAC (`runas`).
#[cfg(windows)]
pub(crate) fn relaunch_elevated(args: &str) -> Result<(), String> {
    const SW_SHOWNORMAL: i32 = 1;
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let op = wide("runas");
    let file = wide_os(exe.as_os_str());
    let params = wide(args);
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if rc <= 32 {
        Err(format!("UAC elevation was cancelled or failed (code {rc})"))
    } else {
        Ok(())
    }
}

/// Run `body(stop_flag)` as a Windows Service under SCM when launched by the
/// Service Control Manager, or directly in the foreground if not attached to
/// SCM (`ERROR_FAILED_SERVICE_CONTROLLER_CONNECT = 1063`).
#[cfg(windows)]
pub(crate) fn run_windows_service_main(
    service_name: &str,
    body: impl FnOnce(std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<(), String>
        + Send
        + 'static,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    type BoxBody = Box<dyn FnOnce(Arc<AtomicBool>) -> Result<(), String> + Send + 'static>;
    struct ScmState {
        name_w: Vec<u16>,
        body: Option<BoxBody>,
        stop: Arc<AtomicBool>,
        result: Option<Result<(), String>>,
        status_handle: usize,
    }
    static SCM: OnceLock<Mutex<Option<ScmState>>> = OnceLock::new();

    unsafe extern "system" fn ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        const SERVICE_CONTROL_STOP: u32 = 1;
        const SERVICE_CONTROL_SHUTDOWN: u32 = 5;
        const SERVICE_WIN32_OWN_PROCESS: u32 = 0x10;
        const SERVICE_STOP_PENDING: u32 = 3;
        if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
            if let Some(lock) = SCM.get() {
                if let Ok(guard) = lock.lock() {
                    if let Some(ref st) = *guard {
                        st.stop.store(true, Ordering::SeqCst);
                        if st.status_handle != 0 {
                            let s = ServiceStatus {
                                dw_service_type: SERVICE_WIN32_OWN_PROCESS,
                                dw_current_state: SERVICE_STOP_PENDING,
                                dw_controls_accepted: 0,
                                dw_win32_exit_code: 0,
                                dw_service_specific_exit_code: 0,
                                dw_check_point: 1,
                                dw_wait_hint: 5_000,
                            };
                            unsafe { SetServiceStatus(st.status_handle as *mut c_void, &s) };
                        }
                    }
                }
            }
        }
        0
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        const SERVICE_WIN32_OWN_PROCESS: u32 = 0x10;
        const SERVICE_RUNNING: u32 = 4;
        const SERVICE_STOPPED: u32 = 1;
        const SERVICE_ACCEPT_STOP: u32 = 1;
        const SERVICE_ACCEPT_SHUTDOWN: u32 = 4;
        let Some(lock) = SCM.get() else { return };
        let (name_w, stop, body_fn) = {
            let Ok(mut guard) = lock.lock() else { return };
            let Some(ref mut st) = *guard else { return };
            (st.name_w.clone(), st.stop.clone(), st.body.take())
        };
        let handle = unsafe {
            RegisterServiceCtrlHandlerExW(name_w.as_ptr(), ctrl_handler, std::ptr::null_mut())
        };
        if !handle.is_null() {
            if let Ok(mut guard) = lock.lock() {
                if let Some(ref mut st) = *guard {
                    st.status_handle = handle as usize;
                }
            }
            let running = ServiceStatus {
                dw_service_type: SERVICE_WIN32_OWN_PROCESS,
                dw_current_state: SERVICE_RUNNING,
                dw_controls_accepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
                dw_win32_exit_code: 0,
                dw_service_specific_exit_code: 0,
                dw_check_point: 0,
                dw_wait_hint: 0,
            };
            unsafe { SetServiceStatus(handle, &running) };
        }
        let res = match body_fn {
            Some(f) => f(stop),
            None => Ok(()),
        };
        let exit_code = if res.is_ok() { 0 } else { 1 };
        if let Ok(mut guard) = lock.lock() {
            if let Some(ref mut st) = *guard {
                st.result = Some(res);
            }
        }
        if !handle.is_null() {
            let stopped = ServiceStatus {
                dw_service_type: SERVICE_WIN32_OWN_PROCESS,
                dw_current_state: SERVICE_STOPPED,
                dw_controls_accepted: 0,
                dw_win32_exit_code: exit_code,
                dw_service_specific_exit_code: 0,
                dw_check_point: 0,
                dw_wait_hint: 0,
            };
            unsafe { SetServiceStatus(handle, &stopped) };
        }
    }

    let name_w = wide(service_name);
    let stop = Arc::new(AtomicBool::new(false));
    let lock = SCM.get_or_init(|| Mutex::new(None));
    *lock.lock().unwrap() = Some(ScmState {
        name_w: name_w.clone(),
        body: Some(Box::new(body)),
        stop: stop.clone(),
        result: None,
        status_handle: 0,
    });
    let table = [
        ServiceTableEntryW {
            service_name: name_w.as_ptr(),
            service_proc: Some(service_main),
        },
        ServiceTableEntryW {
            service_name: std::ptr::null(),
            service_proc: None,
        },
    ];
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: u32 = 1063;
        let err = unsafe { GetLastError() };
        if err == ERROR_FAILED_SERVICE_CONTROLLER_CONNECT {
            let taken = lock.lock().unwrap().take().and_then(|s| s.body);
            if let Some(f) = taken {
                return f(stop);
            }
        }
        return Err(format!("StartServiceCtrlDispatcherW failed ({err})"));
    }
    lock.lock()
        .unwrap()
        .take()
        .and_then(|s| s.result)
        .unwrap_or(Ok(()))
}

#[cfg(windows)]
#[repr(C)]
struct WtsSessionInfo {
    id: u32,
    station_name: *mut u16,
    state: i32,
}

#[cfg(windows)]
#[link(name = "wtsapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn WTSEnumerateSessionsW(
        server: *mut c_void,
        reserved: u32,
        version: u32,
        sessions: *mut *mut WtsSessionInfo,
        count: *mut u32,
    ) -> i32;
    fn WTSFreeMemory(memory: *mut c_void);
    fn WTSQueryUserToken(session_id: u32, token: *mut *mut c_void) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct StartupInfoW {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show_window: u16,
    reserved_bytes: u16,
    reserved_data: *mut u8,
    stdin: *mut c_void,
    stdout: *mut c_void,
    stderr: *mut c_void,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessInformation {
    process: *mut c_void,
    thread: *mut c_void,
    process_id: u32,
    thread_id: u32,
}

#[cfg(windows)]
#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateProcessAsUserW(
        token: *mut c_void,
        application: *const u16,
        command: *mut u16,
        process_attributes: *const SecurityAttributes,
        thread_attributes: *const SecurityAttributes,
        inherit_handles: i32,
        flags: u32,
        environment: *mut c_void,
        directory: *const u16,
        startup_info: *mut StartupInfoW,
        process_information: *mut ProcessInformation,
    ) -> i32;
    fn ImpersonateLoggedOnUser(token: *mut c_void) -> i32;
    fn RevertToSelf() -> i32;
}

#[cfg(windows)]
#[link(name = "userenv", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateEnvironmentBlock(
        environment: *mut *mut c_void,
        token: *mut c_void,
        inherit: i32,
    ) -> i32;
    fn DestroyEnvironmentBlock(environment: *mut c_void) -> i32;
}

/// Start the installed tray on the session's own desktop and with its
/// own token and environment. The service supplies fixed install paths.
#[cfg(windows)]
pub(crate) fn launch_session_tray(
    session: u32,
    exe: &Path,
    client: &Path,
    launcher: &Path,
    endpoint: &Path,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    fn quoted(path: &Path) -> std::io::Result<Vec<u16>> {
        let mut arg = vec![u16::from(b'"')];
        for unit in path.as_os_str().encode_wide() {
            if matches!(unit, 0 | 34) {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            arg.push(unit);
        }
        arg.push(u16::from(b'"'));
        Ok(arg)
    }
    let directory = exe.parent().filter(|p| p.is_absolute());
    let Some(directory) = directory.filter(|_| session != 0 && client.is_absolute()) else {
        return Err("tray launch needs an interactive session and absolute install paths".into());
    };
    let mut command = quoted(exe).map_err(|e| format!("tray executable path: {e}"))?;
    command.extend(" tray --client-config ".encode_utf16());
    command.extend(quoted(client).map_err(|e| format!("tray client path: {e}"))?);
    command.extend(wide(" --detach-console"));
    let application = wide_os(exe.as_os_str());
    let directory = wide_os(directory.as_os_str());
    let mut desktop = wide(r"winsta0\default");
    let mut token = std::ptr::null_mut();
    // SAFETY: The Windows API returns a primary token owned by this caller.
    if unsafe { WTSQueryUserToken(session, &mut token) } == 0 {
        return Err(format!(
            "WTSQueryUserToken: {}",
            std::io::Error::last_os_error()
        ));
    }
    let _token = unsafe { OwnedHandle::from_raw_handle(token) };
    // Verify actual access through the session token, including traversal of
    // the parent directories. Close every file before dropping impersonation.
    if unsafe { ImpersonateLoggedOnUser(token) } == 0 {
        return Err(format!(
            "ImpersonateLoggedOnUser: {}",
            std::io::Error::last_os_error()
        ));
    }
    let readable = [client, launcher, endpoint]
        .into_iter()
        .try_for_each(|path| {
            std::fs::File::open(path)
                .map(drop)
                .map_err(|error| (path, error))
        });
    if unsafe { RevertToSelf() } == 0 {
        // A service must not continue handling requests while impersonating.
        std::process::abort();
    }
    if let Err((path, error)) = readable {
        return Err(format!(
            "interactive user cannot read {}: {error}",
            path.display()
        ));
    }
    let mut environment = std::ptr::null_mut();
    if unsafe { CreateEnvironmentBlock(&mut environment, token, 0) } == 0 {
        return Err(format!(
            "CreateEnvironmentBlock: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: Both C structs permit a zeroed initial value, and each
    // string and the environment stay live until CreateProcessAsUserW returns.
    let mut startup: StartupInfoW = unsafe { std::mem::zeroed() };
    startup.size = std::mem::size_of::<StartupInfoW>() as u32;
    startup.desktop = desktop.as_mut_ptr();
    let mut info: ProcessInformation = unsafe { std::mem::zeroed() };
    let result = unsafe {
        CreateProcessAsUserW(
            token,
            application.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment,
            directory.as_ptr(),
            &mut startup,
            &mut info,
        )
    };
    let error = (result == 0).then(std::io::Error::last_os_error);
    unsafe { DestroyEnvironmentBlock(environment) };
    if let Some(error) = error {
        return Err(format!("CreateProcessAsUserW: {error}"));
    }
    unsafe {
        CloseHandle(info.thread);
        CloseHandle(info.process);
    }
    Ok(())
}

/// One machine tray per Windows session, including when Startup or the
/// installer starts one at the same time as the service.
#[cfg(windows)]
pub(crate) struct MachineTrayLock(*mut c_void);

#[cfg(windows)]
impl MachineTrayLock {
    pub(crate) fn acquire() -> std::io::Result<Option<Self>> {
        const ALREADY_EXISTS: u32 = 183;
        const WAIT_ABANDONED: u32 = 0x80;
        const WAIT_TIMEOUT: u32 = 0x102;
        let name = wide(r"Local\agent-utils-farmd-machine-tray");
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(std::io::Error::from_raw_os_error(error as i32));
        }
        if error == ALREADY_EXISTS {
            // An old tray starts its replacement just before it closes.
            match unsafe { WaitForSingleObject(handle, 5_000) } {
                0 | WAIT_ABANDONED => {}
                state => {
                    let error = std::io::Error::last_os_error();
                    unsafe { CloseHandle(handle) };
                    return if state == WAIT_TIMEOUT {
                        Ok(None)
                    } else {
                        Err(error)
                    };
                }
            }
        }
        Ok(Some(Self(handle)))
    }
}

#[cfg(windows)]
impl Drop for MachineTrayLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

/// Enumerate active interactive console and Remote Desktop sessions.
#[cfg(windows)]
pub(crate) fn active_interactive_sessions() -> Option<Vec<u32>> {
    const WTS_ACTIVE: i32 = 0;
    let mut sessions = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: The null server selects this host. The out-pointers are
    // valid and Windows owns the returned buffer until WTSFreeMemory.
    if unsafe { WTSEnumerateSessionsW(std::ptr::null_mut(), 0, 1, &mut sessions, &mut count) } == 0
    {
        return None;
    }
    if sessions.is_null() {
        return (count == 0).then(Vec::new);
    }
    let active = unsafe {
        std::slice::from_raw_parts(sessions, count as usize)
            .iter()
            .filter(|session| session.id != 0 && session.state == WTS_ACTIVE)
            .map(|session| session.id)
            .collect()
    };
    unsafe { WTSFreeMemory(sessions.cast()) };
    Some(active)
}

/// Whether another Windows user account currently owns the active physical
/// console session (fast user switching), so the farm stays in Light mode
/// instead of ramping to Full while this session is disconnected.
#[cfg(windows)]
pub(crate) fn other_user_at_console() -> bool {
    let mut my_session = 0u32;
    // SAFETY: `my_session` is a valid aligned out-pointer.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut my_session) } != 0;
    let active = unsafe { WTSGetActiveConsoleSessionId() };
    console_owned_by_other_session(ok.then_some(my_session), active)
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct DesktopRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
#[repr(C)]
struct MonitorInfo {
    size: u32,
    monitor: DesktopRect,
    work: DesktopRect,
    flags: u32,
}

/// The shell's explicit Direct3D full-screen verdict. Its generic busy
/// verdict also includes borderless desktop windows.
pub(crate) fn fullscreen_state_is_active(quns: u32) -> bool {
    quns == 3
}

#[cfg(windows)]
pub(crate) fn fullscreen_app_active() -> bool {
    let mut quns = 0u32;
    if unsafe { SHQueryUserNotificationState(&mut quns) } != 0 || !fullscreen_state_is_active(quns)
    {
        return false;
    }
    let foreground = unsafe { GetForegroundWindow() };
    let taskbar = unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), std::ptr::null()) };
    if foreground.is_null() || taskbar.is_null() {
        return false;
    }
    let monitor = unsafe { MonitorFromWindow(foreground, 0) };
    if monitor.is_null() || monitor != unsafe { MonitorFromWindow(taskbar, 0) } {
        return false;
    }
    let mut rect = DesktopRect::default();
    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: DesktopRect::default(),
        work: DesktopRect::default(),
        flags: 0,
    };
    (unsafe {
        GetWindowRect(foreground, &mut rect) != 0 && GetMonitorInfoW(monitor, &mut info) != 0
    }) && rect.left <= info.monitor.left
        && rect.top <= info.monitor.top
        && rect.right >= info.monitor.right
        && rect.bottom >= info.monitor.bottom
}

#[cfg(windows)]
pub(crate) fn running_wsl_totals() -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let run = |args: &[&str]| -> Result<String, String> {
        let mut child = Command::new(system32_exe("wsl.exe"))
            .args(args)
            .creation_flags(0x0800_0000)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.try_wait().map_err(|e| e.to_string())?.is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("WSL probe timed out".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err("WSL probe unavailable".into());
        }
        if out.stdout.contains(&0) || out.stdout.starts_with(&[0xff, 0xfe]) {
            let words: Vec<u16> = out
                .stdout
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            Ok(String::from_utf16_lossy(&words)
                .trim_start_matches('\u{feff}')
                .to_string())
        } else {
            String::from_utf8(out.stdout).map_err(|e| e.to_string())
        }
    };
    let running = run(&["--list", "--running", "--quiet"])?;
    let mut names = running.lines().map(str::trim).filter(|s| !s.is_empty());
    let distro = names.next().ok_or("no running WSL distribution")?;
    if names.next().is_some() {
        return Err("more than one WSL distribution is running".into());
    }
    run(&[
        "--distribution",
        distro,
        "--exec",
        "/bin/sh",
        "-c",
        "getconf _NPROCESSORS_ONLN; head -n 1 /proc/meminfo",
    ])
}

/// Parse the PID from a Windows GPU Engine counter instance name such as
/// `pid_4200_luid_0x00000000_0x0000f123_phys_0_eng_0_engtype_3D`.
pub(crate) fn parse_gpu_engine_pid(instance: &str) -> Option<u32> {
    let rest = instance.strip_prefix("pid_")?;
    let digits = rest.split('_').next()?;
    digits.parse::<u32>().ok()
}

/// Exclude farmd itself and the WSL VM's host processes from the non-farm
/// desktop GPU 3D utilization sum, so farm GPU workloads inside WSL never
/// falsely trigger "desktop user is gaming". Windows charges the VM's GPU use
/// to its worker process (`vmwp.exe`), its memory to `vmmem`/`vmmemWSL`.
pub(crate) fn is_farm_or_wsl_image(image_name: &str) -> bool {
    let base = image_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(image_name)
        .to_ascii_lowercase();
    base == "farmd.exe" || base == "vmwp.exe" || base.starts_with("vmmem")
}

/// Sum GPU 3D-engine utilization percentages across all non-excluded processes.
pub(crate) fn sum_non_farm_gpu_3d_utilization(
    instances: &[(&str, f64)],
    excluded_pids: &[u32],
) -> u32 {
    let mut total = 0.0f64;
    for (name, pct) in instances {
        if !pct.is_finite() || *pct <= 0.0 {
            continue;
        }
        let Some(pid) = parse_gpu_engine_pid(name) else {
            continue;
        };
        if pid == 0 || excluded_pids.contains(&pid) {
            continue;
        }
        total += *pct;
    }
    total.round().clamp(0.0, 100.0) as u32
}

/// Sample non-farm Windows GPU 3D-engine utilization (%) via PDH performance
/// counters (`\GPU Engine(*engtype_3D)\Utilization Percentage`). Uses a
/// persistent PDH query cached across calls (refreshed at most once every 2 s)
/// so it never blocks the tray message loop.
#[cfg(windows)]
pub(crate) fn non_farm_gpu_3d_percent() -> Option<u32> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    struct PdhSampler {
        query: *mut c_void,
        counter: *mut c_void,
        last_sample: Option<Instant>,
        last_value: Option<u32>,
    }
    // SAFETY: `PdhSampler` is only accessed while holding the global `Mutex`.
    unsafe impl Send for PdhSampler {}

    static SAMPLER: OnceLock<Mutex<Option<PdhSampler>>> = OnceLock::new();
    let lock = SAMPLER.get_or_init(|| {
        let mut query: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid out pointer.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
            return Mutex::new(None);
        }
        let path = wide(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
        let mut counter: *mut c_void = std::ptr::null_mut();
        // SAFETY: `query` is open and `path` is NUL-terminated UTF-16.
        if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } != 0
            || counter.is_null()
        {
            unsafe { PdhCloseQuery(query) };
            return Mutex::new(None);
        }
        // Prime the rate counter with an initial baseline sample.
        unsafe { PdhCollectQueryData(query) };
        Mutex::new(Some(PdhSampler {
            query,
            counter,
            last_sample: Some(Instant::now()),
            last_value: Some(0),
        }))
    });

    let mut guard = lock.lock().ok()?;
    let sampler = guard.as_mut()?;
    if sampler
        .last_sample
        .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
    {
        return sampler.last_value;
    }
    // SAFETY: `sampler.query` is open and synchronized by `Mutex`.
    if unsafe { PdhCollectQueryData(sampler.query) } != 0 {
        return sampler.last_value;
    }
    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;
    let mut buf_size = 0u32;
    let mut item_count = 0u32;
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            sampler.counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            std::ptr::null_mut(),
        )
    };
    if status != PDH_MORE_DATA || buf_size == 0 || item_count == 0 || buf_size > 4 * 1024 * 1024 {
        sampler.last_sample = Some(Instant::now());
        sampler.last_value = Some(0);
        return Some(0);
    }
    let elem_size = std::mem::size_of::<PdhFmtCounterValueItemW>();
    let n_elems = (buf_size as usize).div_ceil(elem_size);
    let mut raw: Vec<PdhFmtCounterValueItemW> = Vec::with_capacity(n_elems);
    // SAFETY: POD C struct array zero-initialized to the requested byte capacity.
    let bytes_ptr = raw.as_mut_ptr();
    unsafe {
        std::ptr::write_bytes(bytes_ptr as *mut u8, 0, n_elems * elem_size);
    }
    let status2 = unsafe {
        PdhGetFormattedCounterArrayW(
            sampler.counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            bytes_ptr,
        )
    };
    if status2 != 0 {
        return sampler.last_value;
    }
    let count = (item_count as usize).min(n_elems);
    // SAFETY: PDH populated `count` valid `PdhFmtCounterValueItemW` items.
    let items = unsafe { std::slice::from_raw_parts(bytes_ptr, count) };
    let excluded = farm_and_wsl_pids();
    let mut owned: Vec<(String, f64)> = Vec::with_capacity(count);
    for it in items {
        if it.fmt_value.c_status != 0 || it.sz_name.is_null() {
            continue;
        }
        // SAFETY: `sz_name` points into `raw`'s PDH string table (NUL-terminated).
        let mut len = 0usize;
        unsafe {
            while len < 512 && *it.sz_name.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(it.sz_name, len) };
        let name = String::from_utf16_lossy(slice);
        owned.push((name, it.fmt_value.double_value));
    }
    let refs: Vec<(&str, f64)> = owned.iter().map(|(s, v)| (s.as_str(), *v)).collect();
    let pct = sum_non_farm_gpu_3d_utilization(&refs, &excluded);
    sampler.last_sample = Some(Instant::now());
    sampler.last_value = Some(pct);
    Some(pct)
}

#[cfg(windows)]
fn process_snapshot() -> Result<Vec<(u32, String)>, std::io::Error> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap as isize == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let mut entries = Vec::new();
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            let nul = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            entries.push((
                entry.th32_process_id,
                String::from_utf16_lossy(&entry.sz_exe_file[..nul]),
            ));
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snap) };
    Ok(entries)
}

#[cfg(windows)]
fn farm_and_wsl_pids() -> Vec<u32> {
    let mut out = vec![unsafe { GetCurrentProcessId() }];
    out.extend(
        process_snapshot()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(pid, name)| is_farm_or_wsl_image(&name).then_some(pid)),
    );
    out
}

#[cfg(windows)]
pub(crate) struct WslVmPriorityReading {
    pub(crate) pid: u32,
    pub(crate) previous: &'static str,
    pub(crate) current: &'static str,
    pub(crate) error: Option<std::io::Error>,
}

#[cfg(windows)]
fn priority_label(value: u32) -> &'static str {
    match value {
        0x0000_0040 => "Idle",
        0x0000_4000 => "Below normal",
        0x0000_0020 => "Normal",
        0x0000_8000 => "Above normal",
        0x0000_0080 => "High",
        0x0000_0100 => "Realtime",
        _ => "Unknown",
    }
}

#[cfg(windows)]
pub(crate) fn reconcile_wsl_vm_priority(
    target: Option<crate::machine_service::WslPriorityTarget>,
) -> Result<Option<WslVmPriorityReading>, std::io::Error> {
    use crate::machine_service::WslPriorityTarget;
    const QUERY_LIMITED: u32 = 0x1000;
    const SET_INFORMATION: u32 = 0x0200;
    fn is_vm_image(name: &str) -> bool {
        name.eq_ignore_ascii_case("vmmemWSL") || name.eq_ignore_ascii_case("vmmemWSL.exe")
    }
    fn require_service_session(pid: u32) -> Result<(), std::io::Error> {
        let mut session = u32::MAX;
        if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if session != 0 {
            return Err(std::io::Error::other("WSL VM process is outside session 0"));
        }
        Ok(())
    }
    let entries = process_snapshot()?;
    let mut matches = entries.iter().filter(|(_, name)| is_vm_image(name));
    let Some((pid, _)) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(std::io::Error::other("multiple WSL VM processes matched"));
    }
    require_service_session(*pid)?;
    let rights = QUERY_LIMITED | if target.is_some() { SET_INFORMATION } else { 0 };
    let mut process = unsafe { OpenProcess(rights, 0, *pid) };
    let mut set_error = None;
    if process.is_null() && target.is_some() {
        set_error = Some(std::io::Error::last_os_error());
        process = unsafe { OpenProcess(QUERY_LIMITED, 0, *pid) };
    }
    if process.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let result = (|| {
        // Hold the process handle while confirming the exact image and
        // service session, so a restarted VM cannot redirect the setter.
        if !process_snapshot()?
            .iter()
            .any(|(id, name)| id == pid && is_vm_image(name))
        {
            return Ok(None);
        }
        require_service_session(*pid)?;
        let previous = unsafe { GetPriorityClass(process) };
        if previous == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let desired = match target {
            Some(WslPriorityTarget::BelowNormal) => 0x0000_4000,
            Some(WslPriorityTarget::Normal) => 0x0000_0020,
            None => previous,
        };
        if desired == previous {
            set_error = None;
        } else if set_error.is_none() && unsafe { SetPriorityClass(process, desired) } == 0 {
            set_error = Some(std::io::Error::last_os_error());
        }
        let current = unsafe { GetPriorityClass(process) };
        if current == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Some(WslVmPriorityReading {
            pid: *pid,
            previous: priority_label(previous),
            current: priority_label(current),
            error: set_error,
        }))
    })();
    unsafe { CloseHandle(process) };
    result
}

/// Format a Unix epoch millisecond timestamp as local wall-clock time (e.g. `5:12 PM`).
#[cfg(windows)]
pub(crate) fn local_clock_hhmm_for_unix_ms(unix_ms: u64) -> Option<String> {
    // Windows FILETIME epoch is 1601-01-01 (11644473600 s before 1970-01-01), in 100 ns ticks.
    const EPOCH_DIFF_MS: u64 = 11_644_473_600_000;
    let ticks = unix_ms.checked_add(EPOCH_DIFF_MS)?.checked_mul(10_000)?;
    let utc = FileTime {
        low_date_time: ticks as u32,
        high_date_time: (ticks >> 32) as u32,
    };
    let mut local = FileTime {
        low_date_time: 0,
        high_date_time: 0,
    };
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return None;
    }
    let mut st: SystemTime = unsafe { std::mem::zeroed() };
    if unsafe { FileTimeToSystemTime(&local, &mut st) } == 0 {
        return None;
    }
    Some(crate::tray::format_clock_12h(st.hour, st.minute))
}

/// Clear `HANDLE_FLAG_INHERIT` on this process's standard input, output,
/// and error handles so detached children spawned via `std::process::Command`
/// (which calls `CreateProcessW` with `bInheritHandles = TRUE` whenever any
/// std handle is redirected) cannot inherit the parent shell's pipes and
/// wedge callers waiting for EOF.
#[cfg(windows)]
pub(crate) fn disable_std_handle_inheritance() {
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    let invalid = (-1isize) as *mut c_void;
    for kind in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: `GetStdHandle` returns either null, `INVALID_HANDLE_VALUE`,
        // or a valid handle belonging to this process.
        let h = unsafe { GetStdHandle(kind) };
        if !h.is_null() && h != invalid {
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// Pure case-insensitive check that a running executable path sits inside
/// the managed `prefix` directory and is a `farmd` binary (current or backup).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn image_is_under_prefix(image: &str, prefix: &str) -> bool {
    fn norm(s: &str) -> String {
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(s);
        stripped
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    let img = norm(image);
    let pref = norm(prefix);
    if pref.is_empty() || !img.starts_with(&pref) {
        return false;
    }
    let rest = &img[pref.len()..];
    if !rest.starts_with('\\') {
        return false;
    }
    let fname = rest.rsplit('\\').next().unwrap_or("");
    fname == "farmd.exe" || fname == "farmd.exe.prev" || fname.starts_with(".farmd-backup-")
}

/// Terminate any other running `farmd.exe` processes launched from inside
/// `prefix` (e.g. orphaned `dashboard --handoff` or tray processes) and wait
/// briefly for the OS to release their image locks before upgrade or uninstall.
#[cfg(windows)]
pub(crate) fn terminate_processes_under(prefix: &Path) -> usize {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let invalid = (-1isize) as *mut c_void;
    let canonical = std::fs::canonicalize(prefix).unwrap_or_else(|_| prefix.to_path_buf());
    let pref_str = canonical.to_string_lossy().into_owned();
    let self_pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == invalid {
        return 0;
    }
    let mut terminated = 0usize;
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) } != 0;
    while ok {
        let pid = entry.th32_process_id;
        if pid != 0 && pid != self_pid {
            let h = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            if !h.is_null() {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                if unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } != 0 {
                    let img = String::from_utf16_lossy(&buf[..len as usize]);
                    if image_is_under_prefix(&img, &pref_str)
                        && unsafe { TerminateProcess(h, 0) } != 0
                    {
                        unsafe { WaitForSingleObject(h, 2000) };
                        terminated += 1;
                    }
                }
                unsafe { CloseHandle(h) };
            }
        }
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        ok = unsafe { Process32NextW(snap, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snap) };
    terminated
}

/// Register a per-user Windows Apps & Features Uninstall entry under
/// Register a per-user Windows Apps & Features Uninstall entry under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd`
/// (requires no administrator elevation).
#[cfg(windows)]
pub(crate) fn register_windows_uninstall_entry(prefix: &Path, version: &str) {
    register_windows_uninstall_scope(prefix, version, false);
}

/// Register a Windows Apps & Features Uninstall entry (HKCU for per-user,
/// HKLM for all-users machine installs).
#[cfg(windows)]
pub(crate) fn register_windows_uninstall_scope(prefix: &Path, version: &str, all_users: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let key = if all_users {
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd"
    } else {
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd"
    };
    let exe = prefix.join("bin").join("farmd.exe");
    let scope_flag = if all_users { " --scope machine" } else { "" };
    let uninstall_cmd = format!("\"{}\" install gui --uninstall{scope_flag}", exe.display());
    let quiet_cmd = format!("\"{}\" uninstall --yes{scope_flag}", exe.display());
    let install_loc = prefix.display().to_string();
    let display_name = if all_users {
        "farmd (job farm client — all users)"
    } else {
        "farmd (job farm client)"
    };
    let entries: &[(&str, &str, &str)] = &[
        ("DisplayName", "REG_SZ", display_name),
        ("DisplayVersion", "REG_SZ", version),
        ("Publisher", "REG_SZ", "farmd"),
        ("InstallLocation", "REG_SZ", &install_loc),
        ("UninstallString", "REG_SZ", &uninstall_cmd),
        ("QuietUninstallString", "REG_SZ", &quiet_cmd),
        ("NoModify", "REG_DWORD", "1"),
        ("NoRepair", "REG_DWORD", "1"),
    ];
    let reg_exe = system32_exe("reg.exe");
    for (name, kind, val) in entries {
        let _ = std::process::Command::new(&reg_exe)
            .args(["add", key, "/v", name, "/t", kind, "/d", val, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Remove the Windows Apps & Features Uninstall entry for the specified scope.
#[cfg(windows)]
pub(crate) fn unregister_windows_uninstall_scope(all_users: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let key = if all_users {
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd"
    } else {
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd"
    };
    let _ = std::process::Command::new(system32_exe("reg.exe"))
        .args(["delete", key, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Return the current process token's user SID string (`S-1-5-21-...`) via
/// Win32 APIs without spawning `whoami.exe`.
#[cfg(windows)]
fn current_user_sid_string() -> Result<String, String> {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    let mut tok: *mut c_void = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) } == 0 {
        return Err(format!(
            "token-file-permissions: OpenProcessToken failed ({})",
            unsafe { GetLastError() }
        ));
    }
    let res = (|| -> Result<String, String> {
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(tok, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 || needed > 64 * 1024 {
            return Err("token-file-permissions: GetTokenInformation size invalid".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if unsafe {
            GetTokenInformation(
                tok,
                TOKEN_USER_CLASS,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        } == 0
        {
            return Err(format!(
                "token-file-permissions: GetTokenInformation failed ({})",
                unsafe { GetLastError() }
            ));
        }
        let user = unsafe { &*(buf.as_ptr().cast::<TokenUser>()) };
        let mut str_ptr: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user.user.sid, &mut str_ptr) } == 0 || str_ptr.is_null()
        {
            return Err(format!(
                "token-file-permissions: ConvertSidToStringSidW failed ({})",
                unsafe { GetLastError() }
            ));
        }
        let mut len = 0usize;
        while unsafe { *str_ptr.add(len) } != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(str_ptr, len) });
        unsafe { LocalFree(str_ptr.cast()) };
        if !sid.starts_with("S-1-") {
            return Err("token-file-permissions: unexpected SID format".into());
        }
        Ok(sid)
    })();
    unsafe { CloseHandle(tok) };
    res
}

/// Atomically create a file with an owner-only protected DACL from the instant
/// of creation (zero plaintext ACL race window, zero external `whoami`/`icacls`
/// subprocesses — HIGH-6), write `bytes`, verify the DACL, and replace `path`.
#[cfg(windows)]
pub(crate) fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    const SDDL_REVISION_1: u32 = 1;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    let sid = current_user_sid_string()?;
    let sddl = wide(&format!("D:P(A;;FA;;;{sid})"));
    let mut sd: *mut c_void = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
        || sd.is_null()
    {
        return Err(format!(
            "token-file-permissions: failed to build owner-only security descriptor ({})",
            unsafe { GetLastError() }
        ));
    }

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("client.token"),
        std::process::id()
    );
    let tmp = path.with_file_name(tmp_name);
    let tmp_w = wide_os(tmp.as_os_str());
    let sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd,
        b_inherit_handle: 0,
    };

    let write_res = (|| -> Result<(), String> {
        let handle = unsafe {
            CreateFileW(
                tmp_w.as_ptr(),
                GENERIC_WRITE,
                0,
                &sa,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "token write {}: CreateFileW failed ({})",
                tmp.display(),
                unsafe { GetLastError() }
            ));
        }
        let mut offset = 0usize;
        while offset < bytes.len() {
            let chunk = &bytes[offset..bytes.len().min(offset + 65536)];
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    chunk.as_ptr(),
                    chunk.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                let err = unsafe { GetLastError() };
                unsafe { CloseHandle(handle) };
                return Err(format!(
                    "token write {}: WriteFile failed ({err})",
                    tmp.display()
                ));
            }
            offset += written as usize;
        }
        let flushed = unsafe { FlushFileBuffers(handle) };
        let flush_err = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        if flushed == 0 {
            return Err(format!(
                "token write {}: FlushFileBuffers failed ({flush_err})",
                tmp.display()
            ));
        }
        token_file_private(&tmp)?;
        let dst_w = wide_os(path.as_os_str());
        if unsafe {
            MoveFileExW(
                tmp_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(format!(
                "token rename {}: MoveFileExW failed ({})",
                path.display(),
                unsafe { GetLastError() }
            ));
        }
        token_file_private(path)
    })();
    unsafe { LocalFree(sd) };
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

/// Atomically write a machine-level token file on Windows whose protected
/// DACL allows ONLY `SYSTEM` and built-in `Administrators` (`D:P(A;;FA;;;SY)(A;;FA;;;BA)`),
/// so signed-in non-admin users can never read the farm credential.
#[cfg(windows)]
pub(crate) fn write_admin_only_token_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("token dir {}: {e}", parent.display()))?;
        }
    }
    write_file_with_sddl(path, bytes, "D:P(A;;FA;;;SY)(A;;FA;;;BA)", true)
}

/// Publish files that the signed-in users' trays need. Interactive users
/// receive read access only. Use this for the bridge endpoint and public
/// client settings, never for the farm server credential or service config.
#[cfg(windows)]
pub(crate) fn write_interactive_read_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file_with_sddl(
        path,
        bytes,
        "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;IU)",
        false,
    )
}

#[cfg(windows)]
fn write_file_with_sddl(
    path: &Path,
    bytes: &[u8],
    sddl_str: &str,
    private: bool,
) -> Result<(), String> {
    const SDDL_REVISION_1: u32 = 1;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_NEW: u32 = 1;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    let mut suffix = [0; 12];
    random_bytes(&mut suffix)?;
    let sddl = wide(sddl_str);
    let mut sd: *mut c_void = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
        || sd.is_null()
    {
        return Err(format!(
            "token-file-permissions: failed to build security descriptor ({})",
            unsafe { GetLastError() }
        ));
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("client.token"),
        crate::hex(&suffix)
    );
    let tmp = path.with_file_name(tmp_name);
    let tmp_w = wide_os(tmp.as_os_str());
    let sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sd,
        b_inherit_handle: 0,
    };
    let mut created = false;
    let write_res = (|| -> Result<(), String> {
        let handle = unsafe {
            CreateFileW(
                tmp_w.as_ptr(),
                GENERIC_WRITE,
                0,
                &sa,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "token write {}: CreateFileW failed ({})",
                tmp.display(),
                unsafe { GetLastError() }
            ));
        }
        created = true;
        let mut offset = 0usize;
        while offset < bytes.len() {
            let chunk = &bytes[offset..bytes.len().min(offset + 65536)];
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    chunk.as_ptr(),
                    chunk.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                let err = unsafe { GetLastError() };
                unsafe { CloseHandle(handle) };
                return Err(format!(
                    "token write {}: WriteFile failed ({err})",
                    tmp.display()
                ));
            }
            offset += written as usize;
        }
        let flushed = unsafe { FlushFileBuffers(handle) };
        let flush_err = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        if flushed == 0 {
            return Err(format!(
                "token write {}: FlushFileBuffers failed ({flush_err})",
                tmp.display()
            ));
        }
        if private {
            token_file_private(&tmp)?;
        }
        let dst_w = wide_os(path.as_os_str());
        if unsafe {
            MoveFileExW(
                tmp_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(format!(
                "token rename {}: MoveFileExW failed ({})",
                path.display(),
                unsafe { GetLastError() }
            ));
        }
        if private {
            token_file_private(path)?;
        }
        Ok(())
    })();
    unsafe { LocalFree(sd) };
    if created && write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

/// Lock an existing private key file's DACL to the current user only
/// (matching `token_file_private`), invoking `%SystemRoot%\System32\icacls.exe`
/// explicitly to prevent binary planting (HIGH-6).
#[cfg(windows)]
pub(crate) fn lock_token_file_to_owner(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let sid = current_user_sid_string()?;
    let owner_arg = format!("*{sid}");
    let grant_arg = format!("*{sid}:(F)");
    let icacls_exe = system32_exe("icacls.exe");
    let set_owner = std::process::Command::new(&icacls_exe)
        .arg(path)
        .args(["/setowner", &owner_arg])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("token-file-permissions: icacls /setowner failed: {e}"))?;
    if !set_owner.status.success() {
        return Err(format!(
            "token-file-permissions: could not set owner on {}",
            path.display()
        ));
    }
    let lock = std::process::Command::new(&icacls_exe)
        .arg(path)
        .args(["/inheritance:r", "/grant:r", &grant_arg])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("token-file-permissions: icacls /grant failed: {e}"))?;
    if !lock.status.success() {
        return Err(format!(
            "token-file-permissions: could not restrict permissions on {}",
            path.display()
        ));
    }
    token_file_private(path)
}

/// The Windows answer to a mode-600 token file: fetch the file's
/// security descriptor and judge its DACL. A descriptor that can't
/// be read refuses by name, because a token whose privacy is
/// unknown isn't a private token.
#[cfg(windows)]
pub(crate) fn token_file_private(path: &Path) -> Result<(), String> {
    check_descriptor(&file_security_descriptor(path)?, path)
}

#[cfg(windows)]
fn file_security_descriptor(path: &Path) -> Result<Vec<u8>, String> {
    const SE_FILE_OBJECT: u32 = 1;
    const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    let unreadable = |why: String| format!("token-file-unreadable: {}: {why}", path.display());
    let name = wide_os(path.as_os_str());
    if name[..name.len() - 1].contains(&0) {
        return Err(unreadable("the path holds a NUL".into()));
    }
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    // SAFETY: the name is NUL-terminated and lives across the call.
    // Owner and DACL are asked for and left inside the descriptor
    // rather than taken as separate pointers, so the pure parser
    // below judges the same bytes a test can build.
    let code = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if code != 0 {
        return Err(unreadable(format!(
            "GetNamedSecurityInfoW failed with Windows error {code}, so who can \
             read the token isn't known"
        )));
    }
    if descriptor.is_null() {
        return Err(unreadable(
            "GetNamedSecurityInfoW answered no security descriptor".into(),
        ));
    }
    // The descriptor's own header doesn't carry a length, and its
    // offsets are only worth trusting inside one, so the length
    // comes from advapi32 too. The bytes are copied out and the
    // allocation freed before anything parses them.
    // SAFETY: the descriptor is the live allocation the call above
    // returned, and it's freed exactly once on every path below.
    let len = unsafe { GetSecurityDescriptorLength(descriptor) };
    let bytes = usize::try_from(len)
        .ok()
        .filter(|n| *n <= 1024 * 1024)
        .map(|n| {
            // SAFETY: `n` is the length advapi32 reports for this
            // allocation, capped above against a nonsense answer.
            unsafe { std::slice::from_raw_parts(descriptor.cast::<u8>(), n) }.to_vec()
        });
    unsafe { LocalFree(descriptor) };
    let Some(bytes) = bytes else {
        return Err(unreadable(format!(
            "the security descriptor claims {len} bytes, which no file's does"
        )));
    };
    Ok(bytes)
}

/// One security identifier. The revision isn't kept: only revision
/// 1 exists, and the parser refuses anything else rather than
/// carrying a number it can't judge.
#[derive(PartialEq, Eq)]
struct Sid {
    authority: u64,
    sub: Vec<u32>,
}

impl Sid {
    /// The `S-1-...` spelling Windows itself shows, so a refusal
    /// names a principal the reader can find in the file's
    /// properties.
    fn name(&self) -> String {
        let mut out = format!("S-1-{}", self.authority);
        for n in &self.sub {
            out.push_str(&format!("-{n}"));
        }
        out
    }
}

fn bytes_at(bytes: &[u8], at: usize, len: usize) -> Option<&[u8]> {
    bytes.get(at..at.checked_add(len)?)
}
fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes_at(bytes, at, 2)?.try_into().ok()?))
}
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes_at(bytes, at, 4)?.try_into().ok()?))
}

/// A SID at the front of `bytes`, which the caller has already cut
/// to the container the SID has to fit inside.
fn parse_sid(bytes: &[u8]) -> Option<Sid> {
    let count = usize::from(*bytes.get(1)?);
    // Fifteen sub-authorities is the format's own ceiling.
    if *bytes.first()? != 1 || count > 15 {
        return None;
    }
    let bytes = bytes_at(bytes, 0, 8 + 4 * count)?;
    Some(Sid {
        // The identifier authority is the one big-endian field here.
        authority: bytes[2..8]
            .iter()
            .fold(0u64, |n, b| n * 256 + u64::from(*b)),
        sub: (0..count)
            .map(|i| u32_at(bytes, 8 + 4 * i))
            .collect::<Option<Vec<u32>>>()?,
    })
}

/// Principals that stand for whoever shows up rather than a person:
/// Everyone, Creator Owner and Group, batch, interactive, service,
/// anonymous, authenticated users, local accounts (with and without
/// administrators), and the built-in Users and Guests. As an ACE
/// they'd refuse anyway for not being trusted; as the owner they're
/// the hole, because an owner may always rewrite the DACL.
fn broad(sid: &Sid) -> bool {
    matches!(
        (sid.authority, sid.sub.as_slice()),
        (1, [0])
            | (3, [0] | [1])
            | (
                5,
                [3] | [4] | [6] | [7] | [11] | [113] | [114] | [32, 545] | [32, 546]
            )
    )
}

/// Judge one self-relative security descriptor: a DACL has to be
/// there, and no allow ACE beyond the owner, SYSTEM, and the
/// built-in Administrators may carry a way to read the token.
/// SYSTEM and Administrators already own the machine, so refusing
/// them would only teach people to strip the ACL Windows gives
/// every file in a profile. Owner Rights counts as the owner,
/// because that's who it names.
///
/// A deny ACE grants nothing, and an inherit-only ACE doesn't
/// apply to the file itself, so neither counts. The check doesn't
/// lean on a deny to cancel an allow, either: working out the
/// effective access in full is the kernel's job, and a private
/// token shouldn't need the answer.
fn check_descriptor(bytes: &[u8], path: &Path) -> Result<(), String> {
    const SE_DACL_PRESENT: u16 = 0x0004;
    const SE_SELF_RELATIVE: u16 = 0x8000;
    const ACCESS_ALLOWED: u8 = 0;
    const ACCESS_DENIED: u8 = 1;
    const INHERIT_ONLY: u8 = 0x08;
    // Ways to read the token, or to get there. `FILE_READ_DATA` is
    // the read itself, and it already covers `FILE_ALL_ACCESS` and
    // `FILE_GENERIC_READ`, which aren't bits of their own but
    // bundles holding it. The generic bits are usually mapped to
    // specific ones before a DACL is stored, so they're checked
    // anyway rather than assumed away. `WRITE_DAC` and
    // `WRITE_OWNER` belong here too, since either one lets its
    // holder grant itself the read it wasn't given.
    const FILE_READ_DATA: u32 = 0x0000_0001;
    const WRITE_DAC: u32 = 0x0004_0000;
    const WRITE_OWNER: u32 = 0x0008_0000;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    const READ_ISH: u32 =
        FILE_READ_DATA | WRITE_DAC | WRITE_OWNER | MAXIMUM_ALLOWED | GENERIC_ALL | GENERIC_READ;
    let unreadable = |why: &str| format!("token-file-unreadable: {}: {why}", path.display());
    let permissions = |why: String| format!("token-file-permissions: {} {why}", path.display());
    // Revision, a spare byte, control, then owner, group, SACL, and
    // DACL as offsets from the front. Without the self-relative bit
    // those last four are pointers into another process's memory.
    let malformed = || {
        unreadable("the security descriptor doesn't parse, so who can read the token isn't known")
    };
    if bytes.len() < 20 || bytes[0] != 1 {
        return Err(malformed());
    }
    let control = u16_at(bytes, 2).ok_or_else(malformed)?;
    if control & SE_SELF_RELATIVE == 0 {
        return Err(unreadable(
            "the security descriptor isn't self-relative, so its owner and DACL \
             can't be read from it",
        ));
    }
    let owner_at =
        usize::try_from(u32_at(bytes, 4).ok_or_else(malformed)?).map_err(|_| malformed())?;
    let owner = bytes
        .get(owner_at..)
        .filter(|_| owner_at >= 20)
        .and_then(parse_sid)
        .ok_or_else(malformed)?;
    if broad(&owner) {
        return Err(permissions(format!(
            "is owned by {}, and an owner may always rewrite the DACL; \
             give the token back to your own account",
            owner.name()
        )));
    }
    let dacl_at =
        usize::try_from(u32_at(bytes, 16).ok_or_else(malformed)?).map_err(|_| malformed())?;
    if control & SE_DACL_PRESENT == 0 || dacl_at == 0 {
        return Err(permissions(
            "has no DACL, which Windows reads as everyone may do everything; \
             set permissions that name only you"
                .into(),
        ));
    }
    if dacl_at < 20 {
        return Err(malformed());
    }
    // The ACL: revision, a spare byte, its whole size, and how many
    // ACEs it holds. Everything below stays inside that size.
    let acl_len = dacl_at
        .checked_add(2)
        .and_then(|at| u16_at(bytes, at))
        .map(usize::from)
        .ok_or_else(malformed)?;
    let acl = bytes_at(bytes, dacl_at, acl_len)
        .filter(|a| a.len() >= 8 && matches!(a[0], 2..=4))
        .ok_or_else(malformed)?;
    let mut at = 8;
    for _ in 0..u16_at(acl, 4).ok_or_else(malformed)? {
        let (kind, flags) = (
            *acl.get(at).ok_or_else(malformed)?,
            *acl.get(at + 1).ok_or_else(malformed)?,
        );
        let len = usize::from(u16_at(acl, at + 2).ok_or_else(malformed)?);
        let ace = bytes_at(acl, at, len)
            .filter(|a| a.len() >= 8)
            .ok_or_else(malformed)?;
        at += len;
        // Object, callback, and conditional ACEs can grant a read
        // this parser would have to guess at, so an ACE kind it
        // doesn't know is a refusal rather than a skip.
        if !matches!(kind, ACCESS_ALLOWED | ACCESS_DENIED) {
            return Err(permissions(format!(
                "carries an ACE of type {kind}, which this client can't judge; \
                 simplify the file's permissions to plain allow and deny entries"
            )));
        }
        let mask = u32_at(ace, 4).ok_or_else(malformed)?;
        let sid = parse_sid(&ace[8..]).ok_or_else(malformed)?;
        let trusted = sid == owner
            || matches!(
                (sid.authority, sid.sub.as_slice()),
                (5, [18]) | (5, [32, 544]) | (3, [4])
            );
        if kind == ACCESS_ALLOWED && flags & INHERIT_ONLY == 0 && mask & READ_ISH != 0 && !trusted {
            return Err(permissions(format!(
                "grants {} a way to read it (access mask {mask:#010x}); only the \
                 owner, SYSTEM, and Administrators may read a token, so remove \
                 that entry from the file's permissions",
                sid.name()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The masks Windows actually stores, bundles included, beside
    // the generic bits it usually maps away first.
    const FILE_ALL_ACCESS: u32 = 0x001f_01ff;
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    /// Synchronize, read the permissions, read the attributes:
    /// everything a neighbour may learn without the token.
    const READ_LESS: u32 = 0x0010_0000 | 0x0002_0000 | 0x0000_0080;
    const ALLOWED: u8 = 0;
    const DENIED: u8 = 1;

    fn sid(authority: u64, sub: &[u32]) -> Vec<u8> {
        let mut out = vec![1, u8::try_from(sub.len()).unwrap()];
        out.extend_from_slice(&authority.to_be_bytes()[2..]);
        for n in sub {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out
    }
    fn everyone() -> Vec<u8> {
        sid(1, &[0])
    }
    fn me() -> Vec<u8> {
        sid(5, &[21, 1, 2, 3, 1001])
    }
    fn ace(kind: u8, flags: u8, mask: u32, sid: &[u8]) -> Vec<u8> {
        let mut out = vec![kind, flags];
        out.extend_from_slice(&u16::try_from(8 + sid.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&mask.to_le_bytes());
        out.extend_from_slice(sid);
        out
    }
    fn allow(mask: u32, sid: &[u8]) -> Vec<u8> {
        ace(ALLOWED, 0, mask, sid)
    }

    /// One self-relative descriptor: a twenty-byte header, the
    /// owner, and a DACL when one is named. `None` keeps the
    /// present bit with a zero offset, which is the null DACL.
    fn descriptor(owner: &[u8], dacl: Option<&[Vec<u8>]>) -> Vec<u8> {
        let mut out = vec![0u8; 20];
        out[0] = 1;
        out[2..4].copy_from_slice(&(0x8000u16 | 0x0004).to_le_bytes());
        out[4..8].copy_from_slice(&20u32.to_le_bytes());
        out.extend_from_slice(owner);
        if let Some(aces) = dacl {
            let at = u32::try_from(out.len()).unwrap();
            out[16..20].copy_from_slice(&at.to_le_bytes());
            let len = 8 + aces.iter().map(Vec::len).sum::<usize>();
            out.extend_from_slice(&[2, 0]);
            out.extend_from_slice(&u16::try_from(len).unwrap().to_le_bytes());
            out.extend_from_slice(&u16::try_from(aces.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            for ace in aces {
                out.extend_from_slice(ace);
            }
        }
        out
    }
    fn check(bytes: &[u8]) -> Result<(), String> {
        check_descriptor(bytes, Path::new("admin.token"))
    }

    #[cfg(windows)]
    #[test]
    fn machine_tray_files_grant_interactive_read_only_and_credentials_remain_private() {
        if !is_process_elevated() {
            eprintln!("SKIP machine tray DACL round trip: requires Windows elevation");
            return;
        }
        let directory =
            std::env::temp_dir().join(format!("farmd-machine-tray-dacl-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for name in ["client.json", "farmd-tray.cmd", "service-endpoint.json"] {
            let path = directory.join(name);
            write_interactive_read_file(&path, b"test").unwrap();
            let bytes = file_security_descriptor(&path).unwrap();
            let dacl = &bytes[u32_at(&bytes, 16).unwrap() as usize..];
            let mut offset = 8;
            let mut interactive_masks = Vec::new();
            for _ in 0..u16_at(dacl, 4).unwrap() {
                let len = usize::from(u16_at(dacl, offset + 2).unwrap());
                let entry = &dacl[offset..offset + len];
                if parse_sid(&entry[8..]).unwrap().name() == "S-1-5-4" {
                    assert_eq!(entry[0], ALLOWED);
                    interactive_masks.push(u32_at(entry, 4).unwrap());
                }
                offset += len;
            }
            assert_eq!(interactive_masks, [FILE_GENERIC_READ], "{name}");
            assert!(token_file_private(&path).is_err(), "{name}");
        }
        let token = directory.join("client.token");
        write_admin_only_token_file(&token, b"test").unwrap();
        token_file_private(&token).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_profile_token_passes_and_a_shared_one_refuses() {
        // What Windows gives a file in a profile: the owner,
        // SYSTEM, and Administrators, each with everything.
        let profile = descriptor(
            &me(),
            Some(&[
                allow(FILE_ALL_ACCESS, &me()),
                allow(FILE_ALL_ACCESS, &sid(5, &[18])),
                allow(FILE_ALL_ACCESS, &sid(5, &[32, 544])),
            ]),
        );
        assert_eq!(check(&profile), Ok(()));
        assert_eq!(
            check(&descriptor(&me(), Some(&[allow(FILE_ALL_ACCESS, &me())]))),
            Ok(()),
            "the owner alone"
        );
        assert_eq!(
            check(&descriptor(&me(), Some(&[]))),
            Ok(()),
            "an empty DACL grants nobody anything"
        );
        assert_eq!(
            check(&descriptor(
                &me(),
                Some(&[allow(FILE_ALL_ACCESS, &sid(3, &[4]))])
            )),
            Ok(()),
            "Owner Rights names the owner"
        );
        // One neighbour with a read is the whole failure, and the
        // refusal names the SID the reader will find in properties.
        let shared = descriptor(
            &me(),
            Some(&[
                allow(FILE_ALL_ACCESS, &me()),
                allow(FILE_GENERIC_READ, &everyone()),
            ]),
        );
        let err = check(&shared).unwrap_err();
        assert!(
            err.starts_with("token-file-permissions: admin.token"),
            "{err}"
        );
        assert!(err.contains("S-1-1-0"), "{err}");
        // Another ordinary account is no better than Everyone.
        let other = sid(5, &[21, 1, 2, 3, 1002]);
        assert!(check(&descriptor(
            &me(),
            Some(&[allow(FILE_GENERIC_READ, &other)])
        ))
        .is_err());
    }

    #[test]
    fn every_way_to_a_read_counts_and_nothing_short_of_it_does() {
        // The bundles, the generic bits a stored DACL usually
        // hasn't got, and the two rights that let a holder grant
        // itself the read. Each one alone has to refuse.
        for mask in [
            FILE_GENERIC_READ,
            FILE_ALL_ACCESS,
            GENERIC_READ,
            GENERIC_ALL,
            0x0000_0001, // FILE_READ_DATA by itself
            0x0004_0000, // WRITE_DAC
            0x0008_0000, // WRITE_OWNER
            0x0200_0000, // MAXIMUM_ALLOWED
        ] {
            let d = descriptor(&me(), Some(&[allow(mask, &everyone())]));
            assert!(check(&d).is_err(), "mask {mask:#010x} passed");
        }
        // A neighbour who may look at the file but not into it is
        // ordinary, and a deny grants nothing however wide it is.
        let harmless = descriptor(
            &me(),
            Some(&[
                ace(DENIED, 0, FILE_ALL_ACCESS, &everyone()),
                allow(READ_LESS, &everyone()),
                allow(FILE_ALL_ACCESS, &me()),
            ]),
        );
        assert_eq!(check(&harmless), Ok(()));
        // Inherit-only entries wait for children a file hasn't got,
        // so one doesn't reach the token itself.
        let inherited = descriptor(
            &me(),
            Some(&[ace(ALLOWED, 0x08, FILE_ALL_ACCESS, &everyone())]),
        );
        assert_eq!(check(&inherited), Ok(()));
        // A deny beside an allow doesn't cancel it here: the
        // kernel works out effective access, and this check asks
        // the simpler question a token should answer plainly.
        let argued = descriptor(
            &me(),
            Some(&[
                ace(DENIED, 0, FILE_ALL_ACCESS, &everyone()),
                allow(FILE_GENERIC_READ, &everyone()),
            ]),
        );
        assert!(check(&argued).is_err());
    }

    #[test]
    fn no_dacl_a_broad_owner_and_nonsense_all_refuse_by_name() {
        // The null DACL, both spellings: it's the most permissive
        // state Windows has, and it reads like an absence.
        let null = descriptor(&me(), None);
        let err = check(&null).unwrap_err();
        assert!(err.starts_with("token-file-permissions:"), "{err}");
        assert!(err.contains("no DACL"), "{err}");
        let mut absent = null.clone();
        absent[2..4].copy_from_slice(&0x8000u16.to_le_bytes());
        assert!(check(&absent).unwrap_err().contains("no DACL"));
        // Everyone as the owner would make the trusted ACE beside
        // it look private, and an owner can rewrite the DACL anyway.
        for owner in [everyone(), sid(5, &[32, 545]), sid(5, &[11])] {
            let err =
                check(&descriptor(&owner, Some(&[allow(FILE_ALL_ACCESS, &owner)]))).unwrap_err();
            assert!(err.contains("is owned by S-1-"), "{err}");
        }
        // An ACE kind the parser can't judge refuses rather than
        // being skipped, since a conditional allow is still an allow.
        let exotic = descriptor(&me(), Some(&[ace(9, 0, FILE_GENERIC_READ, &me())]));
        assert!(check(&exotic).unwrap_err().contains("ACE of type 9"));
        // Truncation and lying lengths are unreadable, not private.
        let whole = descriptor(&me(), Some(&[allow(FILE_ALL_ACCESS, &me())]));
        for cut in [0, 10, 20, whole.len() - 1] {
            let err = check(&whole[..cut]).unwrap_err();
            assert!(err.starts_with("token-file-unreadable:"), "{cut}: {err}");
        }
        let mut lying = whole.clone();
        let acl = 20 + me().len();
        lying[acl + 10..acl + 12].copy_from_slice(&0xffffu16.to_le_bytes());
        assert!(check(&lying)
            .unwrap_err()
            .starts_with("token-file-unreadable:"));
        let mut absolute = whole;
        absolute[2..4].copy_from_slice(&0x0004u16.to_le_bytes());
        assert!(check(&absolute)
            .unwrap_err()
            .contains("isn't self-relative"));
        assert_eq!(wide("aé"), vec![0x61, 0xe9, 0]);
    }

    #[test]
    fn image_prefix_matching_only_selects_farmd_under_prefix() {
        assert!(image_is_under_prefix(
            r"C:\Users\alice\AppData\Local\farmd\bin\farmd.exe",
            r"C:\Users\alice\AppData\Local\farmd"
        ));
        assert!(image_is_under_prefix(
            r"\\?\C:\Users\alice\AppData\Local\farmd\bin\FARMD.EXE.PREV",
            r"C:\Users\alice\AppData\Local\farmd\"
        ));
        assert!(!image_is_under_prefix(
            r"C:\Users\alice\Downloads\farmd.exe",
            r"C:\Users\alice\AppData\Local\farmd"
        ));
        assert!(!image_is_under_prefix(
            r"C:\Users\alice\AppData\Local\farmd-other\bin\farmd.exe",
            r"C:\Users\alice\AppData\Local\farmd"
        ));
        assert!(!image_is_under_prefix(
            r"C:\Users\alice\AppData\Local\farmd\bin\notepad.exe",
            r"C:\Users\alice\AppData\Local\farmd"
        ));
        assert_eq!(crate::tray::format_clock_12h(0, 5), "12:05 AM");
        assert_eq!(crate::tray::format_clock_12h(12, 0), "12:00 PM");
        assert_eq!(crate::tray::format_clock_12h(17, 12), "5:12 PM");
    }
}
