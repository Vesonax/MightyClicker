//! Lock-free performance counters for the diagnostics panel.
//!
//! Everything on the hot path is a relaxed atomic store into a preallocated ring
//! buffer (no allocation, no locks). Percentiles are computed off the hot path by
//! the UI thread from a snapshot of the most recent samples.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Fixed-capacity ring of u64 values. Writers never block; the reader copies what fits.
pub struct Ring {
    buf: Box<[AtomicU64]>,
    count: AtomicU64,
}

impl Ring {
    pub fn new(capacity: usize) -> Self {
        let mut v = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            v.push(AtomicU64::new(0));
        }
        Self {
            buf: v.into_boxed_slice(),
            count: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn total(&self) -> u64 {
        self.count.load(Relaxed)
    }

    #[inline]
    pub fn push(&self, value: u64) {
        let i = self.count.fetch_add(1, Relaxed) as usize;
        self.buf[i % self.buf.len()].store(value, Relaxed);
    }

    /// Copies the `n` most recently written values into `out` (oldest first).
    pub fn copy_recent(&self, n: usize, out: &mut Vec<u64>) {
        let total = self.total() as usize;
        let cap = self.buf.len();
        let avail = total.min(cap);
        let want = avail.min(n);
        out.clear();
        for k in 0..want {
            let idx = (total - want + k) % cap;
            out.push(self.buf[idx].load(Relaxed));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub mean: f64,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
}

impl Summary {
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// Mean / median / p95 / max of an unsorted sample.
pub fn summarize(values: &[u64]) -> Summary {
    if values.is_empty() {
        return Summary::default();
    }
    let mut sorted: Vec<u64> = values.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let sum: u128 = sorted.iter().map(|&v| v as u128).sum();
    let at = |q: f64| -> f64 {
        let pos = q * (n - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        sorted[lo] as f64 + (sorted[hi] as f64 - sorted[lo] as f64) * (pos - lo as f64)
    };
    Summary {
        n,
        mean: sum as f64 / n as f64,
        median: at(0.5),
        p95: at(0.95),
        max: sorted[n - 1] as f64,
    }
}

pub struct Diagnostics {
    pub click_times: Ring,
    pub series: AtomicU64,
    pub first_click_lat: Ring, // ns: physical down (hook) -> first SendInput returned
    pub stop_lat: Ring,        // ns: physical up (hook) -> clicker confirmed stopped
    pub intervals: Ring,       // ns between consecutive clicks inside one series
    pub after_stop: AtomicU64, // synthetic clicks issued at/after the physical release
    pub state_changes: AtomicU64,
    pub remapped_events: AtomicU64,
    press_ns: AtomicU64,
    release_ns: AtomicU64,
    last_click_ns: AtomicU64,
    stop_acked: AtomicBool,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self {
            click_times: Ring::new(4096),
            series: AtomicU64::new(0),
            first_click_lat: Ring::new(512),
            stop_lat: Ring::new(512),
            intervals: Ring::new(1024),
            after_stop: AtomicU64::new(0),
            state_changes: AtomicU64::new(0),
            remapped_events: AtomicU64::new(0),
            press_ns: AtomicU64::new(0),
            release_ns: AtomicU64::new(0),
            last_click_ns: AtomicU64::new(0),
            stop_acked: AtomicBool::new(false),
        }
    }

    /// Physical LMB down was processed by the hook at `now`.
    #[inline]
    pub fn on_press(&self, now: u64) {
        self.press_ns.store(now, Relaxed);
        self.release_ns.store(0, Relaxed);
        self.last_click_ns.store(0, Relaxed);
        self.stop_acked.store(false, Relaxed);
        self.series.fetch_add(1, Relaxed);
    }

    /// Physical LMB up was processed by the hook at `now`.
    #[inline]
    pub fn on_release(&self, now: u64) {
        self.release_ns.store(now, Relaxed);
    }

    #[inline]
    pub fn on_state_change(&self) {
        self.state_changes.fetch_add(1, Relaxed);
    }

    #[inline]
    pub fn on_remapped_event(&self) {
        self.remapped_events.fetch_add(1, Relaxed);
    }

    /// A click was sent; `now` is sampled right after `SendInput` returned.
    #[inline]
    pub fn on_click(&self, now: u64) {
        let last = self.last_click_ns.swap(now, Relaxed);
        if last != 0 && now > last {
            self.intervals.push(now - last);
        }
        self.click_times.push(now);
        let release = self.release_ns.load(Relaxed);
        if release != 0 && now >= release {
            self.after_stop.fetch_add(1, Relaxed);
        }
    }

    /// First click of a series sent right from the hook thread.
    #[inline]
    pub fn on_first_click(&self, now: u64) {
        let press = self.press_ns.load(Relaxed);
        if press != 0 && now >= press {
            self.first_click_lat.push(now - press);
        }
        self.on_click(now);
    }

    /// Stop confirmed at `now` (hook or clicker thread, whichever is first).
    #[inline]
    pub fn on_stop_ack(&self, now: u64) {
        if self.stop_acked.swap(true, Relaxed) {
            return;
        }
        let release = self.release_ns.load(Relaxed);
        if release != 0 && now >= release {
            self.stop_lat.push(now - release);
        }
    }

    pub fn total_clicks(&self) -> u64 {
        self.click_times.total()
    }
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot of the process' own resource usage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcStats {
    pub cpu_percent: f64,
    pub private_mb: f64,
    pub working_set_mb: f64,
}

/// CPU time deltas between two `sample()` calls (wall-clock based).
pub struct ProcSampler {
    last: Option<(u64, u64, u64)>, // kernel 100ns, user 100ns, wall ns
}

impl ProcSampler {
    pub fn new() -> Self {
        Self { last: None }
    }

    pub fn sample(&mut self, now_ns: u64) -> ProcStats {
        let process: HANDLE = unsafe { GetCurrentProcess() };
        let (mut k, mut u, mut c, mut e) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let mut cpu = 0.0;
        if unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) }.is_ok() {
            let ft =
                |f: &FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as u128;
            let kernel = ft(&k) as u64;
            let user = ft(&u) as u64;
            if let Some((pk, pu, pwall)) = self.last {
                let dt = now_ns.saturating_sub(pwall).max(1) as f64;
                let used = (kernel - pk) + (user - pu); // 100 ns units
                cpu = (used as f64 * 100.0 / dt) * 100.0;
            }
            self.last = Some((kernel, user, now_ns));
        }
        let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
        let ok = unsafe {
            GetProcessMemoryInfo(
                process,
                &mut mem as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        }
        .is_ok();
        if ok {
            ProcStats {
                cpu_percent: cpu,
                private_mb: mem.PrivateUsage as f64 / (1024.0 * 1024.0),
                working_set_mb: mem.WorkingSetSize as f64 / (1024.0 * 1024.0),
            }
        } else {
            ProcStats {
                cpu_percent: cpu,
                ..Default::default()
            }
        }
    }
}

impl Default for ProcSampler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_most_recent() {
        let r = Ring::new(4);
        for v in 1..=6u64 {
            r.push(v);
        }
        let mut out = Vec::new();
        r.copy_recent(10, &mut out);
        assert_eq!(out, vec![3, 4, 5, 6]);
        r.copy_recent(2, &mut out);
        assert_eq!(out, vec![5, 6]);
        assert_eq!(r.total(), 6);
    }

    #[test]
    fn percentiles() {
        let s = summarize(&(1..=100).collect::<Vec<_>>());
        assert_eq!(s.n, 100);
        assert!((s.mean - 50.5).abs() < 1e-9);
        assert!((s.median - 50.5).abs() < 1e-9);
        assert!((s.p95 - 95.05).abs() < 0.01);
        assert_eq!(s.max, 100.0);
        assert!(summarize(&[]).is_empty());
    }

    #[test]
    fn stop_accounting() {
        let d = Diagnostics::new();
        d.on_press(1000);
        d.on_first_click(1100);
        d.on_click(1200);
        d.on_release(1250);
        d.on_click(1260); // late click after release -> counted
        d.on_stop_ack(1300);
        d.on_stop_ack(1400); // second ack ignored
        let mut v = Vec::new();
        d.stop_lat.copy_recent(16, &mut v);
        assert_eq!(v, vec![50]);
        assert_eq!(d.after_stop.load(Relaxed), 1);
        let mut f = Vec::new();
        d.first_click_lat.copy_recent(16, &mut f);
        assert_eq!(f, vec![100]);
        let mut iv = Vec::new();
        d.intervals.copy_recent(16, &mut iv);
        assert_eq!(iv, vec![100, 60]);
    }
}
