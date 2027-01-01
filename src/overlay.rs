//! Independent, non-activating tool window. Minimizing the editor must never minimize the HUD.
use std::cell::Cell;
use std::time::{Duration, Instant};

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{Config, Language};
use crate::engine::{AppState, Engine};
use crate::win;

pub struct Overlay {
    hwnd: HWND,
    target: Cell<HWND>,
    next_search: Cell<Instant>,
    appearance: Cell<Option<(AppState, Language, u32, u32)>>,
}

pub fn work_area(hwnd: HWND) -> Option<(RECT, u32)> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        Some((info.rcWork, x))
    }
}

fn placement(area: RECT, dpi: u32) -> (i32, i32, i32, i32) {
    let px = |n: i32| (n * dpi as i32 + 48) / 96;
    let (w, h, gap) = (px(136), px(36), px(5));
    (
        (area.right - gap - w).max(area.left),
        (area.bottom - gap - h).max(area.top),
        w,
        h,
    )
}

impl Overlay {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(status_proc),
                hInstance: win::hinstance(),
                lpszClassName: w!("MightyClicker.Overlay"),
                hCursor: LoadCursorW(None, IDC_HAND)?,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST,
                wc.lpszClassName,
                w!("MC Status Pill"),
                WS_POPUP,
                0,
                0,
                136,
                36,
                None,
                None,
                Some(wc.hInstance),
                None,
            )?;
            Ok(Self {
                hwnd,
                target: Cell::default(),
                next_search: Cell::new(Instant::now()),
                appearance: Cell::default(),
            })
        }
    }

    fn anchor(&self, engine: &Engine, editor: HWND) -> HWND {
        let foreground = win::foreground_window();
        if !engine.window_only() && win::is_visible_window(foreground) {
            return foreground;
        }
        if engine.target_focused() && engine.is_target_window(foreground) {
            self.target.set(foreground);
        } else if Instant::now() >= self.next_search.get() {
            self.next_search
                .set(Instant::now() + Duration::from_secs(2));
            if !engine.is_target_window(self.target.get()) {
                // A game may already be open on the other display at startup.
                unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
                    let search = &mut *(data.0 as *mut (&Engine, HWND));
                    if search.0.is_target_window(hwnd) {
                        search.1 = hwnd;
                        return BOOL(0);
                    }
                    BOOL(1)
                }
                let mut search = (engine, HWND::default());
                unsafe {
                    let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize));
                }
                self.target.set(search.1);
            }
        }
        if win::is_visible_window(self.target.get()) {
            self.target.get()
        } else {
            editor
        }
    }

    pub fn update(&self, engine: &Engine, cfg: &Config, editor: HWND) {
        let hwnd = self.hwnd;
        unsafe {
            if !cfg.ui.overlay {
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                self.appearance.set(None);
                return;
            }
            let anchor = self.anchor(engine, editor);
            let Some((area, dpi)) = work_area(anchor) else {
                return;
            };
            let (x, y, w, h) = placement(area, dpi);
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let state = engine.state();
            let style = (state, cfg.ui.language, engine.toggle_key(), dpi);
            let changed = self.appearance.replace(Some(style)) != Some(style);
            if changed {
                let alpha = match state {
                    AppState::Active => 242,
                    AppState::Suspended => 217,
                    AppState::Disabled => 195,
                };
                let _ =
                    SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA | LWA_COLORKEY);
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            if changed
                || !IsWindowVisible(hwnd).as_bool()
                || (r.left, r.top, r.right - r.left, r.bottom - r.top) != (x, y, w, h)
                || GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as i32 == 0
            {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn status_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            if let Some(e) = crate::ui::UI_ENGINE.get() {
                e.request_toggle();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(e) = crate::ui::UI_ENGINE.get() {
                paint(dc, hwnd, e);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn rgb(hex: u32) -> COLORREF {
    COLORREF(hex.swap_bytes() >> 8)
}

unsafe fn paint(dc: HDC, hwnd: HWND, engine: &Engine) {
    let cfg = engine.config();
    let ru = cfg.ui.language == Language::Ru;
    let (status, glow, fill) = match engine.state() {
        AppState::Active => (if ru { "ВКЛ" } else { "ON" }, 0xff58ae, 0x70123e),
        AppState::Suspended => (if ru { "ПАУЗА" } else { "PAUSED" }, 0xffbf6a, 0x29202a),
        AppState::Disabled => (if ru { "ВЫКЛ" } else { "OFF" }, 0xafa7be, 0x171420),
    };
    let dpi = GetDpiForWindow(hwnd) as i32;
    let px = |n: i32| (n * dpi + 48) / 96;
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    // The color key removes the corners. Only stock objects and one temporary font are used.
    let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    SetDCBrushColor(dc, COLORREF(0));
    FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
    let active = engine.state() == AppState::Active;
    for (inset, color) in [
        (0, if active { glow } else { 0x574b61 }),
        (if active { 2 } else { 1 }, fill),
    ] {
        let d = px(inset);
        SetDCBrushColor(dc, rgb(color));
        let _ = RoundRect(dc, d, d, r.right - d + 1, r.bottom - d + 1, px(18), px(18));
    }
    SetDCBrushColor(dc, rgb(glow));
    let _ = Ellipse(dc, px(11), px(14), px(20), px(23));
    SetDCBrushColor(dc, rgb(if active { 0xa82c66 } else { 0x403849 }));
    let _ = RoundRect(dc, px(84), px(7), px(129), px(30), px(10), px(10));
    let _ = SetBkMode(dc, TRANSPARENT);
    let key = crate::keys::display_name(engine.toggle_key());
    for (text, left, right, size, color) in [
        (status, 21, 83, 12, 0xffffff),
        (
            key.as_str(),
            84,
            128,
            if key.len() > 5 { 9 } else { 11 },
            0xffe6f4,
        ),
    ] {
        let font = CreateFontW(
            -px(size),
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, font.into());
        SetTextColor(dc, rgb(color));
        let mut rect = RECT {
            left: px(left),
            right: px(right),
            ..r
        };
        DrawTextW(
            dc,
            &mut text.encode_utf16().collect::<Vec<_>>(),
            &mut rect,
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
    }
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aligns_to_work_area_on_either_side_of_primary() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1392,
        };
        assert_eq!(placement(area, 96), (2419, 1351, 136, 36));
        let second = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 832,
        };
        assert_eq!(placement(second, 144), (-212, 770, 204, 54));
    }
}
