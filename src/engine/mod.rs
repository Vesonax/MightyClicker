pub mod clicker;
pub mod hooks;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::config::{Config, Warning};
use crate::diagnostics::Diagnostics;
use crate::input;
use crate::keys::{self, Vk};
use crate::win::OwnedHandle;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const IPC_WINDOW_CLASS: &str = "MightyClicker.Ipc";
pub const IPC_MUTEX_NAME: &str = "Local\\MightyClicker.Instance";

pub const WM_APP_TOGGLE: u32 = WM_APP + 1;
pub const WM_APP_SET_ENABLED: u32 = WM_APP + 2;
pub const WM_APP_RECOMPUTE: u32 = WM_APP + 3;
pub const WM_APP_QUIT: u32 = WM_APP + 4;
pub const WM_APP_SHOW: u32 = WM_APP + 5;

/// The three application states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum AppState {
    Disabled = 0,
    Active = 1,
    Suspended = 2,
}

impl AppState {
    #[inline]
    fn from_u8(v: u8) -> AppState {
        match v {
            1 => AppState::Active,
            2 => AppState::Suspended,
            _ => AppState::Disabled,
        }
    }
}

/// Commands accepted from a second instance / the command line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IpcCommand {
    Show,
    Toggle,
    Enable,
    Disable,
    Exit,
}

impl IpcCommand {
    pub fn message(self) -> (u32, usize) {
        match self {
            IpcCommand::Show => (WM_APP_SHOW, 0),
            IpcCommand::Toggle => (WM_APP_TOGGLE, 0),
            IpcCommand::Enable => (WM_APP_SET_ENABLED, 1),
            IpcCommand::Disable => (WM_APP_SET_ENABLED, 0),
            IpcCommand::Exit => (WM_APP_QUIT, 0),
        }
    }
}

pub struct Options {
    /// Accept `SendInput` events tagged with the test magic as *physical* input (test stand only).
    pub test_input: bool,
    /// When set, write per-event CSV traces with this file prefix.
    pub trace_prefix: Option<PathBuf>,
}

/// Validated, hot-path friendly view of the configuration.
pub struct Runtime {
    pub toggle_key: Vk,
    pub clicker: bool,
    pub dash: bool,
    pub dash_period_ns: u64,
    pub remap: bool,
    pub window_only: bool,
    pub period_ns: u64,
    pub table: Box<[(Vk, Vk)]>,
    pub processes: Vec<String>,
}

impl Runtime {
    fn from_config(cfg: &Config) -> Runtime {
        Runtime {
            toggle_key: keys::parse(&cfg.toggle_key).unwrap_or(0x71),
            clicker: cfg.autoclicker.enabled,
            dash: cfg.dash.enabled,
            dash_period_ns: if cfg.dash.unlimited {
                0
            } else {
                1_000_000_000 / cfg.dash.presses_per_second.max(1) as u64
            },
            remap: cfg.remap.enabled,
            window_only: cfg.target.active_window_only,
            period_ns: if cfg.autoclicker.unlimited || cfg.autoclicker.cps == 0 {
                0
            } else {
                1_000_000_000 / cfg.autoclicker.cps as u64
            },
            table: cfg
                .remap
                .binds
                .iter()
                .filter_map(|b| Some((keys::parse(&b.from)?, keys::parse(&b.to)?)))
                .collect(),
            processes: cfg.target.processes.clone(),
        }
    }

    #[inline]
    fn lookup(&self, vk: Vk) -> Option<Vk> {
        self.table.iter().find(|e| e.0 == vk).map(|e| e.1)
    }
}

/// One recorded event of a trace (only with `--trace`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceEntry {
    pub t: u64,
    pub kind: u8,
    pub a: u32,
    pub b: u32,
}

pub mod tk {
    pub const PDOWN: u8 = 1; // physical LMB down processed by the hook
    pub const PUP: u8 = 2; // physical LMB up processed by the hook
    pub const CLICK: u8 = 3; // SendInput(click) returned (b: 0 = hook thread, 1 = clicker thread)
    pub const SACK: u8 = 4; // stop acknowledged (b: 0 = hook, 1 = clicker)
    pub const KEY: u8 = 5; // synthetic key sent (a = vk, b = 1 down / 0 up)
    pub const STATE: u8 = 7; // state changed (a = new state)
    pub const FG: u8 = 8; // foreground evaluation (a = target focused?)
    pub const TOGGLE: u8 = 9; // enabled flag changed (a = enabled)
    pub const CAPTURE: u8 = 10; // key captured by the UI (a = vk)
}

pub fn write_trace(path: &Path, entries: &[TraceEntry]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(f, "t_ns,kind,a,b")?;
    for e in entries {
        writeln!(f, "{},{},{},{}", e.t, e.kind, e.a, e.b)?;
    }
    f.flush()
}

#[derive(Default)]
struct Capture {
    pending: Option<(u32, i32)>,
    results: Vec<(u32, i32, Vk)>,
}

impl Capture {
    // Capture both halves even if they arrive within one UI frame.
    fn press(&mut self, vk: Vk) -> bool {
        let Some((slot, index)) = self.pending.take() else {
            return false;
        };
        self.results.push((slot, index, vk));
        if slot == 3 && vk != keys::VK_ESCAPE {
            self.pending = Some((4, -1));
        }
        true
    }
}

pub(crate) struct Series {
    enabled: AtomicBool,
    period_ns: AtomicU64,
    running: AtomicBool,
    // Odd generations represent a held button. Old workers cannot resume on re-press.
    generation: AtomicU64,
    start: OwnedHandle,
    stop: OwnedHandle,
}

impl Series {
    fn new(enabled: bool, period_ns: u64) -> Self {
        let event = || {
            OwnedHandle::new(
                unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW"),
            )
            .expect("series event")
        };
        Self {
            enabled: AtomicBool::new(enabled),
            period_ns: AtomicU64::new(period_ns),
            running: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            start: event(),
            stop: event(),
        }
    }

    fn configure(&self, enabled: bool, period_ns: u64) {
        self.period_ns.store(period_ns, Ordering::Relaxed);
        self.enabled.store(enabled, Ordering::Release);
    }

    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    fn begin(&self) {
        use windows::Win32::System::Threading::ResetEvent;
        let gen = self.generation.load(Ordering::Relaxed);
        if gen & 1 == 1 {
            return;
        }
        self.running.store(false, Ordering::Relaxed);
        unsafe {
            let _ = ResetEvent(self.stop.get());
        }
        self.generation
            .store(gen.wrapping_add(1), Ordering::Release);
        unsafe {
            let _ = SetEvent(self.start.get());
        }
    }

    fn end(&self) {
        let gen = self.generation.load(Ordering::Relaxed);
        if gen & 1 == 0 {
            return;
        }
        self.generation
            .store(gen.wrapping_add(1), Ordering::Release);
        unsafe {
            let _ = SetEvent(self.stop.get());
        }
    }

    fn current(&self, gen: u64) -> bool {
        gen & 1 == 1 && self.generation.load(Ordering::Acquire) == gen && self.enabled()
    }
}

pub struct Engine {
    pub diag: Diagnostics,
    pub test_input: bool,
    pub trace_prefix: Option<PathBuf>,

    runtime: RwLock<Arc<Runtime>>,
    config: Mutex<Config>,
    config_path: PathBuf,
    config_dirty: AtomicBool,

    // Authoritative state (written by the hook thread only).
    enabled: AtomicBool,
    target_focused: AtomicBool,
    state: AtomicU8,

    // Hot-path mirrors of the configuration (lock-free reads).
    toggle_key: AtomicU32,
    mouse: Series,
    dash: Series,
    pub dash_count: AtomicU64,
    remap_on: AtomicBool,
    window_only: AtomicBool,

    shutdown_evt: OwnedHandle,

    hook_thread: AtomicU32,
    quitting: AtomicBool,

    // Key capture requested from the UI.
    capture: Mutex<Capture>,
    pub editing_rate: AtomicBool,

    show_window: Mutex<Option<Box<dyn Fn() + Send>>>,
    hide_window: Mutex<Option<Box<dyn Fn() + Send>>>,
    quit_ui: Mutex<Option<Box<dyn Fn() + Send>>>,

    // Outbound synthetic key events: written by the hook thread (non-blocking),
    // drained by the input-sender thread which performs the actual SendInput calls.
    pub(crate) key_ring: crate::input::KeyQueue,
    key_event: OwnedHandle,
    hook_status: Mutex<Option<Result<(), String>>>,
    hook_status_cv: Condvar,
    hook_alive: AtomicBool,
}

impl Engine {
    pub fn new(config: Config, config_path: PathBuf, opts: Options) -> Arc<Engine> {
        let runtime = Arc::new(Runtime::from_config(&config));
        let shutdown_evt = OwnedHandle::new(
            unsafe { CreateEventW(None, true, false, None) }.expect("CreateEventW"),
        )
        .expect("shutdown event");
        let e = Engine {
            toggle_key: AtomicU32::new(runtime.toggle_key),
            mouse: Series::new(runtime.clicker, runtime.period_ns),
            dash: Series::new(runtime.dash, runtime.dash_period_ns),
            dash_count: AtomicU64::new(0),
            remap_on: AtomicBool::new(runtime.remap),
            window_only: AtomicBool::new(runtime.window_only),
            diag: Diagnostics::new(),
            test_input: opts.test_input,
            trace_prefix: opts.trace_prefix,
            runtime: RwLock::new(runtime),
            config: Mutex::new(config),
            config_path,
            config_dirty: AtomicBool::new(false),
            enabled: AtomicBool::new(false),
            target_focused: AtomicBool::new(false),
            state: AtomicU8::new(AppState::Disabled as u8),
            shutdown_evt,
            hook_thread: AtomicU32::new(0),
            quitting: AtomicBool::new(false),
            capture: Mutex::default(),
            editing_rate: AtomicBool::new(false),
            show_window: Mutex::new(None),
            hide_window: Mutex::new(None),
            quit_ui: Mutex::new(None),
            key_ring: crate::input::KeyQueue::new(),
            key_event: OwnedHandle::new(
                unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW"),
            )
            .expect("key event"),
            hook_status: Mutex::new(None),
            hook_status_cv: Condvar::new(),
            hook_alive: AtomicBool::new(false),
        };
        Arc::new(e)
    }

    pub fn config(&self) -> Config {
        self.config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the configuration (validated) and pushes it to the hot-path mirrors.
    pub fn set_config(&self, cfg: Config) -> Vec<Warning> {
        let (cfg, warnings) = cfg.normalized();
        let runtime = Arc::new(Runtime::from_config(&cfg));
        self.toggle_key.store(runtime.toggle_key, Ordering::Relaxed);
        self.mouse.configure(runtime.clicker, runtime.period_ns);
        self.dash.configure(runtime.dash, runtime.dash_period_ns);
        self.remap_on.store(runtime.remap, Ordering::Relaxed);
        self.window_only
            .store(runtime.window_only, Ordering::Relaxed);
        *self.runtime.write().unwrap_or_else(|e| e.into_inner()) = runtime;
        *self.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
        self.config_dirty.store(true, Ordering::Relaxed);
        self.request_recompute();
        warnings
    }

    pub fn update_config(&self, edit: impl FnOnce(&mut Config)) -> Vec<Warning> {
        let mut cfg = self.config();
        edit(&mut cfg);
        self.set_config(cfg)
    }

    pub fn save_if_dirty(&self) -> bool {
        if !self.config_dirty.swap(false, Ordering::Relaxed) {
            return true;
        }
        match crate::config::save(&self.config(), &self.config_path) {
            Ok(()) => true,
            Err(e) => {
                crate::errorlog!("config save failed: {e}");
                self.config_dirty.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    #[inline]
    pub fn state(&self) -> AppState {
        AppState::from_u8(self.state.load(Ordering::Acquire))
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    #[inline]
    pub fn target_focused(&self) -> bool {
        self.target_focused.load(Ordering::Acquire)
    }

    #[inline]
    pub fn toggle_key(&self) -> Vk {
        self.toggle_key.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn remap_on(&self) -> bool {
        self.remap_on.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn window_only(&self) -> bool {
        self.window_only.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn lookup_remap(&self, vk: Vk) -> Option<Vk> {
        let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.lookup(vk)
    }

    pub fn is_target_window(&self, hwnd: HWND) -> bool {
        if hwnd.is_invalid() || !crate::win::is_visible_window(hwnd) {
            return false;
        }
        let Some(image) = crate::win::window_process_image(hwnd) else {
            return false;
        };
        let rt = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.processes.iter().any(|p| p.eq_ignore_ascii_case(&image))
    }

    fn post_to_hook_thread(&self, msg: u32, wparam: usize) -> bool {
        let tid = self.hook_thread.load(Ordering::Acquire);
        tid != 0 && crate::win::post_thread(tid, msg, wparam, 0)
    }

    pub fn request_toggle(&self) -> bool {
        self.post_to_hook_thread(WM_APP_TOGGLE, 0)
    }

    pub fn request_set_enabled(&self, enabled: bool) -> bool {
        self.post_to_hook_thread(WM_APP_SET_ENABLED, enabled as usize)
    }

    pub fn request_recompute(&self) -> bool {
        self.post_to_hook_thread(WM_APP_RECOMPUTE, 0)
    }

    pub fn request_quit(&self) {
        if self.quitting.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let _ = SetEvent(self.shutdown_evt.get());
        }
        self.post_to_hook_thread(WM_APP_QUIT, 0);
        self.invoke_quit_ui();
    }

    pub fn set_quit_ui_hook(&self, f: Box<dyn Fn() + Send>) {
        *self.quit_ui.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    pub fn invoke_quit_ui(&self) {
        if let Some(f) = self
            .quit_ui
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f();
        }
    }

    /// Hook thread: queue a synthetic key transition without calling SendInput in the hook.
    #[inline]
    pub(crate) fn queue_key(&self, vk: Vk, down: bool) -> bool {
        use windows::Win32::System::Threading::SetEvent;
        if !self.key_ring.push(vk, down) {
            return false;
        }
        unsafe {
            let _ = SetEvent(self.key_event.get());
        }
        true
    }

    pub(crate) fn key_event_handle(&self) -> HANDLE {
        self.key_event.get()
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Acquire)
    }

    pub fn set_hook_thread(&self, tid: u32) {
        self.hook_thread.store(tid, Ordering::Release);
    }

    pub fn set_hook_status(&self, status: Result<(), String>) {
        *self.hook_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
        self.hook_status_cv.notify_all();
    }

    /// Waits (up to `timeout`) for the hook thread to report success/failure.
    pub fn wait_hook_status(&self, timeout: std::time::Duration) -> Option<Result<(), String>> {
        let guard = self.hook_status.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _tv) = self
            .hook_status_cv
            .wait_timeout_while(guard, timeout, |s| s.is_none())
            .unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }

    pub(crate) fn shutdown_event(&self) -> HANDLE {
        self.shutdown_evt.get()
    }

    /// Starts capturing the next physical key. `slot` 0 = toggle key, 1/2 = bind
    /// source/target at `index`, 3/4 = new bind source/target.
    pub fn begin_capture(&self, slot: u32, index: i32) -> bool {
        if slot > 3 {
            return false;
        }
        let mut cap = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        cap.results.clear();
        cap.pending = Some((slot, index));
        true
    }

    pub fn cancel_capture(&self) {
        let mut cap = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        cap.pending = None;
        cap.results.clear();
    }

    // Losing focus cancels an incomplete edit, but must not discard a completed
    // press queued during the last UI frame.
    pub fn end_editing(&self) {
        let mut cap = self.capture.lock().unwrap_or_else(|e| e.into_inner());
        if cap.pending.take().is_some() {
            cap.results.clear();
        }
    }

    pub fn capture_key(&self, vk: Vk) -> bool {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .press(vk)
    }

    pub fn drain_capture_results(&self) -> Vec<(u32, i32, Vk)> {
        std::mem::take(
            &mut self
                .capture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .results,
        )
    }

    pub fn set_show_window_hook(&self, f: Box<dyn Fn() + Send>) {
        *self.show_window.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    pub fn set_hide_window_hook(&self, f: Box<dyn Fn() + Send>) {
        *self.hide_window.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    pub fn invoke_show_window(&self) {
        if let Some(f) = self
            .show_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f();
        }
    }

    pub fn invoke_hide_window(&self) {
        if let Some(f) = self
            .hide_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f();
        }
    }

    pub fn set_hook_alive(&self, alive: bool) {
        self.hook_alive.store(alive, Ordering::Release);
    }

    pub fn hook_alive(&self) -> bool {
        self.hook_alive.load(Ordering::Acquire)
    }

    /// Current capture request as `(slot, index)` or `(-1, -1)` (UI polling).
    pub fn capture_request(&self) -> (i32, i32) {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .map(|(slot, i)| (slot as i32, i))
            .unwrap_or((-1, -1))
    }

    pub fn trace_path(&self, which: &str) -> Option<PathBuf> {
        self.trace_prefix.as_ref().map(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("trace");
            p.with_file_name(format!("{stem}-{which}.csv"))
        })
    }

    /// True when the magic `dwExtraInfo` belongs to the test stand and test input is accepted.
    #[inline]
    pub fn is_test_input(&self, extra: usize) -> bool {
        self.test_input && extra == input::TEST_MAGIC
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_pair_does_not_arm_a_third_capture() {
        let mut c = Capture {
            pending: Some((3, -1)),
            ..Default::default()
        };
        assert!(c.press(0x41));
        assert!(c.press(0x35));
        assert!(!c.press(0x44));
        assert_eq!(c.results, [(3, -1, 0x41), (4, -1, 0x35)]);
        c.pending = Some((3, -1));
        assert!(c.press(keys::VK_ESCAPE));
        assert!(!c.press(0x41));
    }

    #[test]
    fn runtime_mirrors_config() {
        let cfg = Config::default();
        let rt = Runtime::from_config(&cfg);
        assert_eq!(rt.toggle_key, 0x71);
        assert_eq!(rt.period_ns, 10_000_000);
        assert_eq!(rt.lookup(0x45), Some(0x35));
        assert_eq!(rt.lookup(0x58), Some(0x36));
        assert_eq!(rt.lookup(0x43), Some(0x37));
        assert_eq!(rt.lookup(0x41), None);
    }

    #[test]
    fn unlimited_has_zero_period() {
        let mut cfg = Config::default();
        cfg.autoclicker.unlimited = true;
        let rt = Runtime::from_config(&cfg);
        assert_eq!(rt.period_ns, 0);
        assert_eq!(rt.dash_period_ns, 50_000_000);
        cfg.autoclicker.unlimited = false;
        cfg.dash.unlimited = true;
        let rt = Runtime::from_config(&cfg);
        assert_eq!(rt.dash_period_ns, 0);
        assert_eq!(rt.period_ns, 10_000_000);
    }
}
