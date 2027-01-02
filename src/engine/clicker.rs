use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{
    CancelWaitableTimer, CreateWaitableTimerExW, SetWaitableTimer, WaitForMultipleObjects,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

use super::{tk, AppState, Engine, Series, TraceEntry};
use crate::clock::now_ns;
use crate::input;
use crate::win::OwnedHandle;

/// Do not arm the timer for waits shorter than this; use a short bounded sleep loop.
const MIN_WAIT_NS: u64 = 50_000;
/// Preallocated trace capacity (test mode only).
const TRACE_CAPACITY: usize = 4_000_000;

pub fn spawn(engine: Arc<Engine>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("clicker".into())
        .stack_size(256 * 1024)
        .spawn(move || run(engine))
        .expect("failed to spawn clicker thread")
}

pub fn spawn_dash(engine: Arc<Engine>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("dash".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            run_series(&engine, &engine.dash, |event| {
                if event != Tick::Stop && input::send_dash() {
                    engine.dash_count.fetch_add(1, Relaxed);
                }
            });
        })
        .expect("failed to spawn dash thread")
}

pub fn spawn_key_sender(engine: Arc<Engine>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("input-sender".into())
        .stack_size(256 * 1024)
        .spawn(move || run_key_sender(engine))
        .expect("failed to spawn key sender thread")
}

fn run_key_sender(engine: Arc<Engine>) {
    let key_event = engine.key_event_handle();
    let shutdown = engine.shutdown_event();
    // Tracks which target keys we currently hold in the OS so they can be released on exit
    // even if `SendInput` failed while active.
    let mut held = [false; 256usize];
    loop {
        let handles = [shutdown, key_event];
        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
        if r == WAIT_OBJECT_0.0 || engine.is_quitting() {
            for (vk, h) in held.iter().enumerate() {
                if *h {
                    input::send_key(vk as u32, false);
                }
            }
            break;
        }
        while let Some(cmd) = engine.key_ring.pop() {
            let idx = (cmd.vk & 0xFF) as usize;
            let ok = input::send_key(cmd.vk, cmd.down) > 0;
            if ok {
                held[idx] = cmd.down;
            }
        }
    }
}

fn create_timer() -> OwnedHandle {
    let mut flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
    loop {
        match unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), flags, TIMER_ALL_ACCESS.0 as u32)
        } {
            Ok(h) => return OwnedHandle::new(h).expect("timer handle"),
            Err(e) if flags != 0 => {
                crate::warnlog!(
                    "high-resolution waitable timer unavailable ({e}); using standard timer"
                );
                flags = 0;
            }
            Err(e) => panic!("CreateWaitableTimerExW failed: {e}"),
        }
    }
}

#[inline]
fn trace_push(trace: &mut Vec<TraceEntry>, t: u64, kind: u8, b: u32) {
    if trace.capacity() > 0 && trace.len() < trace.capacity() {
        trace.push(TraceEntry { t, kind, a: 0, b });
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tick {
    First,
    Repeat,
    Stop,
}

fn run_series(engine: &Engine, series: &Series, mut emit: impl FnMut(Tick)) {
    let timer = create_timer();
    let shutdown = engine.shutdown_event();
    let wake = [shutdown, series.start.get()];
    let wait = [shutdown, series.stop.get(), timer.get()];

    'outer: loop {
        let r = unsafe { WaitForMultipleObjects(&wake, false, INFINITE) }.0;
        if r != WAIT_OBJECT_0.0 + 1 || engine.is_quitting() {
            break;
        }

        let gen = series.generation.load(Acquire);
        series.running.store(true, Release);
        let active =
            || series.current(gen) && !engine.is_quitting() && engine.state() == AppState::Active;
        let mut next = 0u64;
        while active() {
            let now = now_ns();
            if next > now {
                let remaining = next - now;
                if remaining <= MIN_WAIT_NS {
                    std::thread::yield_now();
                    continue;
                }
                let due = -(((remaining + 50) / 100) as i64);
                if unsafe { SetWaitableTimer(timer.get(), &due, 0, None, None, false) }.is_err() {
                    crate::errorlog!("SetWaitableTimer failed");
                    break 'outer;
                }
                let r = unsafe { WaitForMultipleObjects(&wait, false, INFINITE) }.0;
                if r == WAIT_OBJECT_0.0 + 1 {
                    break;
                }
                if r != WAIT_OBJECT_0.0 + 2 {
                    break 'outer;
                }
                continue;
            }

            let first = next == 0;
            emit(if first { Tick::First } else { Tick::Repeat });
            let period = series.period_ns.load(Relaxed);
            let sent = now_ns();
            if period == 0 {
                next = sent;
                std::thread::yield_now();
            } else if first {
                next = sent.saturating_add(period);
            } else {
                // Keep the cadence, skipping missed ticks instead of sending a burst.
                next += (1 + sent.saturating_sub(next) / period) * period;
            }
        }
        unsafe {
            let _ = CancelWaitableTimer(timer.get());
        }
        series.running.store(false, Release);
        emit(Tick::Stop);
    }
    series.running.store(false, Release);
}

fn run(engine: Arc<Engine>) {
    let mut trace: Vec<TraceEntry> = Vec::new();
    if engine.trace_prefix.is_some() {
        trace = Vec::with_capacity(TRACE_CAPACITY);
    }
    run_series(&engine, &engine.mouse, |event| {
        let first = event == Tick::First;
        if event == Tick::Stop {
            let t = now_ns();
            engine.diag.on_stop_ack(t);
            trace_push(&mut trace, t, tk::SACK, 1);
            return;
        }
        input::send_click();
        let t = now_ns();
        engine.diag.on_click(t);
        if first {
            engine.diag.on_first_click(t);
        }
        trace_push(&mut trace, t, tk::CLICK, u32::from(!first));
    });
    if let Some(path) = engine.trace_path("clicker") {
        match super::write_trace(&path, &trace) {
            Ok(()) => crate::info!(
                "trace written: {} ({} entries)",
                path.display(),
                trace.len()
            ),
            Err(e) => crate::errorlog!("trace write failed: {e}"),
        }
    }
    crate::info!("clicker thread exited");
}
