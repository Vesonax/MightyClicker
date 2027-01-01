//! Shared utilities: monotonic time, precise sleeping, wide strings and the
//! lock-free event log every part of the stand writes into.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

/// Must match `mightyclicker::clock::now_ns` so engine traces and stand logs share a timeline.
pub fn now_ns() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f) }
            .ok()
            .map(|_| f as u64)
            .unwrap_or(10_000_000)
    });
    let mut t = 0i64;
    if unsafe { QueryPerformanceCounter(&mut t) }.is_err() {
        return 0;
    }
    ((t as u128) * 1_000_000_000 / freq as u128) as u64
}

pub const MS: u64 = 1_000_000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub struct HrTimer {
    handle: HANDLE,
}

unsafe impl Send for HrTimer {}
unsafe impl Sync for HrTimer {}

impl HrTimer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0 as u32,
            )
        }
        .or_else(|_| unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0 as u32)
        })
        .expect("waitable timer");
        Self { handle }
    }

    /// Blocks until the monotonic deadline `t_ns`. Sleeps on a high-resolution waitable
    /// timer until ~100 µs before the deadline, then spins.
    pub fn wait_until(&self, t_ns: u64) {
        loop {
            let now = now_ns();
            if now >= t_ns {
                return;
            }
            let remaining = t_ns - now;
            if remaining > 150_000 {
                let due = -(((remaining - 100_000) / 100) as i64);
                unsafe {
                    if SetWaitableTimer(self.handle, &due, 0, None, None, false).is_ok() {
                        let _ = WaitForSingleObject(self.handle, INFINITE);
                    } else {
                        std::thread::sleep(std::time::Duration::from_nanos(remaining - 100_000));
                    }
                }
            } else {
                while now_ns() < t_ns {
                    std::hint::spin_loop();
                }
                return;
            }
        }
    }
}

impl Drop for HrTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

// ------------------------------------------------------------------ event log

pub mod ev {
    pub const DRV_MDOWN: u8 = 1; // driver: physical LMB down sent
    pub const DRV_MUP: u8 = 2; // driver: physical LMB up sent
    pub const DRV_KDOWN: u8 = 3; // driver: key down sent (a = vk)
    pub const DRV_KUP: u8 = 4; // driver: key up sent (a = vk)
    pub const TGT_MDOWN: u8 = 5; // target window: WM_LBUTTONDOWN (raw extra tag in b)
    pub const TGT_MUP: u8 = 6; // target window: WM_LBUTTONUP
    pub const TGT_KDOWN: u8 = 7; // target window: WM_KEYDOWN (a = vk, b = scan code)
    pub const TGT_KUP: u8 = 8; // target window: WM_KEYUP
    pub const OBS_MDOWN: u8 = 9; // observer hook: mouse down (b = source tag)
    pub const OBS_MUP: u8 = 10; // observer hook: mouse up (b = source tag)
    pub const OBS_KDOWN: u8 = 11; // observer hook: key down (a = vk, b = source tag)
    pub const OBS_KUP: u8 = 12; // observer hook: key up (a = vk, b = source tag)
    pub const RAW_MDOWN: u8 = 13; // target raw input: left down (b = source tag)
    pub const RAW_MUP: u8 = 14; // target raw input: left up
    pub const RAW_KDOWN: u8 = 15; // target raw input: key down (a = vk, b = make code << 8 | tag)
    pub const RAW_KUP: u8 = 16; // target raw input: key up
    pub const OTH_MDOWN: u8 = 21; // "other" window got LMB down
    pub const OTH_MUP: u8 = 22;
    pub const OTH_KDOWN: u8 = 23;
    pub const OTH_KUP: u8 = 24;
    pub const FOCUS: u8 = 30; // foreground changed (a = 1 target, 2 other, 0 something else)
    pub const MARK: u8 = 40; // scenario marker (a = MARK_* id, b = scenario index)
    pub const NOTE: u8 = 41; // free-form note (a, b)

    pub const MARK_GROUP_START: u32 = 1;
    pub const MARK_SCENARIO_START: u32 = 2;
    pub const MARK_SCENARIO_END: u32 = 3;
    pub const MARK_TAP_START: u32 = 10;
    pub const MARK_TAP_END: u32 = 11;
    pub const MARK_HOLD_START: u32 = 12;
    pub const MARK_HOLD_END: u32 = 13;
    pub const MARK_STEP: u32 = 14; // b = step counter inside a scenario
}

/// Source tags (in `b` for hook / raw events), derived from `dwExtraInfo`.
pub mod tag {
    pub const UNKNOWN: u32 = 0; // physical or third-party
    pub const DRIVER: u32 = 1; // the stand's "physical" input
    pub const ENGINE: u32 = 2; // MightyClicker's synthetic input
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Ev {
    pub t: u64,
    pub kind: u8,
    pub a: u32,
    pub b: u32,
}

pub struct EvLog {
    buf: Box<[UnsafeCell<Ev>]>,
    len: AtomicU64,
}

unsafe impl Sync for EvLog {}

impl EvLog {
    pub fn new(capacity: usize) -> Self {
        let mut v = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            v.push(UnsafeCell::new(Ev::default()));
        }
        Self {
            buf: v.into_boxed_slice(),
            len: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn push(&self, e: Ev) {
        let i = self.len.fetch_add(1, Relaxed) as usize;
        if i < self.buf.len() {
            unsafe {
                *self.buf[i].get() = e;
            }
        }
    }

    #[inline]
    pub fn now(&self, kind: u8, a: u32, b: u32) {
        self.push(Ev {
            t: now_ns(),
            kind,
            a,
            b,
        });
    }

    pub fn dropped(&self) -> u64 {
        self.len.load(Relaxed).saturating_sub(self.buf.len() as u64)
    }

    /// Returns all recorded events sorted by time.
    pub fn snapshot(&self) -> Vec<Ev> {
        let n = (self.len.load(Relaxed) as usize).min(self.buf.len());
        let mut v: Vec<Ev> = (0..n).map(|i| unsafe { *self.buf[i].get() }).collect();
        v.sort_by_key(|e| e.t);
        v
    }
}

pub fn write_csv(path: &std::path::Path, events: &[Ev]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(f, "t_ns,kind,a,b")?;
    for e in events {
        writeln!(f, "{},{},{},{}", e.t, e.kind, e.a, e.b)?;
    }
    f.flush()
}
