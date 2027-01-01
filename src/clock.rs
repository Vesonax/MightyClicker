//! Monotonic high-resolution time source (QueryPerformanceCounter).

use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static FREQ: OnceLock<u64> = OnceLock::new();

#[inline]
fn frequency() -> u64 {
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f) }
            .ok()
            .map(|_| f as u64)
            .unwrap_or(10_000_000)
    })
}

/// Nanoseconds since an arbitrary fixed point (monotonic, non-decreasing).
#[inline]
pub fn now_ns() -> u64 {
    let mut t = 0i64;
    if unsafe { QueryPerformanceCounter(&mut t) }.is_err() {
        return 0;
    }
    ((t as u128) * 1_000_000_000 / frequency() as u128) as u64
}

#[cfg(test)]
mod tests {
    #[test]
    fn monotonic_and_sane() {
        let a = super::now_ns();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = super::now_ns();
        assert!(b > a);
        assert!(
            b - a > 2_000_000 && b - a < 200_000_000,
            "delta {} ns",
            b - a
        );
    }
}
