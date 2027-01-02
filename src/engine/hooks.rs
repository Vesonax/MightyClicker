use std::cell::RefCell;
use std::sync::atomic::Ordering::{AcqRel, Release};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, KillTimer, RegisterClassW, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WindowFromPoint, EVENT_SYSTEM_FOREGROUND, HCURSOR, HICON, HWND_MESSAGE,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW,
};

use super::{
    tk, AppState, Engine, TraceEntry, WM_APP_QUIT, WM_APP_RECOMPUTE, WM_APP_SET_ENABLED,
    WM_APP_SHOW, WM_APP_TOGGLE,
};
use crate::clock::now_ns;
use crate::keys::Vk;
use crate::win;

static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();

const FG_TIMER_ID: usize = 0x4D43;

thread_local! {
    static HOOK: RefCell<HookState> = RefCell::new(HookState::new());
}

/// Spawns the hook thread. Must be called exactly once.
pub fn spawn(engine: Arc<Engine>) -> JoinHandle<()> {
    let _ = ENGINE.set(engine.clone());
    std::thread::Builder::new()
        .name("input-hooks".into())
        .stack_size(512 * 1024)
        .spawn(move || run(engine))
        .expect("failed to spawn hook thread")
}

/// Sends a command to the running instance's IPC window (used by second instances).
pub fn send_command(cmd: super::IpcCommand) -> bool {
    let class = win::wide(super::IPC_WINDOW_CLASS);
    let hwnd = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
        )
    };
    match hwnd {
        Ok(hwnd) => {
            let (msg, wp) = cmd.message();
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(hwnd),
                    msg,
                    WPARAM(wp),
                    LPARAM(0),
                )
            }
            .is_ok()
        }
        Err(_) => false,
    }
}

/// State owned exclusively by the hook thread.
struct HookState {
    engine: Arc<Engine>,
    /// Track physical edges, including keys held across a change of focus or bindings.
    down: [bool; 256],
    captured: [bool; 256],
    /// Targets are retained until release, even if the mapping changes in the meantime.
    owned: [Option<Vk>; 256],
    /// Synthetic target keys currently held by us.
    synth_down: [bool; 256],
    /// Physical LMB is down and its events are being suppressed (click series may run).
    lmb_down: bool,
    dash_held: bool,
    last_fg: HWND,
    shut_down: bool,
    trace: Vec<TraceEntry>,
}

impl HookState {
    fn new() -> Self {
        Self::with_engine(ENGINE.get().expect("hook engine").clone())
    }

    fn with_engine(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            down: [false; 256],
            captured: [false; 256],
            owned: [None; 256],
            synth_down: [false; 256],
            lmb_down: false,
            dash_held: false,
            last_fg: HWND::default(),
            shut_down: false,
            trace: Vec::new(),
        }
    }

    #[inline]
    fn trace(&mut self, kind: u8, a: u32, b: u32, now: u64) {
        if self.engine.trace_prefix.is_some() && self.trace.capacity() > 0 {
            // Capacity is preallocated; never grow on the hot path.
            if self.trace.len() < self.trace.capacity() {
                self.trace.push(TraceEntry { t: now, kind, a, b });
            }
        }
    }

    fn prepare_trace(&mut self) {
        if self.engine.trace_prefix.is_some() {
            self.trace = Vec::with_capacity(2_000_000);
        }
    }

    fn flush_trace(&mut self) {
        if let Some(path) = self.engine.trace_path("hook") {
            self.trace.sort_unstable_by_key(|e| e.t);
            match super::write_trace(&path, &self.trace) {
                Ok(()) => crate::info!(
                    "trace written: {} ({} entries)",
                    path.display(),
                    self.trace.len()
                ),
                Err(e) => crate::errorlog!("trace write failed: {e}"),
            }
        }
    }

    fn on_foreground(&mut self, hwnd: HWND, now: u64) {
        if hwnd != self.last_fg {
            self.engine.dash.end();
        }
        if hwnd != self.last_fg && win::own_window(hwnd) {
            self.release_all_synth(now);
            if self.lmb_down {
                self.lmb_down = false;
                self.stop_series(now);
            }
        }
        self.last_fg = hwnd;
        let focused = self.engine.is_target_window(hwnd);
        if focused != self.engine.target_focused() {
            self.engine.target_focused.store(focused, Release);
            self.trace(tk::FG, focused as u32, 0, now);
        }
        self.recompute(now);
    }

    /// Cheap per-event guard against missed foreground notifications.
    #[inline]
    fn check_foreground(&mut self, now: u64) {
        let fg = unsafe { GetForegroundWindow() };
        if fg != self.last_fg {
            self.on_foreground(fg, now);
        } else if self.engine.is_target_window(fg) != self.engine.target_focused() {
            // Same HWND, but its visibility/minimized state or the config changed.
            self.on_foreground(fg, now);
        }
    }

    fn recompute(&mut self, now: u64) {
        let e = self.engine.clone();
        let new = if !e.enabled() {
            AppState::Disabled
        } else if e.window_only() && !e.target_focused() {
            AppState::Suspended
        } else {
            AppState::Active
        };
        if new != AppState::Active || !e.dash.enabled() {
            e.dash.end();
        }
        if self.lmb_down && !e.mouse.enabled() {
            self.lmb_down = false;
            self.stop_series(now);
        }
        let old = e.state.swap(new as u8, AcqRel);
        if old as u8 == new as u8 {
            return;
        }
        e.diag.on_state_change();
        self.trace(tk::STATE, new as u32, 0, now);
        if new != AppState::Active {
            // Stop everything and give back every synthetic hold.
            if self.lmb_down {
                self.lmb_down = false;
                self.stop_series(now);
            }
            self.release_all_synth(now);
        }
        crate::info!(
            "state -> {:?} (enabled={}, target_focused={})",
            new,
            e.enabled(),
            e.target_focused()
        );
    }

    fn set_enabled(&mut self, enabled: bool, now: u64) {
        let e = &self.engine;
        if enabled == e.enabled() {
            return;
        }
        e.enabled.store(enabled, Release);
        self.trace(tk::TOGGLE, enabled as u32, 0, now);
        self.recompute(now);
    }

    fn shutdown(&mut self, now: u64) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        self.engine.dash.end();
        self.engine.enabled.store(false, Release);
        if self.lmb_down {
            self.lmb_down = false;
            self.stop_series(now);
        }
        self.release_all_synth(now);
        self.engine.state.store(AppState::Disabled as u8, Release);
    }

    /// Returns `true` to suppress the physical event.
    fn on_key(&mut self, vk: Vk, down: bool, now: u64) -> bool {
        self.check_foreground(now);
        let e = self.engine.clone();

        let idx = vk as usize;
        if idx >= self.down.len() {
            return false;
        }
        let repeat = std::mem::replace(&mut self.down[idx], down);
        if self.captured[idx] {
            self.captured[idx] = down;
            return true;
        }

        // Editing is local to MightyClicker and independent of Roblox and both switches.
        let editing = win::own_window(self.last_fg);
        if editing && down && !repeat && e.capture_key(vk) {
            self.captured[idx] = true;
            self.trace(tk::CAPTURE, vk, 0, now);
            return true;
        }
        if vk == crate::keys::VK_Q && self.dash_key(down, repeat, editing) {
            return true;
        }
        if !down {
            if let Some(target) = self.owned[idx].take() {
                self.release_target(target, now);
                return true;
            }
            return false;
        }
        if editing && e.editing_rate.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        if vk == e.toggle_key() {
            if !repeat {
                self.set_enabled(!e.enabled(), now);
            }
            return false;
        }
        if editing || e.state() != AppState::Active || !e.remap_on() {
            return false;
        }
        let target = if repeat {
            self.owned[idx]
        } else {
            e.lookup_remap(vk)
        };
        let Some(target) = target else { return false };
        self.owned[idx] = Some(target);
        self.synth_down[target as usize] = true;
        e.queue_key(target, true);
        e.diag.on_remapped_event();
        self.trace(tk::KEY, target, 1, now);
        true
    }

    fn dash_key(&mut self, down: bool, repeat: bool, editing: bool) -> bool {
        if self.dash_held {
            if !down {
                self.dash_held = false;
                self.engine.dash.end();
            }
            return true;
        }
        if !down
            || repeat
            || editing
            || self.engine.state() != AppState::Active
            || !self.engine.dash.enabled()
        {
            return false;
        }
        self.dash_held = true;
        self.engine.dash.begin();
        true
    }

    fn release_target(&mut self, target: Vk, now: u64) {
        let still_held = self.owned.contains(&Some(target));
        if !still_held && self.synth_down[target as usize] {
            self.synth_down[target as usize] = false;
            self.engine.queue_key(target, false);
            self.trace(tk::KEY, target, 0, now);
        }
    }

    fn release_all_synth(&mut self, now: u64) {
        for vk in 0..256usize {
            self.owned[vk] = None;
            if self.synth_down[vk] {
                self.synth_down[vk] = false;
                self.engine.queue_key(vk as Vk, false);
                self.trace(tk::KEY, vk as u32, 0, now);
            }
        }
    }

    /// Returns `true` to suppress the physical event.
    fn on_mouse(&mut self, message: u32, now: u64) -> bool {
        self.check_foreground(now);
        let e = &self.engine;
        match message {
            WM_LBUTTONDOWN => {
                if e.state() == AppState::Active && e.mouse.enabled() {
                    self.lmb_down = true;
                    self.start_series(now);
                    true
                } else {
                    self.lmb_down = false;
                    false
                }
            }
            WM_LBUTTONUP => {
                if self.lmb_down {
                    self.lmb_down = false;
                    self.stop_series(now);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn start_series(&mut self, now: u64) {
        self.trace(tk::PDOWN, 0, 0, now);
        self.engine.diag.on_press(now);
        self.engine.mouse.begin();
    }

    /// Physical LMB up (or any transition out of ACTIVE): stop the series now.
    fn stop_series(&mut self, now: u64) {
        let e = self.engine.clone();
        self.trace(tk::PUP, 0, 0, now);
        e.diag.on_release(now);
        e.mouse.end();
        if !e.mouse.running.load(std::sync::atomic::Ordering::Acquire) {
            // The clicker thread never woke for this press: nothing left to stop.
            let t = now_ns();
            e.diag.on_stop_ack(t);
            self.trace(tk::SACK, 0, 0, t);
        }
    }
}

/// Runs `f` with the hook-thread state if it is available and not borrowed
/// (never panics inside a Win32 callback; falls back to "pass through").
#[inline]
fn with_hook<R>(f: impl FnOnce(&mut HookState) -> R) -> Option<R> {
    HOOK.try_with(|h| h.try_borrow_mut().ok().map(|mut s| f(&mut s)))
        .ok()
        .flatten()
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let Some(engine) = ENGINE.get() else {
        return CallNextHookEx(None, code, wparam, lparam);
    };
    let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    if info.flags.contains(LLKHF_INJECTED) && !engine.is_test_input(info.dwExtraInfo) {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let suppress = with_hook(|h| h.on_key(info.vkCode, down, now_ns())).unwrap_or(false);
    if suppress {
        LRESULT(1)
    } else {
        CallNextHookEx(None, code, wparam, lparam)
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let Some(engine) = ENGINE.get() else {
        return CallNextHookEx(None, code, wparam, lparam);
    };
    // Pointer movement does not need a process lookup. Focus changes have a separate hook.
    if !matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_LBUTTONUP) {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
    if info.flags & LLMHF_INJECTED != 0 && !engine.is_test_input(info.dwExtraInfo) {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    // A physical click on the indicator or editor belongs to that window.
    if wparam.0 as u32 == WM_LBUTTONDOWN && win::own_window(WindowFromPoint(info.pt)) {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let suppress = with_hook(|h| h.on_mouse(wparam.0 as u32, now_ns())).unwrap_or(false);
    if suppress {
        LRESULT(1)
    } else {
        CallNextHookEx(None, code, wparam, lparam)
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _ms: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        with_hook(|h| h.on_foreground(hwnd, now_ns()));
    }
}

unsafe extern "system" fn ipc_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == FG_TIMER_ID => {
            // Foreground watchdog: catches every foreground change (WinEvent notifications
            // can be missed for invisible shell windows). Cheap: only acts when the HWND changed.
            with_hook(|h| h.check_foreground(now_ns()));
            LRESULT(0)
        }
        WM_APP_SHOW => {
            if let Some(e) = ENGINE.get() {
                e.invoke_show_window();
            }
            LRESULT(0)
        }
        WM_APP_TOGGLE => {
            with_hook(|h| {
                let enabled = !h.engine.enabled();
                h.set_enabled(enabled, now_ns())
            });
            LRESULT(0)
        }
        WM_APP_SET_ENABLED => {
            with_hook(|h| h.set_enabled(wparam.0 != 0, now_ns()));
            LRESULT(0)
        }
        WM_APP_QUIT => {
            if let Some(e) = ENGINE.get() {
                e.request_quit();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn register_ipc_class() {
    let class = win::wide(super::IPC_WINDOW_CLASS);
    let wc = WNDCLASSW {
        style: Default::default(),
        lpfnWndProc: Some(ipc_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: win::hinstance(),
        hIcon: HICON::default(),
        hCursor: HCURSOR::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class.as_ptr()),
    };
    if unsafe { RegisterClassW(&wc) } == 0 {
        crate::errorlog!(
            "RegisterClassW(IPC) failed: {}",
            windows::core::Error::from_thread()
        );
    }
}

fn run(engine: Arc<Engine>) {
    engine.set_hook_alive(true);
    HOOK.with(|h| h.borrow_mut().prepare_trace());
    register_ipc_class();
    let ipc_hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(win::wide(super::IPC_WINDOW_CLASS).as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(win::hinstance()),
            None,
        )
    } {
        Ok(h) => Some(h),
        Err(e) => {
            crate::errorlog!("IPC window creation failed: {e}");
            None
        }
    };
    engine.set_hook_thread(unsafe { GetCurrentThreadId() });

    if let Some(h) = ipc_hwnd {
        unsafe {
            if SetTimer(Some(h), FG_TIMER_ID, 150, None) == 0 {
                crate::warnlog!("SetTimer(focus watchdog) failed");
            }
        }
    }

    let winevent = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let kb = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_proc),
            Some(win::hinstance()),
            0,
        )
    };
    let ms = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(win::hinstance()), 0) };

    match (kb, ms) {
        (Ok(kb), Ok(ms)) => {
            crate::info!("hooks installed (thread {})", unsafe {
                GetCurrentThreadId()
            });
            HOOK.with(|h| {
                let mut h = h.borrow_mut();
                let now = now_ns();
                h.on_foreground(win::foreground_window(), now);
                h.recompute(now);
            });
            engine.set_hook_status(Ok(()));
            message_loop(&engine);
            HOOK.with(|h| h.borrow_mut().shutdown(now_ns()));
            unsafe {
                let _ = UnhookWindowsHookEx(kb);
                let _ = UnhookWindowsHookEx(ms);
                if !winevent.is_invalid() {
                    let _ = UnhookWinEvent(winevent);
                }
            }
        }
        (a, b) => {
            let msg = format!(
                "SetWindowsHookExW failed: keyboard={:?} mouse={:?}",
                a.err().map(|e| e.to_string()),
                b.err().map(|e| e.to_string())
            );
            crate::errorlog!("{msg}");
            engine.set_hook_status(Err(msg));
        }
    }

    HOOK.with(|h| h.borrow_mut().flush_trace());
    if let Some(hwnd) = ipc_hwnd {
        unsafe {
            let _ = KillTimer(Some(hwnd), FG_TIMER_ID);
            let _ = DestroyWindow(hwnd);
        }
    }
    crate::info!("hook thread exited");
    engine.set_hook_alive(false);
}

fn message_loop(engine: &Arc<Engine>) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MsgWaitForMultipleObjectsEx, PeekMessageW, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
    };
    let mut msg = MSG::default();
    loop {
        // Wake immediately on any queued message (hooks, IPC, window messages) and at
        // most every 150 ms otherwise, so foreground changes are never delayed.
        unsafe {
            let _ = MsgWaitForMultipleObjectsEx(None, 150, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        loop {
            let got = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool();
            if !got {
                break;
            }
            if msg.hwnd.is_invalid() {
                // Thread message (from other parts of the app).
                let now = now_ns();
                match msg.message {
                    WM_APP_TOGGLE => {
                        let _ = HOOK.try_with(|h| {
                            if let Ok(mut h) = h.try_borrow_mut() {
                                let enabled = !h.engine.enabled();
                                h.set_enabled(enabled, now)
                            }
                        });
                    }
                    WM_APP_SET_ENABLED => {
                        let v = msg.wParam.0 != 0;
                        let _ = HOOK.try_with(|h| {
                            if let Ok(mut h) = h.try_borrow_mut() {
                                h.set_enabled(v, now)
                            }
                        });
                    }
                    WM_APP_RECOMPUTE => {
                        let _ = HOOK.try_with(|h| {
                            if let Ok(mut h) = h.try_borrow_mut() {
                                h.recompute(now)
                            }
                        });
                    }
                    WM_APP_QUIT => return,
                    _ => {}
                }
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Cheap foreground poll (only touches heavy process lookup when the HWND changed).
        with_hook(|h| h.check_foreground(now_ns()));
        if !engine.hook_alive() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::engine::Options;
    use std::sync::atomic::Ordering::Acquire;

    fn setup() -> HookState {
        let mut cfg = Config::default();
        cfg.dash.enabled = true;
        let e = Engine::new(
            cfg,
            Default::default(),
            Options {
                test_input: false,
                trace_prefix: None,
            },
        );
        e.target_focused.store(true, Release);
        HookState::with_engine(e)
    }

    #[test]
    fn dash_needs_a_fresh_press_after_focus_loss_or_toggle() {
        let mut h = setup();
        let e = h.engine.clone();
        assert!(!h.dash_key(true, false, false));
        h.set_enabled(true, 1);
        assert!(!h.dash_key(true, true, false));
        assert!(!h.dash_key(true, false, true));
        assert!(h.dash_key(true, false, false));
        let first = e.dash.generation.load(Acquire);
        assert!(e.dash.current(first));
        assert!(h.dash_key(true, true, false));
        assert!(e.dash.current(first));
        e.target_focused.store(false, Release);
        h.recompute(2);
        assert!(!e.dash.current(first));
        e.target_focused.store(true, Release);
        h.recompute(3);
        assert!(h.dash_key(true, true, false));
        assert!(!e.dash.current(e.dash.generation.load(Acquire)));
        assert!(h.dash_key(false, true, false));
        assert!(h.dash_key(true, false, false));
        let second = e.dash.generation.load(Acquire);
        assert_ne!(first, second);
        assert!(e.dash.current(second));
        h.set_enabled(false, 4);
        assert!(!e.dash.current(second));
        assert!(h.dash_key(false, true, false));
    }

    #[test]
    fn dash_and_mouse_stop_independently() {
        let mut h = setup();
        h.set_enabled(true, 1);
        let e = h.engine.clone();
        e.mouse.begin();
        let mouse = e.mouse.generation.load(Acquire);
        assert!(h.dash_key(true, false, false));
        let dash = e.dash.generation.load(Acquire);
        assert!(e.mouse.current(mouse) && e.dash.current(dash));
        assert!(h.dash_key(false, true, false));
        assert!(!e.dash.current(dash) && e.mouse.current(mouse));
        assert!(h.dash_key(true, false, false));
        e.mouse.end();
        assert!(e.dash.current(e.dash.generation.load(Acquire)));
        e.update_config(|cfg| cfg.dash.enabled = false);
        h.recompute(2);
        assert!(!e.dash.current(e.dash.generation.load(Acquire)));
        assert!(h.dash_key(false, true, false));
        assert!(!h.dash_key(true, false, false));
    }
}
