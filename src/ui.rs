use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{
    CloseRequestResponse, ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    SetForegroundWindow, ShowWindow, SC_MINIMIZE, SW_RESTORE, WM_KEYDOWN, WM_KILLFOCUS,
    WM_SYSCOMMAND, WM_SYSKEYDOWN,
};

use crate::config::{Bind, CloseAction, Config, Language, Warning};
use crate::diagnostics::{ProcSampler, Summary};
use crate::engine::Engine;
use crate::keys::{self, Vk};
use crate::win;

slint::include_modules!();

pub(crate) static UI_ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();

const SUBCLASS_ID: usize = 0x4D43;

struct Shared {
    engine: Arc<Engine>,
    app: Weak<AppWindow>,
    diag: Weak<DiagnosticsWindow>,
    tray: Weak<TrayIcon>,
    overlay: Option<crate::overlay::Overlay>,
    binds: Rc<VecModel<BindRow>>,
    poll: RefCell<PollState>,
    /// Short timer that re-reads the engine shortly after a command handled on another thread.
    repoll: RefCell<Option<Timer>>,
}

#[derive(Default)]
struct PollState {
    cps_samples: Vec<(u64, u64, u64)>,
    proc: ProcSampler,
    hint_until: Option<Instant>,
    pending_from: Option<Vk>,
    last_binds: Vec<Bind>,
    editor: HWND,
    area: Option<(windows::Win32::Foundation::RECT, u32)>,
}

pub fn run(engine: Arc<Engine>, start_hidden: bool) -> Result<(), slint::PlatformError> {
    let _ = UI_ENGINE.set(engine.clone());
    let app = AppWindow::new()?;
    let tray = TrayIcon::new()?;
    let diag = DiagnosticsWindow::new()?;
    let overlay = crate::overlay::Overlay::new()
        .map_err(|e| {
            crate::errorlog!("Could not create status indicator: {e}");
        })
        .ok();
    let binds = Rc::new(VecModel::from(Vec::<BindRow>::new()));
    let shared = Rc::new(Shared {
        engine: engine.clone(),
        app: app.as_weak(),
        diag: diag.as_weak(),
        tray: tray.as_weak(),
        overlay,
        binds,
        poll: RefCell::new(PollState::default()),
        repoll: RefCell::new(None),
    });

    bind_globals(&shared);
    sync_binds(&shared);
    bind_tray(&shared, &tray);
    poll_status(&shared);
    poll_process(&shared);

    // Window close behaviour (explicit; documented in README).
    {
        let e = engine.clone();
        app.window().on_close_requested(move || {
            e.cancel_capture();
            match e.config().tray.close_action {
                CloseAction::Exit => {
                    e.request_quit();
                    let _ = slint::quit_event_loop();
                }
                CloseAction::DisableAndHide => {
                    e.request_set_enabled(false);
                }
                CloseAction::Hide => {}
            }
            CloseRequestResponse::HideWindow
        });
    }
    // Quit requested from any thread (IPC, tray, close action): stop the event loop now.
    engine.set_quit_ui_hook(Box::new(move || {
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    }));
    // Other threads ask the UI thread to show / hide the window.
    {
        let w = app.as_weak();
        engine.set_show_window_hook(Box::new(move || {
            let w = w.clone();
            let _ = slint::invoke_from_event_loop(move || show_window(&w));
        }));
    }
    {
        let w = app.as_weak();
        engine.set_hide_window_hook(Box::new(move || {
            let w = w.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(a) = w.upgrade() {
                    let _ = a.hide();
                }
            });
        }));
    }

    tray.show()?;
    if !start_hidden {
        app.show()?;
        bring_to_front(&app);
    }

    // Timers (kept alive until the event loop returns).
    let timers = start_timers(&shared);
    let result = slint::run_event_loop_until_quit();
    if let Some(a) = app.as_weak().upgrade() {
        remove_minimize_subclass(&a);
    }
    drop(timers);
    result
}

fn set_hint_text(w: &Weak<AppWindow>, msg: String) {
    if let Some(a) = w.upgrade() {
        a.global::<App>().set_hint(msg.into());
    }
}

/// Reports configuration warnings to the user as a transient hint.
fn apply(w: &Weak<AppWindow>, warnings: Vec<Warning>) {
    if !warnings.is_empty() {
        set_hint_text(
            w,
            warnings
                .into_iter()
                .map(|x| x.0)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
}

fn set_hint(s: &Rc<Shared>, msg: String) {
    s.poll.borrow_mut().hint_until = Some(Instant::now() + Duration::from_secs(5));
    set_hint_text(&s.app, msg);
}

fn bind_globals(s: &Rc<Shared>) {
    let a = s.app.upgrade().expect("app alive");
    let g = a.global::<App>();
    g.set_version(crate::engine::APP_VERSION.into());

    macro_rules! config_edit {
        ($setter:ident, $ty:ty, |$v:ident, $c:ident| $body:expr) => {{
            let e = s.engine.clone();
            let s = s.clone();
            g.$setter(move |$v: $ty| {
                let mut next = e.config();
                let $c = &mut next;
                $body;
                if next.dash_conflict() {
                    set_hint(&s, if next.ui.language == Language::Ru {
                        "Q уже занята. Измените назначение или отключите спам-дэш."
                    } else {
                        "Q is in use. Change the binding or turn off dash spam."
                    }.into());
                    return;
                }
                let warnings = e.set_config(next);

                if let Some(a) = s.app.upgrade() {
                    apply(&s.app, warnings);
                    push_config(&s, &a.global::<App>(), &e.config());
                }
            });
        }};
    }

    {
        let e = s.engine.clone();
        let s = s.clone();
        g.on_toggle(move || {
            e.request_toggle();
            schedule_repoll(&s);
        });
    }
    let engine = s.engine.clone();
    g.on_edit_rate(move |editing| engine.editing_rate.store(editing, Relaxed));
    config_edit!(on_set_clicker_enabled, bool, |v, c| c.autoclicker.enabled =
        v);
    config_edit!(on_set_unlimited, bool, |v, c| c.autoclicker.unlimited = v);
    config_edit!(on_set_cps, f32, |v, c| c.autoclicker.cps =
        v.round().clamp(1.0, 1000.0) as u32);
    config_edit!(on_set_dash_enabled, bool, |v, c| c.dash.enabled = v);
    config_edit!(on_set_dash_unlimited, bool, |v, c| c.dash.unlimited = v);
    config_edit!(on_set_dash_rate, f32, |v, c| c.dash.presses_per_second =
        v.round().clamp(1.0, 1000.0) as u32);
    config_edit!(on_set_remap_enabled, bool, |v, c| c.remap.enabled = v);
    config_edit!(on_set_active_window_only, bool, |v, c| c
        .target
        .active_window_only =
        v);
    config_edit!(on_set_ru, bool, |v, c| c.ui.language =
        if v { Language::Ru } else { Language::En });
    config_edit!(on_set_overlay, bool, |v, c| c.ui.overlay = v);
    {
        let e = s.engine.clone();
        let s = s.clone();
        g.on_remove_bind(move |index: i32| {
            let warnings = e.update_config(|c| {
                let i = index.max(0) as usize;
                if i < c.remap.binds.len() {
                    c.remap.binds.remove(i);
                }
            });
            if let Some(a) = s.app.upgrade() {
                apply(&s.app, warnings);
                push_config(&s, &a.global::<App>(), &e.config());
            }
        });
    }
    {
        let e = s.engine.clone();
        let s = s.clone();
        g.on_reset_settings(move || {
            e.cancel_capture();
            let mut cfg = Config::default();
            cfg.ui.language = e.config().ui.language;
            let warnings = e.set_config(cfg);

            if let Some(a) = s.app.upgrade() {
                let g = a.global::<App>();
                apply(&s.app, warnings);
                g.set_capture_slot(-1);
                push_config(&s, &g, &e.config());
            }
        });
    }
    {
        let e = s.engine.clone();
        let w = s.app.clone();
        g.on_capture_key(move |slot: i32, index: i32| {
            if e.begin_capture(slot.max(0) as u32, index) {
                if let Some(a) = w.upgrade() {
                    let g = a.global::<App>();
                    g.set_hint(SharedString::new());
                    g.set_capture_slot(slot);
                    g.set_capture_index(index);
                }
            }
        });
    }
    {
        let e = s.engine.clone();
        let w = s.app.clone();
        g.on_cancel_capture(move || {
            e.cancel_capture();
            if let Some(a) = w.upgrade() {
                a.global::<App>().set_capture_slot(-1);
            }
        });
    }
    {
        let w = s.app.clone();
        g.on_show_window(move || show_window(&w));
    }
    {
        let d = s.diag.clone();
        g.on_show_diagnostics(move || {
            if let Some(d) = d.upgrade() {
                show_diagnostics(&d);
            }
        });
    }
    {
        let e = s.engine.clone();
        g.on_quit(move || {
            e.request_quit();
            let _ = slint::quit_event_loop();
        });
    }
}

// Each independently created top-level Slint component has its own global instance.
fn bind_tray(s: &Rc<Shared>, tray: &TrayIcon) {
    let g = tray.global::<App>();
    let app = s.app.clone();
    g.on_show_window(move || show_window(&app));
    let diag = s.diag.clone();
    g.on_show_diagnostics(move || {
        if let Some(d) = diag.upgrade() {
            show_diagnostics(&d);
        }
    });
    let engine = s.engine.clone();
    g.on_toggle(move || {
        engine.request_toggle();
    });
    let engine = s.engine.clone();
    g.on_quit(move || engine.request_quit());
}

fn window_hwnd(w: &slint::Window) -> Option<HWND> {
    let handle = w.window_handle();
    let raw = handle.window_handle().ok()?;
    match raw.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut std::ffi::c_void)),
        _ => None,
    }
}

fn native_hwnd(a: &AppWindow) -> Option<HWND> {
    window_hwnd(a.window()).or_else(|| {
        // Winit may defer the handle until the event loop has created the native window.
        let hwnd = unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(
                windows::core::PCWSTR::null(),
                windows::core::w!("MightyClicker"),
            )
            .ok()?
        };
        win::own_window(hwnd).then_some(hwnd)
    })
}

fn bring_to_front(a: &AppWindow) {
    if let Some(hwnd) = native_hwnd(a) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        fit_window(hwnd);
    }
}

fn fit_window(hwnd: HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    let Some((area, _)) = crate::overlay::work_area(hwnd) else {
        return;
    };
    let mut r = RECT::default();
    unsafe {
        if IsZoomed(hwnd).as_bool() || GetWindowRect(hwnd, &mut r).is_err() {
            return;
        }
        let w = (r.right - r.left).min(area.right - area.left);
        let h = (r.bottom - r.top).min(area.bottom - area.top);
        let x = r.left.clamp(area.left, area.right - w);
        let y = r.top.clamp(area.top, area.bottom - h);
        if (x, y, w, h) != (r.left, r.top, r.right - r.left, r.bottom - r.top) {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
}

fn style_window(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let dark = 1i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
    win::apply_exe_icon(hwnd);
}

fn show_diagnostics(d: &DiagnosticsWindow) {
    let _ = d.show();
    if let Some(hwnd) = window_hwnd(d.window()) {
        style_window(hwnd);
        fit_window(hwnd);
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn show_window(w: &Weak<AppWindow>) {
    if let Some(a) = w.upgrade() {
        let _ = a.show();
        bring_to_front(&a);
    }
}

fn install_minimize_subclass(a: &AppWindow) {
    let Some(hwnd) = native_hwnd(a) else { return };
    unsafe {
        if !SetWindowSubclass(hwnd, Some(minimize_proc), SUBCLASS_ID, 0).as_bool() {
            crate::warnlog!(
                "SetWindowSubclass failed: {}",
                windows::core::Error::from_thread()
            );
        }
    }
}

fn remove_minimize_subclass(a: &AppWindow) {
    if let Some(hwnd) = native_hwnd(a) {
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(minimize_proc), SUBCLASS_ID);
        }
    }
}

// Window messages merge left/right modifiers. Match the physical codes used by the hook.
fn local_key(vk: Vk, bits: isize) -> Vk {
    let extended = ((bits >> 24) & 1) as u32;
    match vk {
        keys::VK_SHIFT => keys::VK_LSHIFT + u32::from((bits >> 16) & 0xff == 0x36),
        keys::VK_CONTROL => 0xa2 + extended,
        keys::VK_MENU => 0xa4 + extended,
        _ => vk,
    }
}

/// Intercepts the minimize command: the window is hidden (to tray) instead of being
/// minimized, so no iconic state remains on the taskbar.
unsafe extern "system" fn minimize_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref: usize,
) -> LRESULT {
    if let Some(engine) = UI_ENGINE.get() {
        if msg == WM_KILLFOCUS {
            engine.end_editing();
        }
        // Local fallback for keys delivered directly to the editor (e.g. on-screen keyboard).
        // Physical captures were consumed by the hook and never reach this window.
        if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
            && lparam.0 & (1 << 30) == 0
            && engine.capture_key(local_key(wparam.0 as Vk, lparam.0))
        {
            return LRESULT(0);
        }
    }
    if msg == WM_SYSCOMMAND && (wparam.0 & 0xFFF0) == SC_MINIMIZE as usize {
        if let Some(e) = UI_ENGINE.get() {
            if e.config().tray.minimize_to_tray {
                e.invoke_hide_window();
                return LRESULT(0);
            }
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn start_timers(s: &Rc<Shared>) -> Vec<Timer> {
    let mut timers = Vec::new();
    {
        let s = s.clone();
        let t = Timer::default();
        t.start(TimerMode::Repeated, Duration::from_millis(60), move || {
            poll_status(&s)
        });
        timers.push(t);
    }
    {
        let s = s.clone();
        let t = Timer::default();
        t.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            poll_diag(&s)
        });
        timers.push(t);
    }
    {
        let s = s.clone();
        let t = Timer::default();
        t.start(
            TimerMode::Repeated,
            Duration::from_millis(2000),
            move || poll_process(&s),
        );
        timers.push(t);
    }
    {
        let s = s.clone();
        let t = Timer::default();
        t.start(
            TimerMode::Repeated,
            Duration::from_millis(1000),
            move || {
                s.engine.save_if_dirty();
                if !s.engine.hook_alive() && !s.engine.is_quitting() {
                    // The input thread died unexpectedly: surface it and quit cleanly.
                    crate::errorlog!("hook thread is not running; quitting");
                    s.engine.request_quit();
                    let _ = slint::quit_event_loop();
                }
            },
        );
        timers.push(t);
    }
    timers
}

fn set_if_changed<T: PartialEq + Clone>(current: T, new: T, set: impl FnOnce(T)) {
    if current != new {
        set(new);
    }
}

fn poll_status(s: &Rc<Shared>) {
    let Some(a) = s.app.upgrade() else { return };
    let g = a.global::<App>();
    let cfg = s.engine.config();

    if let Some(hwnd) = native_hwnd(&a) {
        let area = crate::overlay::work_area(hwnd);
        let mut p = s.poll.borrow_mut();
        if p.editor != hwnd {
            p.editor = hwnd;
            install_minimize_subclass(&a);
            style_window(hwnd);
        }
        if area != p.area && win::is_visible_window(hwnd) {
            p.area = area;
            drop(p);
            fit_window(hwnd);
        }
    }
    let state = s.engine.state() as i32;
    set_if_changed(g.get_state(), state, |v| g.set_state(v));
    push_config(s, &g, &cfg);
    if let Some(t) = s.tray.upgrade() {
        let tg = t.global::<App>();
        set_if_changed(tg.get_state(), state, |v| tg.set_state(v));
        set_if_changed(tg.get_ru(), g.get_ru(), |v| tg.set_ru(v));
        set_if_changed(tg.get_toggle_key(), g.get_toggle_key(), |v| {
            tg.set_toggle_key(v)
        });
    }

    // Key-capture results produced by the hook thread.
    let results = s.engine.drain_capture_results();
    if !results.is_empty() {
        for (slot, index, vk) in results {
            handle_capture(s, &g, slot, index, vk);
        }
        // A capture may have changed the configuration: show it now, not on the next tick.
        let cfg = s.engine.config();
        push_config(s, &g, &cfg);
    }
    let (cap_slot, cap_index) = s.engine.capture_request();
    set_if_changed(g.get_capture_slot(), cap_slot, |v| g.set_capture_slot(v));
    set_if_changed(g.get_capture_index(), cap_index, |v| g.set_capture_index(v));

    // Transient hint expiry.
    let expired = s
        .poll
        .borrow()
        .hint_until
        .map(|u| Instant::now() >= u)
        .unwrap_or(false);
    if expired {
        g.set_hint(SharedString::new());
        s.poll.borrow_mut().hint_until = None;
    }
}

/// Pushes the configuration snapshot into the UI (only properties that differ).
fn push_config(s: &Rc<Shared>, g: &App, cfg: &Config) {
    set_if_changed(
        g.get_toggle_key().as_str(),
        cfg.toggle_key.as_str(),
        |v: &str| g.set_toggle_key(v.into()),
    );
    set_if_changed(g.get_clicker_enabled(), cfg.autoclicker.enabled, |v| {
        g.set_clicker_enabled(v)
    });
    set_if_changed(g.get_unlimited(), cfg.autoclicker.unlimited, |v| {
        g.set_unlimited(v)
    });
    set_if_changed(g.get_cps(), cfg.autoclicker.cps as f32, |v| g.set_cps(v));
    set_if_changed(g.get_dash_enabled(), cfg.dash.enabled, |v| {
        g.set_dash_enabled(v)
    });
    set_if_changed(g.get_dash_unlimited(), cfg.dash.unlimited, |v| {
        g.set_dash_unlimited(v)
    });
    set_if_changed(g.get_dash_rate(), cfg.dash.presses_per_second as f32, |v| {
        g.set_dash_rate(v)
    });
    set_if_changed(g.get_remap_enabled(), cfg.remap.enabled, |v| {
        g.set_remap_enabled(v)
    });
    set_if_changed(
        g.get_active_window_only(),
        cfg.target.active_window_only,
        |v| g.set_active_window_only(v),
    );
    set_if_changed(g.get_overlay(), cfg.ui.overlay, |v| g.set_overlay(v));
    let ru = cfg.ui.language == Language::Ru;
    set_if_changed(g.get_ru(), ru, |v| {
        g.set_ru(v);
        g.set_hint(SharedString::new());
    });
    if let Some(diag) = s.diag.upgrade() {
        let dg = diag.global::<App>();
        set_if_changed(dg.get_ru(), ru, |v| dg.set_ru(v));
    }
    if let Some(o) = &s.overlay {
        o.update(&s.engine, cfg, s.poll.borrow().editor);
    }
    let label = target_label(cfg);
    set_if_changed(g.get_target_name().as_str(), label.as_str(), |v: &str| {
        g.set_target_name(v.into())
    });

    // Binds model follows the configuration.
    let changed = s.poll.borrow().last_binds != cfg.remap.binds;
    if changed {
        s.poll.borrow_mut().last_binds = cfg.remap.binds.clone();
        sync_binds(s);
    }
}

/// The state is changed on the hook thread; look again shortly after a command instead
/// of waiting for the next periodic poll.
fn schedule_repoll(s: &Rc<Shared>) {
    let s2 = s.clone();
    let t = Timer::default();
    t.start(TimerMode::SingleShot, Duration::from_millis(8), move || {
        poll_status(&s2)
    });
    *s.repoll.borrow_mut() = Some(t);
}

fn handle_capture(s: &Rc<Shared>, g: &App, slot: u32, index: i32, vk: Vk) {
    let e = &s.engine;
    let name = keys::config_name(vk);
    g.set_capture_slot(-1);
    if vk == keys::VK_ESCAPE {
        s.poll.borrow_mut().pending_from = None;
        e.cancel_capture(); // a chained capture (new bind target) is dropped as well
        return;
    }
    let mut cfg = e.config();
    let ru = cfg.ui.language == Language::Ru;
    let reject = |en: &str, russian: &str| {
        s.poll.borrow_mut().pending_from = None;
        e.cancel_capture();
        set_hint(s, if ru { russian } else { en }.to_owned());
    };
    if slot != 0 && vk == e.toggle_key() {
        reject(
            "This is the toggle key. Choose another key.",
            "Это клавиша включения. Выберите другую.",
        );
        return;
    }
    match slot {
        0 => cfg.toggle_key = name,
        1 | 2 => {
            let Some(b) = cfg.remap.binds.get_mut(index as usize) else {
                return;
            };
            if slot == 1 {
                b.from = name;
            } else {
                b.to = name;
            }
        }
        3 => {
            s.poll.borrow_mut().pending_from = Some(vk);
            g.set_pending_from(name.into());
            return;
        }
        4 => {
            let Some(from) = s.poll.borrow_mut().pending_from.take() else {
                return;
            };
            cfg.remap.binds.push(Bind {
                from: keys::config_name(from),
                to: name,
            });
        }
        _ => return,
    }
    if cfg.dash_conflict() {
        reject(
            "Q is reserved for dash spam.",
            "Q используется для спам-дэша.",
        );
    } else if cfg
        .remap
        .binds
        .iter()
        .any(|b| b.to == cfg.toggle_key || b.from == cfg.toggle_key)
    {
        reject(
            "The toggle key is already in a binding.",
            "Клавиша включения уже занята.",
        );
    } else if cfg.remap.binds.iter().any(|b| b.from == b.to) {
        reject("Use two different keys.", "Выберите две разные клавиши.");
    } else if cfg.remap.binds.iter().enumerate().any(|(i, b)| {
        cfg.remap.binds[..i]
            .iter()
            .any(|other| other.from == b.from)
    }) {
        reject(
            "This source key already has a binding.",
            "Эта клавиша уже переназначена.",
        );
    } else {
        e.set_config(cfg);
    }
}

fn sync_binds(s: &Rc<Shared>) {
    let cfg = s.engine.config();
    let rows: Vec<BindRow> = cfg
        .remap
        .binds
        .iter()
        .map(|b| BindRow {
            from: b.from.clone().into(),
            to: b.to.clone().into(),
        })
        .collect();
    s.binds.set_vec(rows);
    if let Some(a) = s.app.upgrade() {
        a.global::<App>().set_binds(ModelRc::from(s.binds.clone()));
    }
}

fn poll_diag(s: &Rc<Shared>) {
    let Some(a) = s.diag.upgrade() else { return };
    if !a.window().is_visible() {
        return;
    }
    let g = a.global::<App>();
    let d = &s.engine.diag;
    let now = crate::clock::now_ns();
    let total = d.total_clicks();

    let mut p = s.poll.borrow_mut();
    let dash_total = s.engine.dash_count.load(Relaxed);
    p.cps_samples
        .retain(|(t, _, _)| now.saturating_sub(*t) < 3_000_000_000);
    p.cps_samples.push((now, total, dash_total));
    let (cps, qps) = match p.cps_samples.first() {
        Some(&(t, c, q)) if now > t => {
            let factor = 1e9 / (now - t) as f64;
            (
                (total - c) as f64 * factor,
                (dash_total - q) as f64 * factor,
            )
        }
        _ => (0.0, 0.0),
    };
    let mut v = Vec::with_capacity(1024);
    d.first_click_lat.copy_recent(512, &mut v);
    let first = crate::diagnostics::summarize(&v);
    d.stop_lat.copy_recent(512, &mut v);
    let stop = crate::diagnostics::summarize(&v);
    d.intervals.copy_recent(1024, &mut v);
    let intervals = crate::diagnostics::summarize(&v);
    let proc = p.proc.sample(now);

    let stats = DiagStats {
        cps: format!("{cps:.0}").into(),
        dash: format!("{qps:.0} / {dash_total}").into(),
        clicks: format!("{total} / {}", d.series.load(Relaxed)).into(),
        after_stop: d.after_stop.load(Relaxed).to_string().into(),
        first_click: fmt_latency(&first).into(),
        stop: fmt_latency(&stop).into(),
        intervals: fmt_interval(&intervals).into(),
        cpu: format!("{:.1} %", proc.cpu_percent).into(),
        memory: format!(
            "{:.1} {}",
            proc.private_mb,
            if g.get_ru() { "МБ" } else { "MB" }
        )
        .into(),
        state_changes: d.state_changes.load(Relaxed).to_string().into(),
        remapped: d.remapped_events.load(Relaxed).to_string().into(),
    };
    g.set_diag(stats);
}

fn fmt_latency(s: &Summary) -> String {
    if s.is_empty() {
        return "—".to_string();
    }
    let ms = |v: f64| v / 1_000_000.0;
    format!(
        "μ {:.3} · p50 {:.3} · p95 {:.3} · max {:.3}",
        ms(s.mean),
        ms(s.median),
        ms(s.p95),
        ms(s.max)
    )
}

fn fmt_interval(s: &Summary) -> String {
    if s.is_empty() {
        return "—".to_string();
    }
    let ms = |v: f64| v / 1_000_000.0;
    format!(
        "μ {:.2} · p95 {:.2} · max {:.2} (n={})",
        ms(s.mean),
        ms(s.p95),
        ms(s.max),
        s.n
    )
}

fn poll_process(s: &Rc<Shared>) {
    let cfg = s.engine.config();
    let running = win::is_process_running(&cfg.target.processes);
    if let Some(a) = s.app.upgrade() {
        let g = a.global::<App>();
        set_if_changed(g.get_target_running(), running, |v| g.set_target_running(v));
    }
}

fn target_label(cfg: &Config) -> String {
    if cfg
        .target
        .processes
        .iter()
        .any(|p| p.eq_ignore_ascii_case(crate::config::DEFAULT_TARGET_PROCESS))
    {
        "Roblox".to_string()
    } else {
        cfg.target
            .processes
            .first()
            .cloned()
            .unwrap_or_else(|| "target".to_string())
    }
}
