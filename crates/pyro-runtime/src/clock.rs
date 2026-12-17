//! The loop's clock: [`now`] reads the same monotonic clock as
//! [`Instant::now`] at a fraction of the cost where the platform allows.
//!
//! macOS: `Instant::now` is `clock_gettime(CLOCK_UPTIME_RAW)`, which reads
//! `mach_absolute_time` and converts ticks to a `timespec` with a division
//! (~15 ns on an M1 Pro). The loop reads the clock about three times per task
//! (post stamp, run instant, task end), so that conversion was most of the
//! cost of dispatching a small task. Here the ticks are read directly (~4 ns)
//! and added to an `Instant` sampled once: the same clock, so instants from
//! [`now`] and from `Instant::now` compare as they would among themselves,
//! with [`now`] behind by at most the calibration window (tens of ns), never
//! ahead (a deadline computed from it is never early by `Instant::now`).
//! Elsewhere [`now`] is `Instant::now`.
use std::time::Instant;

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    struct Base {
        instant: Instant,
        ticks: u64,
        /// Fixed-point multiplier `floor((numer << SHIFT) / denom)`, or 0 if
        /// `numer / denom >= 256` (falls back to u128 division).
        mul: u64,
        numer: u64,
        denom: u64,
    }

    /// Shift for fixed-point tick scaling: fits any `numer / denom < 256` in
    /// `u64` (Apple Silicon is 125/3 ≈ 41.7, Intel is 1/1) with < 1 ns drift
    /// over 10+ years of process uptime, and never rounds up past `Instant::now`.
    const SHIFT: u32 = 56;

    static BASE: OnceLock<Base> = OnceLock::new();

    #[cold]
    fn calibrate() -> Base {
        let mut tb = Timebase { numer: 0, denom: 0 };
        // SAFETY: valid out-pointer; the call only fills it.
        let ok = unsafe { mach_timebase_info(&mut tb) } == 0 && tb.numer != 0 && tb.denom != 0;
        let (numer, denom) = if ok { (u64::from(tb.numer), u64::from(tb.denom)) } else { (1, 1) };
        let scaled = (u128::from(numer) << SHIFT) / u128::from(denom);
        let mul = u64::try_from(scaled).unwrap_or(0);
        // The instant was read somewhere between the two tick readings: pair
        // it with the later one so `now()` never runs ahead of `Instant::now`.
        let instant = Instant::now();
        // SAFETY: no preconditions.
        let ticks = unsafe { mach_absolute_time() };
        Base { instant, ticks, mul, numer, denom }
    }

    #[cold]
    fn scale_slow(delta: u64, base: &Base) -> u64 {
        (u128::from(delta) * u128::from(base.numer) / u128::from(base.denom)) as u64
    }

    #[inline]
    pub(crate) fn now() -> Instant {
        let base = BASE.get_or_init(calibrate);
        // SAFETY: no preconditions.
        let ticks = unsafe { mach_absolute_time() };
        let delta = ticks.saturating_sub(base.ticks);
        let nanos = if base.mul != 0 && delta < (1u64 << SHIFT) {
            ((u128::from(delta) * u128::from(base.mul)) >> SHIFT) as u64
        } else {
            scale_slow(delta, base)
        };
        base.instant + Duration::from_nanos(nanos)
    }
}

/// The current instant on the loop's clock (see the module docs).
#[inline]
pub(crate) fn now() -> Instant {
    #[cfg(target_os = "macos")]
    {
        imp::now()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Instant::now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Instants from both clocks interleave in order and stay close.
    #[test]
    fn fast_clock_tracks_instant_now_and_never_runs_ahead() {
        let _ = now();
        for _ in 0..10_000 {
            let a = Instant::now();
            let b = now();
            let c = Instant::now();
            // Never ahead of a later `Instant::now`; behind an earlier one by
            // at most a couple of clock ticks plus the calibration window.
            assert!(b <= c, "{b:?} after {c:?}");
            assert!(a.saturating_duration_since(b) < Duration::from_micros(5), "{a:?} vs {b:?}");
        }
        let t0 = now();
        std::thread::sleep(Duration::from_millis(5));
        let d = now() - t0;
        assert!(d >= Duration::from_millis(5) && d < Duration::from_millis(500), "{d:?}");
    }
}
