//! mc-test-stand — local test stand for MightyClicker.
//!
//!   mc-test-stand suite  [--exe <MightyClicker.exe>] [--out <dir>] [--quick]
//!   mc-test-stand screenshot --title <substring> --out <file.png>
//!
//! The suite starts MightyClicker with a test configuration (`--test-input --trace`),
//! plays the "physical" input with tagged `SendInput`, records every event at three
//! points (sent / system hook / delivered to the target window), stops MightyClicker
//! and writes `report.md`, `results.json` and the raw logs into `--out`.

#![windows_subsystem = "console"]

mod analyze;
mod driver;
mod observer;
mod screenshot;
mod testwin;
mod util;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_APP,
};

use analyze::{ProcSample, Report, ScenarioInfo, ScenarioRun, TraceEntry};
use driver::{Driver, Scenario};
use util::{ev, EvLog, MS};

const IPC_CLASS: &str = "MightyClicker.Ipc";
const WM_APP_QUIT: u32 = WM_APP + 4;
const DEFAULT_EXE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "\\..\\..\\target\\release\\MightyClicker.exe"
);

enum Mode {
    Suite {
        exe: PathBuf,
        out: PathBuf,
        quick: bool,
    },
    Screenshot {
        title: String,
        out: PathBuf,
    },
}

fn parse_args() -> Result<Mode, String> {
    let mut args = std::env::args().skip(1);
    let mode = args
        .next()
        .ok_or("usage: mc-test-stand suite|screenshot ...")?;
    match mode.as_str() {
        "suite" => {
            let (mut exe, mut out, mut quick) = (PathBuf::from(DEFAULT_EXE), None, false);
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--exe" => exe = PathBuf::from(args.next().ok_or("--exe needs a path")?),
                    "--out" => {
                        out = Some(PathBuf::from(args.next().ok_or("--out needs a directory")?))
                    }
                    "--quick" => quick = true,
                    other => return Err(format!("unknown argument {other}")),
                }
            }
            let out = out.unwrap_or_else(|| {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                PathBuf::from(format!("results/{ts}"))
            });
            Ok(Mode::Suite { exe, out, quick })
        }
        "screenshot" => {
            let (mut title, mut out) = (String::from("MightyClicker"), None);
            while let Some(a) = args.next() {
                match a.as_str() {
                    "--title" => title = args.next().ok_or("--title needs text")?,
                    "--out" => out = Some(PathBuf::from(args.next().ok_or("--out needs a file")?)),
                    other => return Err(format!("unknown argument {other}")),
                }
            }
            Ok(Mode::Screenshot {
                title,
                out: out.unwrap_or_else(|| PathBuf::from("screenshot.png")),
            })
        }
        other => Err(format!("unknown mode {other}")),
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mode = match parse_args() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let code = match mode {
        Mode::Suite { exe, out, quick } => suite(&exe, &out, quick),
        Mode::Screenshot { title, out } => match screenshot::capture(&title, &out) {
            Ok((w, h)) => {
                println!("captured {w}x{h} -> {}", out.display());
                0
            }
            Err(e) => {
                eprintln!("screenshot failed: {e}");
                1
            }
        },
    };
    std::process::exit(code);
}

// ------------------------------------------------------------------- helpers

fn ipc_window() -> Option<HWND> {
    unsafe { FindWindowW(PCWSTR(util::wide(IPC_CLASS).as_ptr()), PCWSTR::null()) }.ok()
}

fn wait_ipc(timeout: Duration) -> Option<(HWND, u32)> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(hwnd) =
            unsafe { FindWindowW(PCWSTR(util::wide(IPC_CLASS).as_ptr()), PCWSTR::null()) }
        {
            let mut pid: u32 = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != 0 {
                return Some((hwnd, pid));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

struct Proc {
    handle: windows::Win32::Foundation::HANDLE,
}

impl Proc {
    fn open(pid: u32) -> Option<Proc> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                false,
                pid,
            )
        }
        .ok()?;
        Some(Proc { handle })
    }
    fn sample(&self, t: u64) -> ProcSample {
        let (mut k, mut u, mut c, mut e) = Default::default();
        let mut cpu = 0u64;
        if unsafe { GetProcessTimes(self.handle, &mut c, &mut e, &mut k, &mut u) }.is_ok() {
            let ft = |f: &windows::Win32::Foundation::FILETIME| {
                ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) * 100
            };
            cpu = ft(&k) + ft(&u);
        }
        let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
        let mem_bytes = if unsafe {
            GetProcessMemoryInfo(
                self.handle,
                &mut mem as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        }
        .is_ok()
        {
            mem.PrivateUsage as u64
        } else {
            0
        };
        ProcSample {
            t,
            cpu_ns: cpu,
            mem_bytes,
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

fn cmd_output(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn environment(exe: &Path) -> Vec<(String, String)> {
    let mut v = Vec::new();
    v.push(("date".to_string(), chrono_like_now()));
    v.push((
        "os".to_string(),
        cmd_output("cmd", &["/c", "ver"]).replace("Microsoft ", ""),
    ));
    v.push((
        "cpu".to_string(),
        cmd_output(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_Processor).Name",
            ],
        )
        .replace("  ", " "),
    ));
    let ram = cmd_output(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory/1GB)",
        ],
    );
    if !ram.is_empty() {
        v.push(("ram_gb".to_string(), ram));
    }
    if let Ok(meta) = std::fs::metadata(exe) {
        v.push((
            "MightyClicker.exe".to_string(),
            format!("{} ({} bytes)", exe.display(), meta.len()),
        ));
    }
    v.push((
        "stand".to_string(),
        format!("mc-test-stand {}", env!("CARGO_PKG_VERSION")),
    ));
    v
}

fn chrono_like_now() -> String {
    cmd_output(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz'",
        ],
    )
}

// --------------------------------------------------------------------- suite

fn suite(exe: &Path, out: &Path, quick: bool) -> i32 {
    if !exe.exists() {
        eprintln!("MightyClicker.exe not found at {} (build with `cargo build --release -p mightyclicker`)", exe.display());
        return 2;
    }
    if ipc_window().is_some() {
        eprintln!(
            "A MightyClicker instance is already running. Close it before running the suite."
        );
        return 2;
    }
    std::fs::create_dir_all(out).expect("create output dir");
    let mut log_txt = std::fs::File::create(out.join("stand.log")).expect("stand log");
    let say = |log: &mut std::fs::File, msg: &str| {
        println!("{msg}");
        let _ = writeln!(log, "{msg}");
    };

    let log = Arc::new(EvLog::new(8_000_000));
    testwin::set_log(log.clone());
    let hinst = {
        let hm = unsafe { GetModuleHandleW(None) }.expect("hinstance");
        windows::Win32::Foundation::HINSTANCE(hm.0)
    };
    testwin::register(hinst);
    let target = testwin::create(
        hinst,
        testwin::TARGET_CLASS,
        "MC Test Target",
        120,
        120,
        520,
        320,
    );
    testwin::register_raw_input(target);
    let other = testwin::create(
        hinst,
        testwin::OTHER_CLASS,
        "MC Test Other",
        720,
        160,
        420,
        260,
    );
    let cursor = testwin::park_cursor_on(target);
    let observer = observer::spawn(log.clone(), target, other);
    for _ in 0..10 {
        testwin::pump(10);
    }

    let groups = driver::groups(quick);
    let mut index: Vec<ScenarioInfo> = Vec::new();
    for g in &groups {
        for sc in &g.scenarios {
            index.push(ScenarioInfo {
                idx: index.len() as u32,
                group: g.name.to_string(),
                name: sc.name.clone(),
            });
        }
    }
    let mut traces: Vec<TraceEntry> = Vec::new();
    let mut samples: Vec<ProcSample> = Vec::new();
    let mut exit_codes: Vec<(String, Option<i32>)> = Vec::new();
    let env_info = environment(exe);
    say(&mut log_txt, &format!("output dir: {}", out.display()));
    for (k, v) in &env_info {
        say(&mut log_txt, &format!("{k}: {v}"));
    }

    let mut failure = false;
    for (gi, g) in groups.iter().enumerate() {
        let cfg_path = out.join(format!("config-{}.toml", g.name));
        std::fs::write(&cfg_path, &g.config).expect("write config");
        let trace_prefix = out.join(format!("trace-{}", g.name));
        let mut child = match Command::new(exe)
            .arg("--config")
            .arg(&cfg_path)
            .arg("--test-input")
            .arg("--trace")
            .arg(&trace_prefix)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("failed to start MightyClicker: {e}");
                return 2;
            }
        };
        let Some((ipc, pid)) = wait_ipc(Duration::from_secs(10)) else {
            eprintln!(
                "MightyClicker did not start (no IPC window) for group {}",
                g.name
            );
            let _ = child.kill();
            return 2;
        };
        observer.rehook();
        let proc = Proc::open(pid);
        for _ in 0..10 {
            testwin::pump(10);
        }
        let focused = driver::set_foreground_raw(target);
        for _ in 0..5 {
            testwin::pump(10);
        }
        say(
            &mut log_txt,
            &format!(
                "== group {} (pid {pid}, target foreground: {focused})",
                g.name
            ),
        );
        let idx_base = index
            .iter()
            .find(|s| s.group == g.name)
            .map(|s| s.idx)
            .unwrap_or(0);
        log.now(ev::MARK, ev::MARK_GROUP_START, gi as u32);

        // Idle measurement (first group only): MightyClicker is up, hooks installed, nothing happens.
        if gi == 0 {
            let idle = if quick { 2000 } else { 6000 };
            log.now(ev::NOTE, 300, 0);
            let t_end = util::now_ns() + idle * MS;
            while util::now_ns() < t_end {
                testwin::pump(50);
                if let Some(p) = &proc {
                    samples.push(p.sample(util::now_ns()));
                }
            }
            log.now(ev::NOTE, 301, 0);
        }

        // Scenarios run on the driver thread; the main thread pumps window messages and samples the process.
        let done = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<()>();
        {
            let done = done.clone();
            let log2 = log.clone();
            let scenarios: Vec<Scenario> = g.scenarios.clone();
            let (t, o) = (target.0 as isize, other.0 as isize);
            let sc_idx = idx_base;
            std::thread::Builder::new()
                .name("driver".to_string())
                .spawn(move || {
                    let mut d = Driver::new(
                        log2,
                        HWND(t as *mut std::ffi::c_void),
                        HWND(o as *mut std::ffi::c_void),
                    );
                    let tx2 = tx.clone();
                    driver::run_group(&mut d, &scenarios, sc_idx, &move || {
                        done.store(true, Ordering::Release);
                        let _ = tx2.send(());
                    });
                    let _ = tx.send(());
                })
                .expect("spawn driver");
        }
        let mut last_sample = 0u64;
        while !done.load(Ordering::Acquire) {
            testwin::pump(20);
            let now = util::now_ns();
            if now - last_sample > 100 * MS {
                last_sample = now;
                if let Some(p) = &proc {
                    samples.push(p.sample(now));
                }
            }
        }
        let _ = rx.recv_timeout(Duration::from_secs(1));

        // Exit while input is active (first group only).
        if gi == 0 {
            exit_during_input(&ipc, &mut child, &log, &proc, &mut samples);
        } else {
            let _ = unsafe { PostMessageW(Some(ipc), WM_APP_QUIT, WPARAM(0), LPARAM(0)) };
        }
        let code = wait_child(&mut child, Duration::from_secs(8));
        if code.is_none() {
            say(
                &mut log_txt,
                &format!(
                    "MightyClicker did not exit in time (group {}); killing",
                    g.name
                ),
            );
            let _ = child.kill();
            let _ = child.wait();
            failure = true;
        }
        exit_codes.push((g.name.to_string(), code));
        for which in ["hook", "clicker"] {
            let path = out.join(format!("trace-{}-{}.csv", g.name, which));
            match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let t = analyze::parse_trace(&text);
                    say(&mut log_txt, &format!("trace {which}: {} entries", t.len()));
                    traces.extend(t);
                }
                Err(e) => say(&mut log_txt, &format!("trace {which} missing: {e}")),
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }

    // Final key states (nothing may be held).
    for vk in [0x05u32, 0x06, 0x07, 0x45, 0x58, 0x43, 0x01] {
        let down = unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
        log.now(ev::NOTE, 200 + vk, down as u32);
    }
    observer.stop();
    testwin::restore_cursor(cursor);
    unsafe {
        let _ = DestroyWindow(target);
        let _ = DestroyWindow(other);
    }
    for _ in 0..5 {
        testwin::pump(10);
    }

    // ------------------------------------------------------------ analysis
    let events = log.snapshot();
    let _ = util::write_csv(&out.join("events.csv"), &events);
    let dropped = log.dropped();
    let log_ref = analyze::Log {
        ev: &events,
        trace: &traces,
    };
    let mut runs: Vec<ScenarioRun> = Vec::new();
    let mut open: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    for e in &events {
        if e.kind == ev::MARK {
            if e.a == ev::MARK_SCENARIO_START {
                open.insert(e.b, e.t);
            } else if e.a == ev::MARK_SCENARIO_END {
                if let Some(t0) = open.remove(&e.b) {
                    if let Some(info) = index.get(e.b as usize) {
                        runs.push(ScenarioRun {
                            info: info.clone(),
                            t0,
                            t1: e.t,
                        });
                    }
                }
            }
        }
    }
    let mut blocks: Vec<analyze::Block> = runs
        .iter()
        .map(|r| analyze::analyze_scenario(r, &log_ref))
        .collect();
    blocks.extend(analyze::special_blocks(&log_ref, &samples));
    let (stuck_text, stuck_ok) = analyze::stuck_key_check(&log_ref);
    let global = vec![
        (
            "no stuck keys, synthetic key downs/ups balanced".to_string(),
            stuck_ok,
            stuck_text,
        ),
        (
            "every MightyClicker instance exited cleanly".to_string(),
            exit_codes.iter().all(|(_, c)| *c == Some(0)),
            format!("{exit_codes:?}"),
        ),
        (
            "event log did not overflow".to_string(),
            dropped == 0,
            format!("{dropped} dropped"),
        ),
    ];
    let report = Report {
        environment: env_info,
        blocks,
        global_checks: global,
    };
    let md = analyze::render_markdown(&report);
    std::fs::write(out.join("report.md"), &md).expect("write report");
    std::fs::write(
        out.join("results.json"),
        serde_json::to_string_pretty(&analyze::report_json(&report)).unwrap(),
    )
    .expect("write json");
    say(&mut log_txt, "");
    say(&mut log_txt, &md);
    let all_pass = report.blocks.iter().all(|b| b.result() != Some(false))
        && report.global_checks.iter().all(|c| c.1)
        && !failure;
    say(
        &mut log_txt,
        &format!(
            "\nOVERALL: {} — report: {}",
            if all_pass { "PASS" } else { "FAIL" },
            out.join("report.md").display()
        ),
    );
    if all_pass {
        0
    } else {
        1
    }
}

fn exit_during_input(
    ipc: &HWND,
    child: &mut Child,
    log: &Arc<EvLog>,
    proc: &Option<Proc>,
    samples: &mut Vec<ProcSample>,
) {
    let done = Arc::new(AtomicBool::new(false));
    let done2 = done.clone();
    let log2 = log.clone();
    std::thread::Builder::new()
        .name("driver-exit".to_string())
        .spawn(move || {
            let d = Driver::new(log2, HWND::default(), HWND::default());
            d.mouse(true);
            d.key(driver::VK_E, true);
            let t0 = d.now();
            for i in 1..=8 {
                d.wait_until(t0 + i * 250 * MS);
                d.key(driver::VK_E, true);
            }
            d.key(driver::VK_E, false);
            d.mouse(false);
            done2.store(true, Ordering::Release);
        })
        .expect("spawn exit driver");
    let start = util::now_ns();
    while util::now_ns() < start + 300 * MS {
        testwin::pump(10);
    }
    log.now(ev::NOTE, 100, 0);
    unsafe {
        let _ = PostMessageW(Some(*ipc), WM_APP_QUIT, WPARAM(0), LPARAM(0));
    }
    let code = wait_child_with_pump(child, Duration::from_secs(8), proc, samples);
    log.now(ev::NOTE, 101, code.unwrap_or(-1) as u32);
    let deadline = Instant::now() + Duration::from_secs(6);
    while !done.load(Ordering::Acquire) && Instant::now() < deadline {
        testwin::pump(20);
    }
}

fn wait_child(child: &mut Child, timeout: Duration) -> Option<i32> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        match child.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
    None
}

fn wait_child_with_pump(
    child: &mut Child,
    timeout: Duration,
    proc: &Option<Proc>,
    samples: &mut Vec<ProcSample>,
) -> Option<i32> {
    let start = Instant::now();
    let mut last = 0u64;
    while start.elapsed() < timeout {
        testwin::pump(10);
        let now = util::now_ns();
        if now - last > 50 * MS {
            last = now;
            if let Some(p) = proc {
                samples.push(p.sample(now));
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return status.code();
        }
    }
    None
}
