//! Windows tray: Shell_NotifyIconW, bindings declared here so the
//! binary gains no dependency. Tray, dashboard client and installer
//! only -- no worker or server runs on Windows.
#![cfg(windows)]
use crate::tray::{Adapter, TrayState};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

#[repr(C)]
struct NotifyIconData {
    cb_size: u32,
    hwnd: isize,
    uid: u32,
    flags: u32,
    callback_message: u32,
    icon: isize,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon_icon: isize,
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *mut NotifyIconData) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        style_ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut core::ffi::c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn CreateIcon(
        instance: isize,
        w: i32,
        h: i32,
        planes: u8,
        bpp: u8,
        and_bits: *const u8,
        xor_bits: *const u8,
    ) -> isize;
    fn DestroyIcon(icon: isize) -> i32;
}
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 1;
const NIF_ICON: u32 = 2;
const NIF_TIP: u32 = 4;
pub(crate) const WM_TRAY: u32 = 0x8000 + 1;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

/// One tray icon. The hidden window exists only to receive clicks;
/// nothing here polls, and quitting deletes the icon.
pub(crate) struct WindowsTray {
    hwnd: isize,
    icon: isize,
    added: bool,
}
impl WindowsTray {
    pub(crate) fn new() -> Result<Self, String> {
        let class = wide("STATIC");
        let name = wide("farmd tray");
        // HWND_MESSAGE parent: a message-only window, never visible.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                -3,
                0,
                0,
                std::ptr::null_mut(),
            )
        };
        if hwnd == 0 {
            return Err("tray-windows: message window refused".into());
        }
        Ok(Self {
            hwnd,
            icon: 0,
            added: false,
        })
    }
    fn data(&self, state: &TrayState) -> NotifyIconData {
        let mut d: NotifyIconData = unsafe { std::mem::zeroed() };
        d.cb_size = std::mem::size_of::<NotifyIconData>() as u32;
        d.hwnd = self.hwnd;
        d.uid = 1;
        d.flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.callback_message = WM_TRAY;
        d.icon = self.icon;
        for (dst, src) in d.tip.iter_mut().zip(wide(&state.tooltip)) {
            *dst = src;
        }
        d
    }
}
impl Adapter for WindowsTray {
    fn apply(&mut self, state: &TrayState) -> Result<(), String> {
        let rgba = crate::tray::icon_rgba(state, 32);
        // Windows wants BGRA bottom-up; the circle is symmetric, so
        // only the channel order changes.
        let bgra: Vec<u8> = rgba
            .chunks(4)
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect();
        let mask = vec![0u8; 32 * 4];
        let icon = unsafe { CreateIcon(0, 32, 32, 1, 32, mask.as_ptr(), bgra.as_ptr()) };
        if icon == 0 {
            return Err("tray-windows: icon refused".into());
        }
        let old = std::mem::replace(&mut self.icon, icon);
        let mut d = self.data(state);
        let ok =
            unsafe { Shell_NotifyIconW(if self.added { NIM_MODIFY } else { NIM_ADD }, &mut d) };
        if old != 0 {
            unsafe { DestroyIcon(old) };
        }
        if ok == 0 {
            return Err("tray-windows: shell refused the icon".into());
        }
        self.added = true;
        Ok(())
    }
    fn wait(&mut self, delay: std::time::Duration) -> Option<String> {
        self.pump(delay)
    }
}
impl Drop for WindowsTray {
    fn drop(&mut self) {
        if self.added {
            let mut d: NotifyIconData = unsafe { std::mem::zeroed() };
            d.cb_size = std::mem::size_of::<NotifyIconData>() as u32;
            d.hwnd = self.hwnd;
            d.uid = 1;
            unsafe { Shell_NotifyIconW(NIM_DELETE, &mut d) };
        }
        if self.icon != 0 {
            unsafe { DestroyIcon(self.icon) };
        }
        unsafe { DestroyWindow(self.hwnd) };
    }
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn PeekMessageW(m: *mut Msg, hwnd: isize, lo: u32, hi: u32, act: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
}
impl WindowsTray {
    /// Pump clicks for `delay`. Left click opens, and the shell's
    /// callback carries the event in lparam.
    pub(crate) fn pump(&mut self, delay: std::time::Duration) -> Option<String> {
        let end = std::time::Instant::now() + delay;
        loop {
            let mut m: Msg = unsafe { std::mem::zeroed() };
            if unsafe { PeekMessageW(&mut m, self.hwnd, 0, 0, 1) } != 0 {
                if m.message == WM_TRAY && (m.lparam as u32 == 0x0202 || m.lparam as u32 == 0x0205)
                {
                    return Some("open-dashboard".into());
                }
                unsafe {
                    TranslateMessage(&m);
                    DispatchMessageW(&m)
                };
                continue;
            }
            if std::time::Instant::now() >= end {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
