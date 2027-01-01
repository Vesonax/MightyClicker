//! Observer thread. Low-level hooks see every input event on the desktop before it is
//! delivered: physical input, the stand's injected "physical" input and MightyClicker's
//! synthetic output (identified by `dwExtraInfo`). Also tracks foreground changes.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND, KBDLLHOOKSTRUCT, MSG,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::util::{ev, tag, EvLog};

pub const WM_APP_REHOOK: u32 = WM_APP + 1;
pub const WM_APP_STOP: u32 = WM_APP + 2;

static LOG: OnceLock<Arc<EvLog>> = OnceLock::new();
static TARGET: AtomicIsize = AtomicIsize::new(0);
static OTHER: AtomicIsize = AtomicIsize::new(0);
static HK_KB: AtomicIsize = AtomicIsize::new(0);
static HK_MS: AtomicIsize = AtomicIsize::new(0);
static HK_WIN: AtomicIsize = AtomicIsize::new(0);

pub struct Observer {
    thread: u32,
}

#[inline]
pub fn src_tag(extra: usize) -> u32 {
    match extra as u32 {
        0x5354_0001 => tag::DRIVER,
        0x5459_0001 => tag::ENGINE,
        _ => tag::UNKNOWN,
    }
}

impl Observer {
    /// Re-installs the hooks so they sit *before* MightyClicker's hooks in the chain
    /// (the most recently installed low-level hook is called first).
    pub fn rehook(&self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_APP_REHOOK, WPARAM(0), LPARAM(0));
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_APP_STOP, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn spawn(log: Arc<EvLog>, target: HWND, other: HWND) -> Observer {
    let _ = LOG.set(log);
    TARGET.store(target.0 as isize, Ordering::Release);
    OTHER.store(other.0 as isize, Ordering::Release);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("observer".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            install();
            tx.send(tid).expect("send tid");
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.hwnd.is_invalid() {
                        match msg.message {
                            WM_APP_REHOOK => {
                                uninstall();
                                install();
                            }
                            WM_APP_STOP => break,
                            _ => {}
                        }
                    }
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            uninstall();
        })
        .expect("spawn observer");
    Observer {
        thread: rx.recv().expect("observer tid"),
    }
}

fn hinstance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }
        .map(|m| HINSTANCE(m.0))
        .unwrap_or_default()
}

fn install() {
    unsafe {
        HK_KB.store(
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), Some(hinstance()), 0)
                .map(|h| h.0 as isize)
                .unwrap_or(0),
            Ordering::Release,
        );
        HK_MS.store(
            SetWindowsHookExW(WH_MOUSE_LL, Some(ms_proc), Some(hinstance()), 0)
                .map(|h| h.0 as isize)
                .unwrap_or(0),
            Ordering::Release,
        );
        HK_WIN.store(
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
            .0 as isize,
            Ordering::Release,
        );
    }
}

fn uninstall() {
    unsafe {
        let kb = HK_KB.swap(0, Ordering::AcqRel);
        let ms = HK_MS.swap(0, Ordering::AcqRel);
        let win = HK_WIN.swap(0, Ordering::AcqRel);
        if kb != 0 {
            let _ = UnhookWindowsHookEx(windows::Win32::UI::WindowsAndMessaging::HHOOK(kb as _));
        }
        if ms != 0 {
            let _ = UnhookWindowsHookEx(windows::Win32::UI::WindowsAndMessaging::HHOOK(ms as _));
        }
        if win != 0 {
            let _ = UnhookWinEvent(windows::Win32::UI::Accessibility::HWINEVENTHOOK(win as _));
        }
    }
}

unsafe extern "system" fn kb_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(l) = LOG.get() {
            let i = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            l.now(
                if down { ev::OBS_KDOWN } else { ev::OBS_KUP },
                i.vkCode,
                src_tag(i.dwExtraInfo),
            );
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn ms_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(l) = LOG.get() {
            let i = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let kind = match wparam.0 as u32 {
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN => Some(ev::OBS_MDOWN),
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => Some(ev::OBS_MUP),
                _ => None,
            };
            if let Some(kind) = kind {
                l.now(kind, 0, src_tag(i.dwExtraInfo));
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn win_event_proc(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _o: i32,
    _c: i32,
    _t: u32,
    _ms: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        if let Some(l) = LOG.get() {
            let h = hwnd.0 as isize;
            let a = if h == TARGET.load(Ordering::Acquire) {
                1
            } else if h == OTHER.load(Ordering::Acquire) {
                2
            } else {
                0
            };
            l.now(ev::FOCUS, a, 0);
        }
    }
}
