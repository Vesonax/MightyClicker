//! Input worker threads. Neither the low-level keyboard hook nor the mouse hook ever
//! calls `SendInput`: injecting from inside a hook blocks that hook thread until the
//! injected event traverses the hook chain (including our own hook), which delays
//! delivery of your physical button release and causes extra clicks.
//!
//! - `clicker` thread: performs the first click and the whole click series, driven by
//!   `start_evt` / `stop_evt` and a high-resolution timer.
//! - `input-sender` thread: drains the lock-free key queue from the hook thread and
//!   calls `SendInput` for remapped keys (and releases all held synthetic keys on exit).

use std::sync::Arc;
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{
    CancelWaitableTimer, CreateWaitableTimerExW, SetWaitableTimer, WaitForMultipleObjects,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

use super::{tk, Engine, TraceEntry};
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

/// Spawns the thread that turns queued synthetic key transitions into `SendInput`.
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

#[inline]
fn still_active(engine: &Engine, gen: u64) -> bool {
    engine.click_active() && engine.series_gen() == gen
}

fn run(engine: Arc<Engine>) {
    let timer = create_timer();
    let stop = engine.stop_event();
    let shutdown = engine.shutdown_event();
    let timer_h = timer.get();
    let mut trace: Vec<TraceEntry> = Vec::new();
    if engine.trace_prefix.is_some() {
        trace = Vec::with_capacity(TRACE_CAPACITY);
    }

    'outer: loop {
        // Idle: wait for the first click of a new press or shutdown.
        let wake = [shutdown, engine.start_event()];
        let r = unsafe { WaitForMultipleObjects(&wake, false, INFINITE) }.0;
        if r != WAIT_OBJECT_0.0 + 1 || engine.is_quitting() {
            break;
        }

        let gen = engine.series_gen();
        let press_t = engine.series_start();
        engine.set_clicker_in_series(true);

        // First click: sent only if the press is still held at this instant.
        if !still_active(&engine, gen) {
            // Press was already released before we woke up. Nothing to send: acknowledge stop.
            engine.set_clicker_in_series(false);
            let t = now_ns();
            engine.diag.on_stop_ack(t);
            trace_push(&mut trace, t, tk::SACK, 1);
            continue;
        }
        input::send_click();
        let t_sent = now_ns();
        engine.diag.on_click(t_sent);
        engine.diag.on_first_click(t_sent);
        trace_push(&mut trace, t_sent, tk::CLICK, 0);

        let period = engine.period_ns();
        // Anchor the schedule to the first click's SendInput moment (or `press_t` if CPS period
        // is long enough that an extra microsecond offset is irrelevant). Anchor to first-click
        // completion so interval #1 equals `period` cleanly.
        let base = if period == 0 {
            press_t
        } else {
            t_sent.max(press_t)
        };
        let mut k: u64 = 1;

        loop {
            if !still_active(&engine, gen) || engine.is_quitting() {
                break;
            }
            if period == 0 {
                // Unlimited: one click per iteration, yield so the hook thread is never starved.
                if !still_active(&engine, gen) {
                    break;
                }
                input::send_click();
                let t = now_ns();
                engine.diag.on_click(t);
                trace_push(&mut trace, t, tk::CLICK, 1);
                std::thread::yield_now();
                continue;
            }

            let next = base.saturating_add(k * period);
            k += 1;
            let mut woken_by_stop = false;
            loop {
                let now = now_ns();
                if !still_active(&engine, gen) {
                    break;
                }
                if next <= now {
                    break; // due (or late)
                }
                let wait_ns = next - now;
                if wait_ns > MIN_WAIT_NS {
                    let due = -(((wait_ns + 50) / 100) as i64);
                    unsafe {
                        let _ = CancelWaitableTimer(timer_h);
                    }
                    if unsafe { SetWaitableTimer(timer_h, &due, 0, None, None, false) }.is_err() {
                        crate::errorlog!("SetWaitableTimer failed");
                        break 'outer;
                    }
                    let handles = [stop, shutdown, timer_h];
                    let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0;
                    if r == WAIT_OBJECT_0.0 {
                        // Stop signal: break to outer loop and drain any remaining press state.
                        woken_by_stop = true;
                        break;
                    } else if r == WAIT_OBJECT_0.0 + 1 {
                        break 'outer; // shutdown
                    } else if r == WAIT_OBJECT_0.0 + 2 {
                        // Timer fired; loop re-checks click_active/gen before emitting.
                    } else {
                        break;
                    }
                } else {
                    // Sub-50 µs remainder: short interruptible wait on stop (0 ms polls flag).
                    let r = unsafe { WaitForMultipleObjects(&[stop, shutdown], false, 0) }.0;
                    if r == WAIT_OBJECT_0.0 {
                        woken_by_stop = true;
                        break;
                    } else if r == WAIT_OBJECT_0.0 + 1 {
                        break 'outer;
                    }
                    std::thread::yield_now();
                }
            }
            if woken_by_stop {
                unsafe {
                    let _ = CancelWaitableTimer(timer_h);
                }
                break;
            }
            if !still_active(&engine, gen) {
                break;
            }
            if engine.is_quitting() {
                break 'outer;
            }
            input::send_click();
            let t = now_ns();
            engine.diag.on_click(t);
            if trace.capacity() > 0 && trace.len() < trace.capacity() {
                trace.push(TraceEntry {
                    t,
                    kind: tk::CLICK,
                    a: 0,
                    b: 1,
                });
            }
            // Skip missed ticks (never catch up in bursts).
            while base.saturating_add(k * period) <= now_ns() {
                k += 1;
            }
        }

        unsafe {
            let _ = CancelWaitableTimer(timer_h);
        }
        if engine.series_gen() == gen {
            engine.set_clicker_in_series(false);
        }
        let t = now_ns();
        engine.diag.on_stop_ack(t);
        trace_push(&mut trace, t, tk::SACK, 1);
    }

    engine.set_clicker_in_series(false);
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
