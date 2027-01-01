//! Small Win32 helpers shared by the engine and the UI.

use std::path::Path;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, LoadImageW, PostThreadMessageW, SendMessageW,
    ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, WM_SETICON,
};

/// Wide string with a trailing NUL, suitable for `PCWSTR::from_raw`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Owned kernel handle, closed on drop.
#[derive(Debug)]
pub struct OwnedHandle(pub HANDLE);

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub fn new(h: HANDLE) -> windows::core::Result<Self> {
        if h.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        Ok(Self(h))
    }
    #[inline]
    pub fn get(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn hinstance() -> HINSTANCE {
    let hm = unsafe { GetModuleHandleW(None) }.expect("GetModuleHandleW");
    HINSTANCE(hm.0)
}

pub fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_string()
}

/// Full image path of a process by pid (requires only `PROCESS_QUERY_LIMITED_INFORMATION`).
pub fn process_image_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    unsafe {
        let _ = CloseHandle(proc);
    }
    ok.ok()?;
    Some(from_wide(&buf[..len as usize]))
}

/// Image file name (e.g. `RobloxPlayerBeta.exe`) of the process owning `hwnd`.
pub fn window_process_image(hwnd: HWND) -> Option<String> {
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    process_image_path(pid).map(|p| file_name(&p))
}

/// True when the window exists, is visible and is not minimized (so an app sitting in
/// the tray with no real window on screen does not count as "in the foreground").
pub fn is_visible_window(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    !hwnd.is_invalid() && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

pub fn foreground_window() -> HWND {
    unsafe { GetForegroundWindow() }
}

/// True if any process whose image file name matches (case-insensitive) is running.
pub fn is_process_running(images: &[String]) -> bool {
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return false;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while ok {
        let name = from_wide(&entry.szExeFile);
        if images.iter().any(|img| img.eq_ignore_ascii_case(&name)) {
            found = true;
            break;
        }
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    found
}

pub fn post_thread(tid: u32, msg: u32, wparam: usize, lparam: isize) -> bool {
    unsafe { PostThreadMessageW(tid, msg, WPARAM(wparam), LPARAM(lparam)) }.is_ok()
}

/// Sets big/small icons of `hwnd` from the executable's embedded icon resource (ID 1).
pub fn apply_exe_icon(hwnd: HWND) {
    unsafe {
        for (kind, size) in [(ICON_BIG, 32i32), (ICON_SMALL, 16i32)] {
            if let Ok(h) = LoadImageW(
                Some(hinstance()),
                PCWSTR(1usize as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTSIZE | LR_SHARED,
            ) {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(h.0 as isize)),
                );
            }
        }
    }
}

pub fn own_window(hwnd: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid == std::process::id()
}
