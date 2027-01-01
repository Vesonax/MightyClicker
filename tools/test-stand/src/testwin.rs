//! The two stand windows: the **target** (plays the role of the game window: receives
//! input, records every mouse/key message and raw-input packet) and the **other**
//! window (plays the role of Discord/browser during focus tests).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DrawTextW, EndPaint, SetBkMode, SetTextColor, BACKGROUND_MODE,
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetCursorPos, LoadCursorW, PostQuitMessage,
    RegisterClassW, SetCursorPos, SetTimer, SetWindowTextW, HCURSOR, HICON, IDC_ARROW, MSG,
    RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, WINDOW_EX_STYLE, WM_DESTROY, WM_INPUT,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_PAINT, WM_QUIT, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::util::{self, ev, tag, EvLog};

pub const TARGET_CLASS: PCWSTR = w!("MCTestTarget");
pub const OTHER_CLASS: PCWSTR = w!("MCTestOther");

static LOG: OnceLock<Arc<EvLog>> = OnceLock::new();
static CLICKS: AtomicU64 = AtomicU64::new(0);
static KEYS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Time the current message was taken off the queue (closest to delivery time).
    static MSG_T: Cell<u64> = const { Cell::new(0) };
    static RAW_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::new());
}

pub fn set_log(log: Arc<EvLog>) {
    let _ = LOG.set(log);
}

#[inline]
fn tgt(kind: u8, a: u32, b: u32) {
    if let Some(l) = LOG.get() {
        l.push(crate::util::Ev {
            t: MSG_T.get(),
            kind,
            a,
            b,
        });
    }
}

#[inline]
fn src(extra: u32) -> u32 {
    match extra {
        0x5354_0001 => tag::DRIVER,
        0x5459_0001 => tag::ENGINE,
        _ => tag::UNKNOWN,
    }
}

fn handle_raw(lparam: LPARAM) {
    let h = HRAWINPUT(lparam.0 as *mut c_void);
    let mut size = 0u32;
    unsafe {
        GetRawInputData(
            h,
            RID_INPUT,
            None,
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        );
    }
    if size == 0 || size > 4096 {
        return;
    }
    RAW_BUF.with(|b| {
        let mut b = b.borrow_mut();
        if b.len() < size as usize {
            b.resize(size as usize, 0);
        }
        let got = unsafe {
            GetRawInputData(
                h,
                RID_INPUT,
                Some(b.as_mut_ptr() as *mut c_void),
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if got == 0 || got == u32::MAX {
            return;
        }
        let raw = unsafe { &*(b.as_ptr() as *const RAWINPUT) };
        match raw.header.dwType {
            0 => {
                let m = unsafe { raw.data.mouse };
                let flags = unsafe { m.Anonymous.Anonymous.usButtonFlags };
                let t = src(m.ulExtraInformation);
                if flags & RI_MOUSE_LEFT_BUTTON_DOWN as u16 != 0 {
                    tgt(ev::RAW_MDOWN, 0, t);
                }
                if flags & RI_MOUSE_LEFT_BUTTON_UP as u16 != 0 {
                    tgt(ev::RAW_MUP, 0, t);
                }
            }
            1 => {
                let k = unsafe { raw.data.keyboard };
                if k.VKey == 0xFF {
                    return; // fake key (e.g. reserved for IME/hotkeys)
                }
                let down = k.Message == WM_KEYDOWN || k.Message == WM_SYSKEYDOWN;
                let b = ((k.MakeCode as u32) << 8) | src(k.ExtraInformation);
                if down {
                    tgt(ev::RAW_KDOWN, k.VKey as u32, b);
                } else {
                    tgt(ev::RAW_KUP, k.VKey as u32, b);
                }
            }
            _ => {}
        }
    });
}

pub unsafe extern "system" fn target_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            CLICKS.fetch_add(1, Relaxed);
            tgt(ev::TGT_MDOWN, 0, 0);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            tgt(ev::TGT_MUP, 0, 0);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            KEYS.fetch_add(1, Relaxed);
            let scan = ((lparam.0 >> 16) & 0xFF) as u32;
            let repeat = if lparam.0 & (1 << 30) != 0 { 0x100 } else { 0 };
            tgt(ev::TGT_KDOWN, wparam.0 as u32, scan | repeat);
            LRESULT(0)
        }
        WM_KEYUP => {
            let scan = ((lparam.0 >> 16) & 0xFF) as u32;
            tgt(ev::TGT_KUP, wparam.0 as u32, scan);
            LRESULT(0)
        }
        WM_INPUT => {
            handle_raw(lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rect = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rect) };
            unsafe {
                SetBkMode(hdc, BACKGROUND_MODE(1 /* TRANSPARENT */));
                SetTextColor(hdc, COLORREF(0x00EFEFEF));
                let mut text = util::wide("MightyClicker test target");
                let _ = DrawTextW(
                    hdc,
                    &mut text,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let text = format!(
                "MC Test Target — clicks: {}  keys: {}",
                CLICKS.load(Relaxed),
                KEYS.load(Relaxed)
            );
            let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(util::wide(&text).as_ptr())) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub unsafe extern "system" fn other_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            tgt(ev::OTH_MDOWN, 0, 0);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            tgt(ev::OTH_MUP, 0, 0);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            tgt(ev::OTH_KDOWN, wparam.0 as u32, 0);
            LRESULT(0)
        }
        WM_KEYUP => {
            tgt(ev::OTH_KUP, wparam.0 as u32, 0);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn register(hinstance: HINSTANCE) {
    let cursor: HCURSOR = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("arrow cursor");
    let brush: HBRUSH = unsafe { CreateSolidBrush(COLORREF(0x00202020)) };
    for (class, proc_) in [
        (
            TARGET_CLASS,
            target_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
        (
            OTHER_CLASS,
            other_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
    ] {
        let wc = WNDCLASSW {
            style: Default::default(),
            lpfnWndProc: Some(proc_),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON::default(),
            hCursor: cursor,
            hbrBackground: brush,
            lpszMenuName: PCWSTR::null(),
            lpszClassName: class,
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            panic!(
                "RegisterClassW failed: {}",
                windows::core::Error::from_thread()
            );
        }
    }
}

pub fn create(
    hinstance: HINSTANCE,
    class: PCWSTR,
    title: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> HWND {
    let title = util::wide(title);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .expect("CreateWindowExW")
}

pub fn register_raw_input(hwnd: HWND) {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: Default::default(),
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: Default::default(),
            hwndTarget: hwnd,
        },
    ];
    unsafe { RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
        .expect("RegisterRawInputDevices");
    unsafe {
        SetTimer(Some(hwnd), 1, 250, None);
    }
}

/// Moves the cursor to the centre of the window's client area; returns the previous position.
pub fn park_cursor_on(hwnd: HWND) -> (i32, i32) {
    let mut old = windows::Win32::Foundation::POINT::default();
    let mut rect = RECT::default();
    unsafe {
        let _ = GetCursorPos(&mut old);
        let _ = GetClientRect(hwnd, &mut rect);
        let mut pt = windows::Win32::Foundation::POINT {
            x: (rect.right - rect.left) / 2,
            y: (rect.bottom - rect.top) / 2,
        };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
        let _ = SetCursorPos(pt.x, pt.y);
    }
    (old.x, old.y)
}

pub fn restore_cursor(pos: (i32, i32)) {
    unsafe {
        let _ = SetCursorPos(pos.0, pos.1);
    }
}

/// Dispatches all pending messages (waiting up to `timeout_ms` for input).
/// Returns false when WM_QUIT was seen.
pub fn pump(timeout_ms: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage,
        MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
    };
    unsafe {
        MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            MSG_T.with(|t| t.set(util::now_ns()));
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    true
}
