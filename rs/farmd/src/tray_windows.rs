//! Windows tray: `Shell_NotifyIconW` behind a registered window
//! class, with the Win32 bindings declared here so the binary gains
//! no dependency. Windows runs the client only, so this adapter
//! draws the same typed state the Linux one does and nothing here
//! touches a worker or a server.
//!
//! The window is a hidden top-level window rather than a
//! message-only one, because a message-only window never sees the
//! `TaskbarCreated` broadcast and the icon would stay gone after
//! Explorer restarts. The window procedure only records what
//! arrived; the pump in `wait` does the shell work, which keeps
//! reentrancy out of the procedure and keeps every shell call in
//! code that owns the adapter.
//!
//! The pure parts — tooltip truncation, icon bits, callback
//! classification, menu ids, and the FFI layouts — compile under
//! `test` on any platform, so the Linux suite exercises them even
//! though the FFI half is Windows-only.

use crate::tray::MenuItem;
use std::ffi::c_void;
use std::time::Duration;

#[cfg(windows)]
use crate::tray::{Adapter, TrayState};
#[cfg(windows)]
use std::cell::RefCell;
#[cfg(windows)]
use std::collections::VecDeque;
#[cfg(windows)]
use std::time::Instant;

/// The one icon this process registers. The shell reports it back
/// in the callback's `wparam`, and a callback naming any other id
/// isn't ours to act on.
const ICON_ID: u32 = 1;
/// The shell callback message, `WM_APP + 1`.
const WM_TRAY: u32 = 0x8000 + 1;
const WM_CONTEXTMENU: u32 = 0x007b;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;

type Hwnd = *mut c_void;
type Hicon = *mut c_void;
type WindowProc = Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

/// `NOTIFYICONDATAW` at its current size. `cb_size` tells the
/// shell which version of the struct it's reading, so the layout
/// has to be exact rather than merely big enough.
#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: Hwnd,
    id: u32,
    flags: u32,
    callback_message: u32,
    icon: Hicon,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    /// A union in the header: `uTimeout`, or `uVersion` for
    /// `NIM_SETVERSION`.
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: Guid,
    balloon_icon: Hicon,
}

/// `MSG`. The pump reads the message id and lets dispatch do the
/// rest, but `PeekMessageW` writes the whole struct.
#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: Point,
}

/// `WNDCLASSW`.
#[repr(C)]
struct WndClassW {
    style: u32,
    window_proc: WindowProc,
    cls_extra: i32,
    wnd_extra: i32,
    instance: *mut c_void,
    icon: Hicon,
    cursor: *mut c_void,
    background: *mut c_void,
    menu_name: *const u16,
    class_name: *const u16,
}

/// Custom IPC message allowing `farmd tray --invoke <action>` to drive the
/// running tray instance directly (reusing its persistent dashboard server).
#[cfg(windows)]
const WM_APP_INVOKE: u32 = 0x8002;

#[cfg_attr(not(windows), allow(dead_code))]
const INVOKE_ACTIONS: [&str; 11] = [
    "open-dashboard",
    "mode-full",
    "mode-light",
    "resume",
    "pause-1h",
    "pause-4h",
    "pause-forever",
    "autostart-toggle",
    "refresh",
    "uninstall",
    "quit-tray",
];

#[cfg_attr(not(windows), allow(dead_code))]
fn invoke_action_code(action: &str) -> Option<usize> {
    INVOKE_ACTIONS
        .iter()
        .position(|a| *a == action)
        .map(|i| i + 1)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn invoke_code_to_action(code: usize) -> Option<&'static str> {
    code.checked_sub(1)
        .and_then(|i| INVOKE_ACTIONS.get(i).copied())
}

/// What a tray callback asks for, once it's been validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Callback {
    OpenDashboard,
    ShowMenu,
    #[cfg(windows)]
    Invoke(usize),
}

/// Classify one window message as a tray callback, or `None` if
/// it isn't one we act on. With the legacy notify version the
/// shell puts the icon id in `wparam` and the mouse message in
/// `lparam`, so both have to match before a click counts: another
/// program can post `WM_APP + 1` to this window, and while that
/// can't be authenticated away entirely, a wrong id or a message
/// we don't know shouldn't open anything.
fn classify_callback(message: u32, wparam: usize, lparam: isize) -> Option<Callback> {
    if message != WM_TRAY || wparam != ICON_ID as usize {
        return None;
    }
    match u32::try_from(lparam).ok()? {
        WM_LBUTTONUP => Some(Callback::OpenDashboard),
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(Callback::ShowMenu),
        _ => None,
    }
}

/// The tooltip in its fixed 128-unit field: at most 127 UTF-16
/// units, cut on a character boundary, with the NUL kept. Health
/// already caps its summary, but in bytes, and bytes aren't what
/// the shell counts — cutting the encoded form at 127 would split
/// a surrogate pair and hand the shell a lone surrogate.
fn tooltip_units(tooltip: &str) -> [u16; 128] {
    let mut units = [0u16; 128];
    let mut len = 0;
    for ch in tooltip.chars() {
        let mut buffer = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buffer);
        if len + encoded.len() > 127 {
            break;
        }
        units[len..len + encoded.len()].copy_from_slice(encoded);
        len += encoded.len();
    }
    units
}

/// The icon size to ask `icon_rgba` for, from `SM_CXSMICON`. This
/// process isn't DPI-aware, so the metric Windows hands it is
/// virtualized and the shell scales the icon anyway; using it is a
/// sensible base size rather than a promise that the circle stays
/// sharp, and the guide's "display scaling isn't proven" is the
/// honest version. Declaring DPI awareness belongs with a run on a
/// real desktop that can see the result. The clamp only guards
/// against a metric nobody would draw, including the zero a failed
/// call returns.
fn icon_size(metric: i32) -> u32 {
    if metric <= 0 {
        16
    } else {
        metric.clamp(8, 64) as u32
    }
}

/// Whether a failed draw ends the tray, updating whether the icon
/// has ever landed.
///
/// The first refusal is fatal, because a tray that never drew
/// anything should say so by name instead of leaving a process
/// behind that polls for nobody. After the icon has landed once, a
/// refusal isn't: `readd` after `TaskbarCreated` is deliberately
/// non-fatal on the grounds that the next poll tries again, and that
/// promise was empty while the next poll's refusal propagated out of
/// the shared loop and ended the process. On Linux systemd restarts
/// the unit on failure, but a Startup stub restarts nothing, so one
/// bad moment around an Explorer restart cost the tray until the next
/// logon. Keeping the pump running costs a poll's worth of icon and
/// the next poll carries the whole state again, which is what the
/// adapter draws every time anyway.
fn note_draw(landed_once: &mut bool, outcome: Result<(), String>) -> Result<(), String> {
    match outcome {
        Ok(()) => {
            *landed_once = true;
            Ok(())
        }
        Err(_) if *landed_once => Ok(()),
        Err(why) => Err(why),
    }
}

/// `CreateIcon` bits for one RGBA square: the XOR (colour) bits
/// first, then the AND mask.
///
/// Colour is BGRA, which is the byte order a 32-bit Windows
/// bitmap wants. The mask is one bit per pixel, most significant
/// bit first, with each row padded to a whole number of 16-bit
/// words, and a set bit means transparent. It duplicates what the
/// alpha channel already says because the mask is what older
/// shell paths use to cut the icon out; an all-zero mask would
/// draw the circle's corners opaque whenever alpha is ignored.
/// Transparent pixels also carry no colour, since the shell
/// combines them as (background AND mask) XOR colour and a
/// leftover colour would tint what's behind the icon.
///
/// Rows keep the input order. The generated circle is symmetric
/// top to bottom, so the drawn icon doesn't depend on whether
/// `CreateIcon` reads its bits bottom-up or top-down; an
/// asymmetric icon would have to settle that on a real machine.
fn icon_bits(rgba: &[u8], size: u32) -> (Vec<u8>, Vec<u8>) {
    let size = size as usize;
    let stride = size.div_ceil(16) * 2;
    let mut xor = vec![0u8; size * size * 4];
    let mut and = vec![0u8; stride * size];
    for y in 0..size {
        for x in 0..size {
            let at = (y * size + x) * 4;
            let pixel = rgba.get(at..at + 4).unwrap_or(&[0, 0, 0, 0]);
            if pixel[3] == 0 {
                and[y * stride + x / 8] |= 0x80u8 >> (x % 8);
            } else {
                xor[at..at + 4].copy_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
        }
    }
    (xor, and)
}

/// The command id for the menu entry at `index`. Ids start at 1
/// because `TrackPopupMenu` returns 0 for a dismissed menu, and
/// they stay inside the positive `i32` it returns the choice in.
fn menu_command(index: usize) -> Option<usize> {
    index
        .checked_add(1)
        .filter(|command| *command <= i32::MAX as usize)
}

/// The action id a menu command chose, if it chose one. A greyed
/// entry can't be picked, so a command naming one didn't come
/// from the menu we showed and doesn't act.
fn menu_choice(menu: &[MenuItem], command: i32) -> Option<String> {
    let index = usize::try_from(command.checked_sub(1)?).ok()?;
    let item = menu.get(index)?;
    item.enabled.then(|| item.id.clone())
}

/// A menu label as a NUL-terminated wide string. `&` is doubled
/// because `AppendMenuW` would otherwise read it as a mnemonic
/// marker and drop it from what's shown.
fn menu_label_units(label: &str) -> Vec<u16> {
    label.replace('&', "&&").encode_utf16().chain([0]).collect()
}

/// Milliseconds for one `MsgWaitForMultipleObjectsEx` call. At
/// least one, so a sub-millisecond remainder waits briefly
/// instead of spinning, and never `INFINITE`, because the
/// deadline is the whole point of the wait.
fn wait_millis(remaining: Duration) -> u32 {
    remaining.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
}

// The Win32 half. Raw-dylib imports mean no import library has to
// exist at build time, which is what lets this link on a farm
// machine that has never seen a Windows SDK. Only what's called
// is declared.
#[cfg(windows)]
type Hmenu = *mut c_void;

#[cfg(windows)]
const WM_NULL: u32 = 0x0000;
#[cfg(windows)]
const WM_DESTROY: u32 = 0x0002;
#[cfg(windows)]
const WM_CLOSE: u32 = 0x0010;
#[cfg(windows)]
const WM_QUIT: u32 = 0x0012;
#[cfg(windows)]
const WM_ENDSESSION: u32 = 0x0016;
#[cfg(windows)]
const WM_DPICHANGED: u32 = 0x02E0;
#[cfg(windows)]
const WS_POPUP: u32 = 0x8000_0000;
#[cfg(windows)]
const PM_REMOVE: u32 = 0x0001;
/// `QS_ALLINPUT`, sent messages included. A mask without
/// `QS_SENDMESSAGE` would let a sent `TaskbarCreated` or close
/// sit undelivered until something else woke the thread.
#[cfg(windows)]
const QS_ALLINPUT: u32 = 0x04ff;
/// Return at once when input is already queued, even input an
/// earlier peek has seen. Without it, a message left by a full
/// batch might not wake the next wait.
#[cfg(windows)]
const MWMO_INPUTAVAILABLE: u32 = 0x0004;
#[cfg(windows)]
const WAIT_FAILED: u32 = u32::MAX;
#[cfg(windows)]
const SM_CXSMICON: i32 = 49;
#[cfg(windows)]
const MF_GRAYED: u32 = 0x0001;
#[cfg(windows)]
const TPM_RIGHTBUTTON: u32 = 0x0002;
#[cfg(windows)]
const TPM_RETURNCMD: u32 = 0x0100;
#[cfg(windows)]
const NIM_ADD: u32 = 0;
#[cfg(windows)]
const NIM_MODIFY: u32 = 1;
#[cfg(windows)]
const NIM_DELETE: u32 = 2;
#[cfg(windows)]
const NIM_SETVERSION: u32 = 4;
#[cfg(windows)]
const NIF_MESSAGE: u32 = 0x0001;
#[cfg(windows)]
const NIF_ICON: u32 = 0x0002;
#[cfg(windows)]
const NIF_TIP: u32 = 0x0004;
#[cfg(windows)]
const NOTIFYICON_VERSION: u32 = 3;
#[cfg(windows)]
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
/// Messages drained between deadline checks, the same bound the
/// Linux pump uses. A flood can't hold the pump past its deadline
/// in one batch, and what's left stays queued rather than lost.
#[cfg(windows)]
const MESSAGES_PER_BATCH: usize = 64;
/// Callbacks the procedure will hold while the pump is busy, as
/// it is inside a modal menu. Clicks are human-paced, so a queue
/// this deep is a flood, and the newest of a flood isn't worth
/// memory.
#[cfg(windows)]
const CALLBACK_CAP: usize = 64;

#[cfg(windows)]
#[link(name = "user32", kind = "raw-dylib")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn CreateWindowExW(
        style_ex: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hmenu,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, low: u32, high: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn MsgWaitForMultipleObjectsEx(
        count: u32,
        handles: *const *mut c_void,
        millis: u32,
        wake_mask: u32,
        flags: u32,
    ) -> u32;
    fn PostMessageW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn CreateIcon(
        instance: *mut c_void,
        width: i32,
        height: i32,
        planes: u8,
        bits_per_pixel: u8,
        and_bits: *const u8,
        xor_bits: *const u8,
    ) -> Hicon;
    fn DestroyIcon(icon: Hicon) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn CreatePopupMenu() -> Hmenu;
    fn AppendMenuW(menu: Hmenu, flags: u32, command: usize, label: *const u16) -> i32;
    fn TrackPopupMenu(
        menu: Hmenu,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        hwnd: Hwnd,
        rect: *const c_void,
    ) -> i32;
    fn DestroyMenu(menu: Hmenu) -> i32;
    fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetMenuDefaultItem(menu: Hmenu, command: u32, by_position: u32) -> i32;
    fn FindWindowW(class_name: *const u16, window_name: *const u16) -> Hwnd;
    fn IsWindow(hwnd: Hwnd) -> i32;
}

/// Ask any running farmd tray on this Windows session to quit via
/// `WM_CLOSE` and wait briefly for its window to disappear.
#[cfg(windows)]
pub(crate) fn close_existing_tray() {
    let class = wide("agent-utils-farmd-tray");
    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if hwnd.is_null() {
        return;
    }
    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && unsafe { IsWindow(hwnd) } != 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Return `true` if a `farmd tray` window is currently running in this session.
#[cfg(windows)]
pub(crate) fn tray_window_exists() -> bool {
    let class = wide("agent-utils-farmd-tray");
    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    !hwnd.is_null()
}

/// Forward a `--invoke <action>` command to an already-running tray window
/// so actions like `open-dashboard` execute through the running tray's own
/// persistent dashboard server and state loop. Returns `true` if a running
/// tray window accepted the message.
#[cfg(windows)]
pub(crate) fn send_action_to_running_tray(action: &str) -> bool {
    let Some(code) = invoke_action_code(action) else {
        return false;
    };
    let class = wide("agent-utils-farmd-tray");
    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
    if hwnd.is_null() {
        return false;
    }
    unsafe { PostMessageW(hwnd, WM_APP_INVOKE, code, 0) != 0 }
}

#[cfg(windows)]
#[link(name = "shell32", kind = "raw-dylib")]
unsafe extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *mut NotifyIconDataW) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
}

#[cfg(windows)]
#[link(name = "advapi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn RegGetValueW(
        hkey: usize,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        pdw_type: *mut u32,
        pv_data: *mut c_void,
        pcb_data: *mut u32,
    ) -> i32;
}

/// Map `HKCU\...\Themes\Personalize\AppsUseLightTheme` to uxtheme's
/// `PreferredAppMode` (1 = AllowDark, 2 = ForceDark, 3 = ForceLight).
#[cfg_attr(not(windows), allow(dead_code))]
fn preferred_app_mode_for_light_theme(apps_use_light_theme: Option<u32>) -> i32 {
    match apps_use_light_theme {
        Some(0) => 2,
        Some(1) => 3,
        _ => 1,
    }
}

#[cfg(windows)]
pub(crate) fn current_theme_name() -> &'static str {
    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast::<c_void>(),
            &mut size,
        ) == 0
    };
    if ok && data == 0 {
        "dark"
    } else {
        "light"
    }
}

/// Enable Per-Monitor V2 DPI awareness before creating the tray window
/// so native popup menus render crisp fonts on high-DPI displays
/// (5120x2160, 4K, etc.) instead of bitmap-stretched text. Falls back
/// cleanly on older Windows builds.
#[cfg(windows)]
fn enable_dpi_awareness() {
    let dll = wide("user32.dll");
    let module = unsafe { GetModuleHandleW(dll.as_ptr()) };
    if module.is_null() {
        return;
    }
    let set_ctx = unsafe {
        GetProcAddress(
            module,
            c"SetProcessDpiAwarenessContext".as_ptr().cast::<u8>(),
        )
    };
    if !set_ctx.is_null() {
        // SAFETY: `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT) -> BOOL`.
        // `-4` = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, `-3` = PER_MONITOR_AWARE.
        let func = unsafe {
            std::mem::transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> i32>(
                set_ctx,
            )
        };
        let ok = unsafe { func((-4isize) as *mut c_void) };
        if ok != 0 {
            return;
        }
        let ok2 = unsafe { func((-3isize) as *mut c_void) };
        if ok2 != 0 {
            return;
        }
    }
    let set_aware = unsafe { GetProcAddress(module, c"SetProcessDPIAware".as_ptr().cast::<u8>()) };
    if !set_aware.is_null() {
        // SAFETY: `SetProcessDPIAware() -> BOOL`.
        let func = unsafe {
            std::mem::transmute::<*const c_void, unsafe extern "system" fn() -> i32>(set_aware)
        };
        unsafe { func() };
    }
}

/// Read `SM_CXSMICON` at the tray window's monitor DPI via
/// `GetDpiForWindow` + `GetSystemMetricsForDpi`, falling back to
/// `GetSystemMetrics(SM_CXSMICON)`.
#[cfg(windows)]
fn small_icon_metric(hwnd: Hwnd) -> i32 {
    let dll = wide("user32.dll");
    let module = unsafe { GetModuleHandleW(dll.as_ptr()) };
    if !module.is_null() {
        let get_dpi = unsafe { GetProcAddress(module, c"GetDpiForWindow".as_ptr().cast::<u8>()) };
        let get_metric =
            unsafe { GetProcAddress(module, c"GetSystemMetricsForDpi".as_ptr().cast::<u8>()) };
        if !get_dpi.is_null() && !get_metric.is_null() {
            // SAFETY: documented Win32 signatures in user32.dll (Windows 10 1607+).
            let dpi_fn = unsafe {
                std::mem::transmute::<*const c_void, unsafe extern "system" fn(Hwnd) -> u32>(
                    get_dpi,
                )
            };
            let metric_fn = unsafe {
                std::mem::transmute::<*const c_void, unsafe extern "system" fn(i32, u32) -> i32>(
                    get_metric,
                )
            };
            let dpi = unsafe { dpi_fn(hwnd) };
            if dpi > 0 {
                let m = unsafe { metric_fn(SM_CXSMICON, dpi) };
                if m > 0 {
                    return m;
                }
            }
        }
    }
    unsafe { GetSystemMetrics(SM_CXSMICON) }
}

/// Follow the Windows app dark/light theme for native popup menus using
/// `uxtheme.dll` ordinals 135 (`SetPreferredAppMode`) and 136
/// (`FlushMenuThemes`). Falls back silently if absent.
#[cfg(windows)]
fn sync_menu_theme() {
    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let light_theme = unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast::<c_void>(),
            &mut size,
        ) == 0
        {
            Some(data)
        } else {
            None
        }
    };
    let mode = preferred_app_mode_for_light_theme(light_theme);
    let dll = wide("uxtheme.dll");
    let module = unsafe { LoadLibraryW(dll.as_ptr()) };
    if module.is_null() {
        return;
    }
    let set_mode = unsafe { GetProcAddress(module, 135usize as *const u8) };
    let flush = unsafe { GetProcAddress(module, 136usize as *const u8) };
    if !set_mode.is_null() {
        // SAFETY: ordinal 135 in uxtheme.dll is `SetPreferredAppMode(i32) -> i32`.
        let func = unsafe {
            std::mem::transmute::<*const c_void, unsafe extern "system" fn(i32) -> i32>(set_mode)
        };
        unsafe { func(mode) };
    }
    if !flush.is_null() {
        // SAFETY: ordinal 136 in uxtheme.dll is `FlushMenuThemes()`.
        let func =
            unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn()>(flush) };
        unsafe { func() };
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(windows)]
fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// What the window procedure has seen and the pump hasn't acted
/// on yet.
///
/// A window belongs to the thread that created it and only that
/// thread's pump ever dispatches to the procedure, so a
/// thread-local is the honest place for this: no pointer to Rust
/// state is handed to the system to hold in the window, and
/// nothing here needs synchronising. The handle is recorded so
/// the procedure can tell our window from one whose messages
/// arrive before the adapter has claimed the slot, and cleared
/// on drop so a later tray on this thread doesn't inherit a dead
/// one's flags. One tray per thread is the consequence, and
/// `WindowsTray::new` refuses a second by name rather than
/// letting two windows share one set of flags.
#[cfg(windows)]
#[derive(Default)]
struct WindowState {
    hwnd: Hwnd,
    taskbar_created_message: u32,
    /// The shell restarted and has forgotten the icon.
    taskbar_created: bool,
    /// Display DPI changed; redraw the icon at the new DPI metric.
    dpi_changed: bool,
    /// Close, a real end of session, or destruction. Latched:
    /// once the session says go, every later wait says so too.
    quit: bool,
    /// The handle is no longer ours to pass back to the system,
    /// since a destroyed handle value can be reused.
    destroyed: bool,
    callbacks: VecDeque<Callback>,
}

#[cfg(windows)]
thread_local! {
    static WINDOW: RefCell<WindowState> = RefCell::new(WindowState::default());
}

/// Borrow the window state for one short step, or `None` if the
/// thread-local is already gone or already borrowed. Callers take
/// what they need and let the borrow end before any Win32 call,
/// because most of those calls can dispatch straight back into
/// the procedure.
#[cfg(windows)]
fn with_window<T>(act: impl FnOnce(&mut WindowState) -> T) -> Option<T> {
    WINDOW
        .try_with(|window| {
            window
                .try_borrow_mut()
                .ok()
                .map(|mut state| act(&mut state))
        })
        .ok()
        .flatten()
}

/// The window procedure: record, don't act.
///
/// It runs in more places than the pump — inside dispatch, inside
/// a wait that delivers sent messages, inside the menu's own
/// modal loop — and only some of those are places where calling
/// the shell or opening a menu would be sane. So the procedure
/// records flags and validated callbacks, and the pump decides
/// what they mean once it's back in control. That split is also
/// why a `TaskbarCreated` that lands while a menu is open isn't
/// lost; the pump finds the flag afterwards.
///
/// SAFETY: the system calls this with the arguments of a message
/// for a window of our class, on the thread that created the
/// window. The handle is only compared, never dereferenced, and
/// no pointer in `wparam` or `lparam` is read — the callback
/// encoding carries ids there, not addresses. The thread-local
/// borrow ends before `DefWindowProcW`, which can send further
/// messages to this same procedure.
#[cfg(windows)]
unsafe extern "system" fn window_proc(
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    let handled = with_window(|state| {
        if hwnd.is_null() || state.hwnd != hwnd {
            // Creation messages arrive before the adapter knows
            // the handle, and they need the default answers or
            // the window won't be created at all.
            return false;
        }
        if message != 0 && message == state.taskbar_created_message {
            state.taskbar_created = true;
            return true;
        }
        match message {
            WM_TRAY => {
                let callback = classify_callback(message, wparam, lparam)
                    .filter(|_| state.callbacks.len() < CALLBACK_CAP);
                state.callbacks.extend(callback);
                true
            }
            WM_APP_INVOKE => {
                if invoke_code_to_action(wparam).is_some() && state.callbacks.len() < CALLBACK_CAP {
                    state.callbacks.push_back(Callback::Invoke(wparam));
                }
                true
            }
            // Answering close ourselves keeps the window alive
            // long enough for drop to delete the icon first. The
            // default would destroy the window under the icon.
            WM_CLOSE => {
                state.quit = true;
                true
            }
            WM_ENDSESSION => {
                // A zero wparam says the session isn't ending
                // after all, because something vetoed it.
                if wparam != 0 {
                    state.quit = true;
                }
                true
            }
            WM_DPICHANGED => {
                state.dpi_changed = true;
                true
            }
            WM_DESTROY => {
                state.destroyed = true;
                state.quit = true;
                true
            }
            _ => false,
        }
    })
    .unwrap_or(false);
    if handled {
        0
    } else {
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }
}

/// One tray icon and the hidden window that receives its clicks.
/// The retained state and icon handle are what a `TaskbarCreated`
/// re-add needs, since the shell that forgot the icon also forgot
/// everything we told it.
#[cfg(windows)]
pub(crate) struct WindowsTray {
    hwnd: Hwnd,
    instance: *mut c_void,
    icon: Hicon,
    added: bool,
    /// Whether the shell has ever taken the icon, which is what
    /// separates a startup refusal from a transient one.
    landed_once: bool,
    state: Option<TrayState>,
}

#[cfg(windows)]
impl WindowsTray {
    pub(crate) fn new() -> Result<Self, String> {
        if with_window(|state| state.hwnd.is_null()) != Some(true) {
            return Err("tray-windows: this thread already has a tray window".into());
        }
        enable_dpi_awareness();
        sync_menu_theme();
        // The broadcast a restarted shell sends to say the taskbar
        // exists again. Without its id we couldn't tell that
        // broadcast from anything else, so a tray that can't hear
        // it refuses now rather than vanishing quietly later.
        let taskbar_name = wide("TaskbarCreated");
        let taskbar_created_message = unsafe { RegisterWindowMessageW(taskbar_name.as_ptr()) };
        if taskbar_created_message == 0 {
            return Err(format!(
                "tray-windows: RegisterWindowMessageW(TaskbarCreated) failed (GetLastError {})",
                last_error()
            ));
        }
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        if instance.is_null() {
            return Err(format!(
                "tray-windows: GetModuleHandleW failed (GetLastError {})",
                last_error()
            ));
        }
        // Our own class, because the procedure is the point: a
        // predefined class would answer clicks and broadcasts its
        // own way and tell us nothing. The name carries the tool
        // so it can't collide with a class some other code in this
        // process registers.
        let class_name = wide("agent-utils-farmd-tray");
        let class = WndClassW {
            style: 0,
            window_proc: Some(window_proc),
            cls_extra: 0,
            wnd_extra: 0,
            instance,
            icon: std::ptr::null_mut(),
            cursor: std::ptr::null_mut(),
            background: std::ptr::null_mut(),
            menu_name: std::ptr::null(),
            class_name: class_name.as_ptr(),
        };
        // SAFETY: the class and its name stay alive for the call,
        // and the system copies what it keeps. The procedure
        // pointer is the one thing that outlives the call, and
        // it's a function in this binary, so it stays valid for
        // as long as any window of the class can exist.
        if unsafe { RegisterClassW(&class) } == 0 {
            let error = last_error();
            // A tray that was dropped earlier in this process
            // leaves its class registered, with this same
            // procedure, so that refusal is the success case.
            if error != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!(
                    "tray-windows: RegisterClassW failed (GetLastError {error})"
                ));
            }
        }
        let title = wide("farmd tray");
        // A popup with no parent and no visible style: a real
        // top-level window, which is what broadcasts reach and
        // what a popup menu can be owned by, that nobody ever
        // sees. It has no size to speak of because nothing draws
        // in it.
        // SAFETY: both strings outlive the call, and no creation
        // parameter is passed, so the procedure is never handed a
        // pointer it would have to keep.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "tray-windows: CreateWindowExW failed (GetLastError {})",
                last_error()
            ));
        }
        // Claim the thread's window state before anything pumps.
        // Sent messages can't arrive between creation and here,
        // since they only run while this thread waits or peeks.
        with_window(|state| {
            *state = WindowState {
                hwnd,
                taskbar_created_message,
                ..WindowState::default()
            };
        });
        Ok(Self {
            hwnd,
            instance,
            icon: std::ptr::null_mut(),
            added: false,
            landed_once: false,
            state: None,
        })
    }

    /// The whole state, every time, rather than the part that
    /// changed: a shell that missed an earlier call still ends up
    /// showing the truth, and the flags say which fields count.
    fn notify_data(&self, state: &TrayState, icon: Hicon) -> NotifyIconDataW {
        // SAFETY: every field is a number, a handle, or an array
        // of numbers, so all-zeroes is a valid value with null
        // handles. The fields the flags don't name stay that way.
        let mut data: NotifyIconDataW = unsafe { std::mem::zeroed() };
        data.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        data.hwnd = self.hwnd;
        data.id = ICON_ID;
        data.flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.callback_message = WM_TRAY;
        data.icon = icon;
        data.tip = tooltip_units(&state.tooltip);
        data
    }

    fn create_icon(&self, state: &TrayState) -> Result<Hicon, String> {
        let size = icon_size(small_icon_metric(self.hwnd));
        let (xor, and) = icon_bits(&crate::tray::icon_rgba(state, size), size);
        // SAFETY: `icon_bits` sized both buffers for this square,
        // and they outlive the call. The system copies the bits
        // into the icon it returns.
        let icon = unsafe {
            CreateIcon(
                self.instance,
                size as i32,
                size as i32,
                1,
                32,
                and.as_ptr(),
                xor.as_ptr(),
            )
        };
        if icon.is_null() {
            return Err(format!(
                "tray-windows: CreateIcon failed (GetLastError {})",
                last_error()
            ));
        }
        Ok(icon)
    }

    /// Register the icon, and say which callback encoding we want
    /// while we're here.
    fn add_icon(&mut self, data: &mut NotifyIconDataW) -> Result<(), String> {
        if unsafe { Shell_NotifyIconW(NIM_ADD, data) } == 0 {
            // Read the error before anything else can overwrite
            // it; the caller destroys an icon handle on the way
            // out of here.
            let error = last_error();
            self.added = false;
            return Err(format!(
                "tray-no-shell: Shell_NotifyIconW(NIM_ADD) refused the tray icon (GetLastError {error})"
            ));
        }
        self.added = true;
        // The legacy encoding, chosen on purpose. Version 4
        // repacks the callback — anchor coordinates in wparam, the
        // event and icon id packed into lparam — and adds keyboard
        // selection, which is exactly the part nobody can reason
        // about without a real machine and a real keyboard. The
        // legacy clicks are what `classify_callback` describes,
        // and a right click still opens the menu. Moving to
        // version 4 belongs with a run that can prove keyboard
        // selection, not with a guess.
        // SAFETY: all-zeroes with the fields below set, as in
        // `notify_data`; this call names no flags because it
        // changes no icon state.
        let mut version: NotifyIconDataW = unsafe { std::mem::zeroed() };
        version.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        version.hwnd = self.hwnd;
        version.id = ICON_ID;
        version.timeout_or_version = NOTIFYICON_VERSION;
        // A refusal here leaves the shell on its default encoding,
        // which puts the id and the mouse message in the same
        // places. Killing a working tray over it would trade an
        // icon for a distinction the clicks don't make.
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &mut version) };
        Ok(())
    }

    /// Put the retained icon back after the shell restarted. A
    /// refusal isn't fatal here, because the taskbar that just
    /// announced itself may not be ready to take icons yet:
    /// `added` stays false, so the next poll's `apply` tries the
    /// add again, and the poll after that, for as long as the shell
    /// needs. A successful re-add counts as landing, though in
    /// practice the icon that was retained had landed already.
    fn readd(&mut self) {
        let Some(state) = self.state.clone() else {
            return;
        };
        if self.icon.is_null() {
            return;
        }
        self.added = false;
        let mut data = self.notify_data(&state, self.icon);
        if self.add_icon(&mut data).is_ok() {
            self.landed_once = true;
        }
    }

    /// Show the state's menu at the cursor and return the action
    /// the user chose, if they chose one.
    ///
    /// The surrounding calls aren't decoration. A tray menu needs
    /// its owner in the foreground or it won't go away when the
    /// user clicks elsewhere, and the null message afterwards is
    /// the documented way to make the next click behave like a
    /// fresh one instead of reopening the menu.
    fn show_menu(&mut self) -> Option<String> {
        let mut items = self.state.as_ref()?.menu.clone();
        if items.is_empty() {
            return None;
        }
        // Opening the tray menu is itself live mouse/keyboard input: refresh
        // the presence readout immediately so the menu never shows stale "idle".
        let live_idle_ms = crate::win32::last_input_idle_ms().unwrap_or(0).min(1_000);
        let is_paused = items.iter().any(|m| m.id == "resume");
        let live_label = format!(
            "You are active (last input {} s ago) — {}",
            live_idle_ms / 1000,
            if is_paused {
                "farm is Paused"
            } else {
                "farm uses Light"
            }
        );
        if let Some(pres) = items.iter_mut().find(|m| m.id == "presence") {
            pres.label = live_label;
        } else {
            let pos = items
                .iter()
                .position(|m| m.id == "status")
                .map_or(0, |i| i + 1);
            items.insert(
                pos,
                crate::tray::MenuItem {
                    id: "presence".into(),
                    label: live_label,
                    default: false,
                    enabled: false,
                },
            );
        }
        sync_menu_theme();
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return None;
        }
        const MF_CHECKED: u32 = 0x0008;
        let mut appended = 0;
        for (index, item) in items.iter().enumerate() {
            let Some(command) = menu_command(index) else {
                continue;
            };
            let (checked, display_label) = match item.label.strip_prefix("✓ ") {
                Some(rest) => (true, rest),
                None => (false, item.label.as_str()),
            };
            let mut flags = if item.enabled { 0 } else { MF_GRAYED };
            if checked {
                flags |= MF_CHECKED;
            }
            let label = menu_label_units(display_label);
            // SAFETY: the menu is ours until `DestroyMenu` below,
            // and the label outlives the call that copies it.
            if unsafe { AppendMenuW(menu, flags, command, label.as_ptr()) } != 0 {
                appended += 1;
            }
        }
        if appended == 0 {
            unsafe { DestroyMenu(menu) };
            return None;
        }
        if let Some(command) = items
            .iter()
            .position(|item| item.default && item.enabled)
            .and_then(menu_command)
        {
            unsafe { SetMenuDefaultItem(menu, command as u32, 0) };
        }
        let mut cursor = Point { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut cursor) } == 0 {
            // Without a cursor the menu would open at the origin,
            // which reads as farmd putting a menu in the corner of
            // the screen for no reason. No menu is the better answer,
            // and the next click can try again.
            unsafe { DestroyMenu(menu) };
            return None;
        }
        unsafe { SetForegroundWindow(self.hwnd) };
        // No thread-local borrow is held across this call, and
        // that's load-bearing: the menu runs its own modal loop,
        // which dispatches to our procedure, which borrows that
        // state to record whatever arrives meanwhile.
        // `TPM_RETURNCMD` hands the choice back here instead of
        // posting a command we'd have to fish out of the queue,
        // and `TPM_RIGHTBUTTON` lets the button that opened the
        // menu also make the selection.
        let command = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                0,
                self.hwnd,
                std::ptr::null(),
            )
        };
        unsafe { PostMessageW(self.hwnd, WM_NULL, 0, 0) };
        unsafe { DestroyMenu(menu) };
        menu_choice(&items, command)
    }

    /// The next thing the procedure recorded, in the order it
    /// matters: going away beats everything, a restarted shell
    /// gets its icon back before a click is acted on, and clicks
    /// keep the order they arrived in.
    fn take_pending(&self) -> Option<Pending> {
        with_window(|state| {
            if state.hwnd != self.hwnd {
                return None;
            }
            if state.quit {
                return Some(Pending::Quit);
            }
            if state.taskbar_created {
                state.taskbar_created = false;
                return Some(Pending::TaskbarCreated);
            }
            if state.dpi_changed {
                state.dpi_changed = false;
                return Some(Pending::DpiChanged);
            }
            state.callbacks.pop_front().map(Pending::Callback)
        })
        .flatten()
    }

    /// Act on what the procedure recorded until something becomes
    /// an action for the shared loop, or nothing is left.
    fn pending_action(&mut self) -> Option<String> {
        loop {
            match self.take_pending()? {
                Pending::Quit => return Some("quit-tray".into()),
                Pending::TaskbarCreated => self.readd(),
                Pending::DpiChanged => {
                    if let Some(st) = self.state.clone() {
                        let _ = self.draw(&st);
                    }
                }
                Pending::Callback(Callback::OpenDashboard) => {
                    return Some("open-dashboard".into());
                }
                Pending::Callback(Callback::Invoke(code)) => {
                    if let Some(action) = invoke_code_to_action(code) {
                        return Some(action.into());
                    }
                }
                Pending::Callback(Callback::ShowMenu) => {
                    if let Some(action) = self.show_menu() {
                        // The choice goes back as its id, refresh
                        // and quit included. This adapter doesn't
                        // repoll on refresh, because the shared
                        // loop holds every action it doesn't act
                        // on until the poll floor runs out; fetching
                        // here would let repeated clicks drive
                        // health requests faster than the dashboard
                        // is allowed to.
                        //
                        // A menu the user held open past the
                        // deadline has already delayed the poll, and
                        // dropping their choice to catch up would
                        // be the worse trade. They clicked it, so it
                        // happens, and the poll follows.
                        return Some(action);
                    }
                    // Dismissed. Whatever arrived while the menu
                    // was up is still recorded, so look again
                    // before going back to waiting.
                }
            }
        }
    }
}

#[cfg(windows)]
enum Pending {
    Quit,
    TaskbarCreated,
    DpiChanged,
    Callback(Callback),
}

#[cfg(windows)]
impl WindowsTray {
    /// One draw, with every refusal named. Whether a refusal ends
    /// the tray is `note_draw`'s call rather than this one's, so the
    /// icon creation and the shell calls can't disagree about it.
    fn draw(&mut self, state: &TrayState) -> Result<(), String> {
        self.state = Some(state.clone());
        let icon = self.create_icon(state)?;
        let mut data = self.notify_data(state, icon);
        let outcome = if self.added && unsafe { Shell_NotifyIconW(NIM_MODIFY, &mut data) } != 0 {
            Ok(())
        } else {
            // Either there's no icon yet or the shell has forgotten
            // the one we think we have — an Explorer restart whose
            // broadcast we haven't pumped yet looks exactly like a
            // failed modify. One add heals both, and a shell that
            // still refuses gets named; `note_draw` decides whether
            // that name ends the tray or waits for the next poll.
            self.added = false;
            self.add_icon(&mut data)
        };
        // The shell has copied what it needs by now, whichever way
        // the call went, so the old handle can go. Destroying it
        // first would leave the taskbar holding a handle that no
        // longer means the icon it's drawing.
        let old = std::mem::replace(&mut self.icon, icon);
        if !old.is_null() {
            unsafe { DestroyIcon(old) };
        }
        outcome
    }
}

#[cfg(windows)]
impl Adapter for WindowsTray {
    fn apply(&mut self, state: &TrayState) -> Result<(), String> {
        let outcome = self.draw(state);
        note_draw(&mut self.landed_once, outcome)
    }

    /// Wait until the deadline or an action, answering the system
    /// the whole time.
    ///
    /// Only the deadline returns `None`. A wait that returned
    /// early because a message arrived would read as a poll that's
    /// due, and the shared loop would fetch health on every stray
    /// message; so wakes drain messages and go back to waiting
    /// for whatever is left. The ordinary path never sleeps on a
    /// timer either, because a sleeping thread doesn't answer
    /// sent messages and the shell notices.
    fn wait(&mut self, delay: Duration) -> Option<String> {
        let deadline = Instant::now() + delay;
        loop {
            // Flags first: sent messages run the procedure during
            // the wait below, and a menu can leave clicks behind
            // it, so the queue isn't the only place work hides.
            if let Some(action) = self.pending_action() {
                return Some(action);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline - now;
            // SAFETY: no handles are passed, so the null array is
            // never read. The call can dispatch sent messages to
            // our procedure, and no borrow of the window state is
            // held here.
            let woken = unsafe {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    wait_millis(remaining),
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if woken == WAIT_FAILED {
                // There's no queue to wait on, which shouldn't
                // happen once a window exists. Sleeping a little
                // and then peeking keeps this from becoming a spin
                // that burns a core until the deadline.
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            if let Some(action) = self.pending_action() {
                return Some(action);
            }
            // Drain in bounded batches, checking the deadline
            // between them. A full batch goes straight into the
            // next one rather than back to the wait, so the 65th
            // message of a flood isn't stranded behind a wake that
            // may not come; what a deadline leaves behind stays
            // queued for the next wait.
            loop {
                let mut drained = 0;
                while drained < MESSAGES_PER_BATCH {
                    // SAFETY: all-zeroes is a valid `Msg`, and
                    // `PeekMessageW` fills it before we read it.
                    // A null window means this thread's whole
                    // queue, which is what a pump owes the system:
                    // filtering to our window would strand `WM_QUIT`
                    // and anything else, and those stranded
                    // messages would wake every later wait at once.
                    let mut msg: Msg = unsafe { std::mem::zeroed() };
                    if unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } == 0
                    {
                        break;
                    }
                    drained += 1;
                    if msg.message == WM_QUIT {
                        return Some("quit-tray".into());
                    }
                    // Dispatch everything, tray callbacks included,
                    // so the procedure is the one place that decides
                    // what's ours. It only records, and the check
                    // below is what turns a click into an action
                    // without waiting for the rest of the batch.
                    unsafe { TranslateMessage(&msg) };
                    unsafe { DispatchMessageW(&msg) };
                    if let Some(action) = self.pending_action() {
                        return Some(action);
                    }
                }
                if drained < MESSAGES_PER_BATCH {
                    break;
                }
                if Instant::now() >= deadline {
                    return None;
                }
            }
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsTray {
    fn drop(&mut self) {
        let destroyed =
            with_window(|state| state.hwnd == self.hwnd && state.destroyed).unwrap_or(false);
        if self.added && !destroyed {
            // The icon goes first, while the window it belongs to
            // still exists. A window the system already destroyed
            // takes its icon with it, and the handle value could
            // name somebody else's window by now.
            // SAFETY: all-zeroes with the identifying fields set;
            // deletion needs no flags because it isn't changing a
            // field.
            let mut data: NotifyIconDataW = unsafe { std::mem::zeroed() };
            data.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
            data.hwnd = self.hwnd;
            data.id = ICON_ID;
            unsafe { Shell_NotifyIconW(NIM_DELETE, &mut data) };
        }
        if !self.icon.is_null() {
            unsafe { DestroyIcon(self.icon) };
        }
        // Forget the window before destroying it, so the
        // destruction messages that follow get the default answers
        // and don't latch a quit for whatever tray comes next on
        // this thread.
        with_window(|state| {
            if state.hwnd == self.hwnd {
                *state = WindowState::default();
            }
        });
        if !destroyed {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, enabled: bool) -> MenuItem {
        MenuItem {
            id: id.into(),
            label: id.into(),
            default: false,
            enabled,
        }
    }

    #[test]
    fn tooltips_fit_the_shell_field_without_splitting_a_character() {
        assert_eq!(tooltip_units(""), [0; 128]);
        let short = tooltip_units("farmd: idle");
        assert_eq!(
            String::from_utf16(&short[..short.iter().position(|u| *u == 0).unwrap()]).unwrap(),
            "farmd: idle"
        );
        // Long ASCII uses the whole allowance and keeps the NUL.
        let long = tooltip_units(&"a".repeat(200));
        assert!(long[..127].iter().all(|u| *u == u16::from(b'a')));
        assert_eq!(long[127], 0);
        // A surrogate pair that fits exactly stays whole.
        let exact = tooltip_units(&format!("{}😀x", "a".repeat(125)));
        assert_eq!(&exact[125..127], &[0xd83d, 0xde00]);
        assert_eq!(exact[127], 0);
        // One that would straddle the end goes entirely, rather
        // than leaving the shell a lone high surrogate.
        let straddling = tooltip_units(&format!("{}😀", "a".repeat(126)));
        assert!(straddling[..126].iter().all(|u| *u == u16::from(b'a')));
        assert_eq!(&straddling[126..], &[0, 0]);
        // Wide BMP text counts in units, not bytes: each of these
        // is three bytes of UTF-8 and one unit here.
        let wide_text = tooltip_units(&"あ".repeat(200));
        assert_eq!(wide_text.iter().take_while(|u| **u != 0).count(), 127);
    }

    #[test]
    fn icon_bits_carry_bgra_colour_and_a_real_mask() {
        // Opaque red, transparent with leftover colour, half
        // green, opaque blue.
        let rgba = [
            255, 0, 0, 255, 10, 20, 30, 0, 0, 255, 0, 128, 0, 0, 255, 255,
        ];
        let (xor, and) = icon_bits(&rgba, 2);
        assert_eq!(
            xor,
            [0, 0, 255, 255, 0, 0, 0, 0, 0, 255, 0, 128, 255, 0, 0, 255]
        );
        // Rows are padded to a 16-bit word, and only the
        // transparent pixel sets its bit, most significant first.
        assert_eq!(and, [0x40, 0, 0, 0]);
        // A size whose pixels don't fill whole words still pads
        // each row: 20 pixels take three bytes and a fourth of
        // padding, and the padding bits stay clear.
        let (xor, and) = icon_bits(&[0u8; 20 * 20 * 4], 20);
        assert_eq!(xor.len(), 20 * 20 * 4);
        assert_eq!(and.len(), 20 * 4);
        assert!(and
            .chunks(4)
            .all(|row| row == [0xff, 0xff, 0xf0, 0].as_slice()));
        // Short pixel data reads as transparent rather than
        // panicking, though `icon_rgba` never produces it.
        let (_, and) = icon_bits(&[], 8);
        assert!(and.chunks(2).all(|row| row == [0xff, 0].as_slice()));
    }

    #[test]
    fn the_generated_tractor_is_opaque_inside_and_cut_out_outside() {
        let state = crate::tray::unavailable("backend-unreachable", 1);
        let (xor, and) = icon_bits(&crate::tray::icon_rgba(&state, 16), 16);
        let centre = (8 * 16 + 8) * 4;
        assert_eq!(&xor[centre..centre + 4], &[0x3e, 0x3e, 0xe0, 0xff]);
        assert_eq!(&xor[..4], &[0, 0, 0, 0]);
        // The corner is transparent in the mask as well as in
        // alpha, and the tractor body at (8, 8) isn't.
        assert_eq!(and[0] & 0x80, 0x80);
        assert_eq!(and[8 * 2 + 1] & 0x80, 0);
    }

    #[test]
    fn only_our_icon_and_known_clicks_become_actions() {
        let tray = |wparam, event| classify_callback(WM_TRAY, wparam, event);
        assert_eq!(
            tray(1, WM_LBUTTONUP as isize),
            Some(Callback::OpenDashboard)
        );
        assert_eq!(tray(1, WM_RBUTTONUP as isize), Some(Callback::ShowMenu));
        assert_eq!(tray(1, WM_CONTEXTMENU as isize), Some(Callback::ShowMenu));
        // A different icon's click, and this window's other
        // messages, aren't tray clicks however they're dressed.
        assert_eq!(tray(2, WM_LBUTTONUP as isize), None);
        assert_eq!(tray(0, WM_LBUTTONUP as isize), None);
        assert_eq!(
            classify_callback(WM_LBUTTONUP, 1, WM_LBUTTONUP as isize),
            None
        );
        assert_eq!(classify_callback(0, 1, WM_RBUTTONUP as isize), None);
        // Button-down, double-click, hover, and anything invented
        // stay quiet. A double click still brings two button-ups,
        // and the caller's coalescing is what bounds that; acting
        // on down as well would double it again for nothing.
        for event in [0x0201, 0x0203, 0x0204, 0x0200, 0x0400, 0] {
            assert_eq!(tray(1, event), None, "event {event:#x}");
        }
        assert_eq!(tray(1, -1), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(tray(1, (1isize << 32) | WM_LBUTTONUP as isize), None);
    }

    #[test]
    fn menu_commands_round_trip_and_reject_the_rest() {
        let menu = [
            entry("open-dashboard", true),
            entry("refresh", false),
            entry("quit-tray", true),
        ];
        for index in 0..3 {
            assert_eq!(menu_command(index), Some(index + 1));
        }
        assert_eq!(menu_choice(&menu, 1).unwrap(), "open-dashboard");
        assert_eq!(menu_choice(&menu, 3).unwrap(), "quit-tray");
        // 0 is a dismissed menu, not the first entry.
        for command in [0, -1, 4, i32::MAX, i32::MIN] {
            assert_eq!(menu_choice(&menu, command), None, "command {command}");
        }
        // The greyed entry can't be chosen, so its command means
        // the number didn't come from the menu we showed.
        assert_eq!(menu_choice(&menu, 2), None);
        assert_eq!(menu_choice(&[], 1), None);
        // Ids stay within what the menu call can hand back.
        assert_eq!(menu_command(i32::MAX as usize - 1), Some(i32::MAX as usize));
        assert_eq!(menu_command(i32::MAX as usize), None);
        assert_eq!(menu_command(usize::MAX), None);
        // Labels keep their ampersands.
        assert_eq!(
            String::from_utf16(&menu_label_units("Open & close")).unwrap(),
            "Open && close\0"
        );
    }

    #[test]
    fn sizes_and_waits_clamp_to_something_sane() {
        assert_eq!(icon_size(16), 16);
        assert_eq!(icon_size(32), 32);
        assert_eq!(icon_size(0), 16);
        assert_eq!(icon_size(-5), 16);
        assert_eq!(icon_size(4), 8);
        assert_eq!(icon_size(i32::MAX), 64);
        assert_eq!(wait_millis(Duration::from_secs(5)), 5000);
        assert_eq!(wait_millis(Duration::from_micros(200)), 1);
        assert_eq!(wait_millis(Duration::ZERO), 1);
        // Never INFINITE, however long the caller asked for.
        assert_eq!(wait_millis(Duration::MAX), u32::MAX - 1);
    }

    #[test]
    fn the_ffi_layouts_match_the_headers() {
        // The shell reads `cb_size` to decide what it was given,
        // and the system writes straight into the others, so a
        // field in the wrong place is a memory bug rather than a
        // cosmetic one. These are the header sizes for each
        // pointer width.
        let (notify, msg, class) = if cfg!(target_pointer_width = "64") {
            (976, 48, 72)
        } else {
            (956, 28, 40)
        };
        assert_eq!(std::mem::size_of::<NotifyIconDataW>(), notify);
        assert_eq!(std::mem::size_of::<Msg>(), msg);
        assert_eq!(std::mem::size_of::<WndClassW>(), class);
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::size_of::<Point>(), 8);
        #[cfg(target_pointer_width = "64")]
        {
            use std::mem::offset_of;
            // Handles land on 8-byte boundaries, which is where
            // the padding after the leading numbers goes.
            assert_eq!(offset_of!(NotifyIconDataW, hwnd), 8);
            assert_eq!(offset_of!(NotifyIconDataW, icon), 32);
            assert_eq!(offset_of!(NotifyIconDataW, tip), 40);
            assert_eq!(offset_of!(NotifyIconDataW, info), 304);
            assert_eq!(offset_of!(NotifyIconDataW, timeout_or_version), 816);
            assert_eq!(offset_of!(NotifyIconDataW, guid), 952);
            assert_eq!(offset_of!(NotifyIconDataW, balloon_icon), 968);
            assert_eq!(offset_of!(Msg, message), 8);
            assert_eq!(offset_of!(Msg, wparam), 16);
            assert_eq!(offset_of!(Msg, lparam), 24);
            assert_eq!(offset_of!(Msg, point), 36);
            assert_eq!(offset_of!(WndClassW, window_proc), 8);
            assert_eq!(offset_of!(WndClassW, instance), 24);
            assert_eq!(offset_of!(WndClassW, class_name), 64);
        }
    }
    #[test]
    fn only_the_first_shell_refusal_ends_the_tray() {
        let mut landed = false;
        // Nothing has drawn yet, so the refusal keeps its name and
        // the process ends rather than polling for nobody. A second
        // refusal is still the first kind, since a failure doesn't
        // count as landing.
        for _ in 0..2 {
            let e = note_draw(&mut landed, Err("tray-no-shell: refused".into()))
                .err()
                .unwrap();
            assert!(e.starts_with("tray-no-shell:"), "{e}");
            assert!(!landed);
        }
        note_draw(&mut landed, Ok(())).unwrap();
        assert!(landed);
        // An Explorer restart the shell hasn't finished: the re-add
        // refused, and so do the next few polls. The pump keeps
        // running through all of them, because a Startup stub
        // restarts nothing.
        for _ in 0..3 {
            note_draw(&mut landed, Err("tray-no-shell: refused".into())).unwrap();
        }
        note_draw(&mut landed, Ok(())).unwrap();
        note_draw(&mut landed, Err("tray-windows: CreateIcon failed".into())).unwrap();
    }

    #[test]
    fn preferred_app_mode_tracks_windows_app_theme() {
        assert_eq!(preferred_app_mode_for_light_theme(Some(0)), 2); // ForceDark
        assert_eq!(preferred_app_mode_for_light_theme(Some(1)), 3); // ForceLight
        assert_eq!(preferred_app_mode_for_light_theme(None), 1); // AllowDark fallback
    }

    #[test]
    fn invoke_action_codes_round_trip() {
        for a in INVOKE_ACTIONS {
            let code = invoke_action_code(a).expect("known action");
            assert_eq!(invoke_code_to_action(code), Some(a));
        }
        assert_eq!(invoke_action_code("bogus"), None);
        assert_eq!(invoke_code_to_action(0), None);
        assert_eq!(invoke_code_to_action(999), None);
    }
}
