//! Scripted input driver: injects "physical" input (tagged with the test magic so
//! MightyClicker treats it as real hardware input) and runs the scenarios.

use std::sync::Arc;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use crate::util::{self, ev, Ev, EvLog, HrTimer, MS};

pub const TEST_MAGIC: usize = 0x4D43_5445_5354_0001; // = mightyclicker::input::TEST_MAGIC
pub const ALT_MAGIC: usize = 0x4D43_414C_545F_3031; // helper key, ignored by the engine

pub const VK_E: u32 = 0x45;
pub const VK_X: u32 = 0x58;
pub const VK_C: u32 = 0x43;
pub const VK_F2: u32 = 0x71;

#[derive(Clone)]
pub struct Scenario {
    pub name: String,
    pub run: fn(&mut Driver),
}

pub struct Driver {
    pub log: Arc<EvLog>,
    timer: HrTimer,
    pub target: HWND,
    pub other: HWND,
    pub scenario: u32,
}

fn mouse_input(
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    extra: usize,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: extra,
            },
        },
    }
}

fn key_input(vk: u32, down: bool, extra: usize) -> INPUT {
    let sc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk as u16),
                wScan: sc as u16,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(if down {
                    0
                } else {
                    KEYEVENTF_KEYUP.0
                }),
                time: 0,
                dwExtraInfo: extra,
            },
        },
    }
}

impl Driver {
    pub fn new(log: Arc<EvLog>, target: HWND, other: HWND) -> Self {
        Self {
            log,
            timer: HrTimer::new(),
            target,
            other,
            scenario: 0,
        }
    }

    pub fn now(&self) -> u64 {
        util::now_ns()
    }

    pub fn wait_until(&self, t_ns: u64) {
        self.timer.wait_until(t_ns);
    }

    pub fn wait_ms(&self, ms: u64) {
        let t = self.now() + ms * MS;
        self.timer.wait_until(t);
    }

    pub fn mark(&self, id: u32) {
        self.log.now(ev::MARK, id, self.scenario);
    }

    pub fn mouse(&self, down: bool) {
        let t = self.now();
        let flags = if down {
            MOUSEEVENTF_LEFTDOWN
        } else {
            MOUSEEVENTF_LEFTUP
        };
        unsafe {
            SendInput(
                &[mouse_input(flags, TEST_MAGIC)],
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        self.log.push(Ev {
            t,
            kind: if down { ev::DRV_MDOWN } else { ev::DRV_MUP },
            a: 0,
            b: 0,
        });
    }

    pub fn key(&self, vk: u32, down: bool) {
        let t = self.now();
        unsafe {
            SendInput(
                &[key_input(vk, down, TEST_MAGIC)],
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        self.log.push(Ev {
            t,
            kind: if down { ev::DRV_KDOWN } else { ev::DRV_KUP },
            a: vk,
            b: 0,
        });
    }

    pub fn tap_key(&self, vk: u32, hold_ms: u64) {
        self.key(vk, true);
        self.wait_ms(hold_ms);
        self.key(vk, false);
    }

    pub fn tap_mouse(&self, hold_ns: u64) {
        self.mark(ev::MARK_TAP_START);
        self.mouse(true);
        self.wait_until(self.now() + hold_ns);
        self.mouse(false);
        self.mark(ev::MARK_TAP_END);
    }

    /// Presses the global toggle key once.
    pub fn toggle(&self) {
        self.tap_key(VK_F2, 15);
    }

    fn set_foreground(&self, hwnd: HWND) -> bool {
        set_foreground_raw(hwnd)
    }

    pub fn focus_target(&self) -> bool {
        self.set_foreground(self.target)
    }

    pub fn focus_other(&self) -> bool {
        self.set_foreground(self.other)
    }

    fn hold(&self, ms: u64) {
        self.mark(ev::MARK_HOLD_START);
        self.mouse(true);
        self.wait_ms(ms);
        self.mouse(false);
        self.mark(ev::MARK_HOLD_END);
    }

    fn hold_e(&self, total_ms: u64, repeat_every_ms: u64) {
        self.key(VK_E, true);
        let t0 = self.now();
        let mut next = repeat_every_ms;
        while next + repeat_every_ms <= total_ms {
            self.wait_until(t0 + next * MS);
            self.key(VK_E, true); // emulates keyboard auto-repeat
            next += repeat_every_ms;
        }
        self.wait_until(t0 + total_ms * MS);
        self.key(VK_E, false);
    }
}

// ---------------------------------------------------------------- scenarios

/// Brings `hwnd` to the foreground. Uses the documented behaviour that the process
/// which produced the last input event may set the foreground window: a synthetic ALT
/// press is sent when the direct call is refused.
pub fn set_foreground_raw(hwnd: HWND) -> bool {
    unsafe {
        if GetForegroundWindow() == hwnd {
            return true;
        }
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            return true;
        }
        let _ = SendInput(
            &[key_input(0x12, true, ALT_MAGIC)],
            std::mem::size_of::<INPUT>() as i32,
        );
        let _ = SendInput(
            &[key_input(0x12, false, ALT_MAGIC)],
            std::mem::size_of::<INPUT>() as i32,
        );
        let _ = SetForegroundWindow(hwnd);
        GetForegroundWindow() == hwnd
    }
}

fn s_enable(d: &mut Driver) {
    d.toggle();
    d.wait_ms(200);
}

fn s_taps_single(d: &mut Driver) {
    for _ in 0..20 {
        d.tap_mouse(30 * MS);
        d.wait_ms(250);
    }
}

fn s_taps_short(d: &mut Driver) {
    for hold in [3u64, 5, 8, 12] {
        d.mark(ev::MARK_STEP + hold as u32);
        for _ in 0..10 {
            d.tap_mouse(hold * MS);
            d.wait_ms(200);
        }
    }
}

fn s_hold_2s(d: &mut Driver) {
    d.hold(2000);
    d.wait_ms(300);
}

fn s_hold_1s(d: &mut Driver) {
    d.hold(1000);
    d.wait_ms(300);
}

fn s_release_random(d: &mut Driver) {
    for ms in [40u64, 90, 160, 250, 60, 130, 320, 75] {
        d.tap_mouse(ms * MS);
        d.wait_ms(400);
    }
}

fn s_toggle_mid(d: &mut Driver) {
    d.mouse(true);
    d.wait_ms(300);
    d.mark(ev::MARK_STEP + 1);
    d.toggle();
    d.wait_ms(300);
    d.mark(ev::MARK_STEP + 2);
    d.mouse(false);
    d.wait_ms(250);
    d.toggle();
    d.wait_ms(250);
    d.hold(200);
    d.wait_ms(200);
}

fn s_toggle_hold_f2(d: &mut Driver) {
    d.key(VK_F2, true);
    let t0 = d.now();
    for i in 1..=30 {
        d.wait_until(t0 + i * 33 * MS);
        d.key(VK_F2, true); // emulates auto-repeat while the key is held
    }
    d.key(VK_F2, false);
    d.wait_ms(250);
    d.hold(200); // must produce nothing: exactly one toggle happened (off)
    d.wait_ms(250);
    d.toggle();
    d.wait_ms(250);
    d.hold(200); // must produce clicks again
    d.wait_ms(200);
}

fn s_toggle_rapid(d: &mut Driver) {
    for _ in 0..10 {
        d.toggle();
        d.wait_ms(35);
    }
    d.wait_ms(250);
    d.hold(200);
    d.wait_ms(200);
}

fn s_remap_basic(d: &mut Driver) {
    for vk in [VK_E, VK_X, VK_C] {
        d.mark(ev::MARK_STEP + vk);
        d.tap_key(vk, 50);
        d.wait_ms(150);
    }
    d.wait_ms(200);
}

fn s_remap_hold(d: &mut Driver) {
    d.hold_e(600, 40);
    d.wait_ms(200);
}

fn s_remap_multi(d: &mut Driver) {
    d.key(VK_E, true);
    d.wait_ms(20);
    d.key(VK_X, true);
    d.wait_ms(20);
    d.key(VK_C, true);
    d.wait_ms(100);
    d.key(VK_X, false);
    d.wait_ms(50);
    d.key(VK_E, false);
    d.wait_ms(50);
    d.key(VK_C, false);
    d.wait_ms(250);
}

fn s_remap_disable_mid(d: &mut Driver) {
    d.key(VK_E, true);
    let t0 = d.now();
    for i in 1..=5 {
        d.wait_until(t0 + i * 40 * MS);
        d.key(VK_E, true);
    }
    d.mark(ev::MARK_STEP + 1);
    d.toggle(); // off: the synthetic '5' must be released immediately
    for i in 6..=10 {
        d.wait_until(t0 + i * 40 * MS);
        d.key(VK_E, true); // now passes through as physical 'E'
    }
    d.key(VK_E, false);
    d.wait_ms(250);
    d.toggle(); // back on
    d.wait_ms(250);
}

fn s_focus_switch(d: &mut Driver) {
    d.mouse(true);
    d.wait_ms(300);
    d.mark(ev::MARK_STEP + 1);
    let ok = d.focus_other();
    d.log.now(ev::NOTE, 1, ok as u32);
    d.wait_ms(300);
    d.mouse(false); // released while the other window is in front
    d.wait_ms(250);
    d.mark(ev::MARK_STEP + 2);
    let ok = d.focus_target();
    d.log.now(ev::NOTE, 2, ok as u32);
    d.wait_ms(300); // nothing may resume until a fresh press
    d.mark(ev::MARK_STEP + 3);
    d.hold(200);
    d.wait_ms(200);
}

fn s_focus_outside(d: &mut Driver) {
    let ok = d.focus_other();
    d.log.now(ev::NOTE, 3, ok as u32);
    d.wait_ms(200);
    d.mark(ev::MARK_STEP + 1);
    d.tap_mouse(30 * MS);
    for vk in [VK_E, VK_X] {
        d.tap_key(vk, 40);
        d.wait_ms(100);
    }
    d.wait_ms(200);
    let ok = d.focus_target();
    d.log.now(ev::NOTE, 4, ok as u32);
    d.wait_ms(200);
}

/// Groups: each group runs against a fresh MightyClicker instance with its own config.
pub struct Group {
    pub name: &'static str,
    pub config: String,
    pub scenarios: Vec<Scenario>,
}

pub fn groups(quick: bool) -> Vec<Group> {
    let base = |cps: u32, unlimited: bool, window_only: bool| {
        format!(
            "toggle_key = \"F2\"\n[autoclicker]\nenabled = true\nunlimited = {unlimited}\ncps = {cps}\n[remap]\nenabled = true\nbinds = [{{ from = \"E\", to = \"5\" }}, {{ from = \"X\", to = \"6\" }}, {{ from = \"C\", to = \"7\" }}]\n[target]\nactive_window_only = {window_only}\nprocesses = [\"mc-test-stand.exe\"]\n[ui]\nstart_minimized = true\n[tray]\nclose_action = \"disable-and-hide\"\nminimize_to_tray = true\n"
        )
    };
    let mut groups = Vec::new();
    // Main group: everything that does not depend on the rate.
    groups.push(Group {
        name: "main",
        config: base(100, false, true),
        scenarios: vec![
            Scenario {
                name: "setup/enable".to_string(),
                run: s_enable,
            },
            Scenario {
                name: "taps/single_30ms".to_string(),
                run: if quick {
                    s_taps_single_quick
                } else {
                    s_taps_single
                },
            },
            Scenario {
                name: "taps/short".to_string(),
                run: s_taps_short,
            },
            Scenario {
                name: "hold/cps_100".to_string(),
                run: s_hold_2s,
            },
            Scenario {
                name: "release/random".to_string(),
                run: s_release_random,
            },
            Scenario {
                name: "toggle/mid_series".to_string(),
                run: s_toggle_mid,
            },
            Scenario {
                name: "toggle/hold_f2".to_string(),
                run: s_toggle_hold_f2,
            },
            Scenario {
                name: "toggle/rapid".to_string(),
                run: s_toggle_rapid,
            },
            Scenario {
                name: "remap/basic".to_string(),
                run: s_remap_basic,
            },
            Scenario {
                name: "remap/hold".to_string(),
                run: s_remap_hold,
            },
            Scenario {
                name: "remap/multi".to_string(),
                run: s_remap_multi,
            },
            Scenario {
                name: "remap/disable_mid".to_string(),
                run: s_remap_disable_mid,
            },
            Scenario {
                name: "focus/switch".to_string(),
                run: s_focus_switch,
            },
            Scenario {
                name: "focus/outside".to_string(),
                run: s_focus_outside,
            },
        ],
    });
    for cps in [50u32, 200, 500, 1000] {
        groups.push(Group {
            name: match cps {
                50 => "cps50",
                200 => "cps200",
                500 => "cps500",
                _ => "cps1000",
            },
            config: base(cps, false, true),
            scenarios: vec![
                Scenario {
                    name: "setup/enable".to_string(),
                    run: s_enable,
                },
                Scenario {
                    name: format!("hold/cps_{cps}"),
                    run: s_hold_2s,
                },
                Scenario {
                    name: "release/random".to_string(),
                    run: s_release_random,
                },
            ],
        });
    }
    groups.push(Group {
        name: "unlimited",
        config: base(100, true, true),
        scenarios: vec![
            Scenario {
                name: "setup/enable".to_string(),
                run: s_enable,
            },
            Scenario {
                name: "hold/unlimited".to_string(),
                run: s_hold_1s,
            },
            Scenario {
                name: "release/random".to_string(),
                run: s_release_random,
            },
            Scenario {
                name: "taps/single_30ms".to_string(),
                run: s_taps_single,
            },
        ],
    });
    groups.push(Group {
        name: "nowindow",
        config: base(100, false, false),
        scenarios: vec![
            Scenario {
                name: "setup/enable".to_string(),
                run: s_enable,
            },
            Scenario {
                name: "focus/switch_no_limit".to_string(),
                run: s_focus_switch,
            },
        ],
    });
    groups
}

fn s_taps_single_quick(d: &mut Driver) {
    for _ in 0..5 {
        d.tap_mouse(30 * MS);
        d.wait_ms(250);
    }
}

/// Runs all scenarios of a group on the driver thread. Returns when done.
pub fn run_group(driver: &mut Driver, scenarios: &[Scenario], idx_base: u32, done: &dyn Fn()) {
    for (k, sc) in scenarios.iter().enumerate() {
        driver.scenario = idx_base + k as u32;
        driver.wait_ms(300);
        driver.mark(ev::MARK_SCENARIO_START);
        (sc.run)(driver);
        driver.wait_ms(100);
        driver.mark(ev::MARK_SCENARIO_END);
    }
    done();
}
