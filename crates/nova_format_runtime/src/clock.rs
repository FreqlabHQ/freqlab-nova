//! The host clock: the operating system's monotonic clock in nanoseconds.
//!
//! Audio blocks and MIDI messages are both stamped on it, which is what lets a message be
//! placed at a frame of the block it arrived in. It is the clock each platform's own audio
//! and MIDI APIs stamp with: `mach_absolute_time` on Apple platforms,
//! `QueryPerformanceCounter` on Windows, `CLOCK_MONOTONIC` elsewhere.
//!
//! Every function here is real-time safe: no lock, and no system call beyond the
//! platform's user-space clock read. The tick ratio is asked of the system until a first
//! answer is stored, in an atomic: the first call may come from an audio callback, which
//! must not wait for another thread making it too.

/// Now, in nanoseconds.
pub fn now_ns() -> u64 {
    ticks_to_nanos(imp::now_ticks())
}

/// A reading in the platform clock's own ticks (a CoreAudio or CoreMIDI host time, a
/// performance-counter value) in nanoseconds. Ticks are nanoseconds already where the
/// platform has no tick unit.
pub fn ticks_to_nanos(ticks: u64) -> u64 {
    let (numer, denom) = imp::nanos_per_tick();
    scale(ticks, numer, denom)
}

/// A time in nanoseconds in the platform clock's own ticks, for APIs that schedule in
/// them.
pub fn nanos_to_ticks(nanos: u64) -> u64 {
    let (numer, denom) = imp::nanos_per_tick();
    scale(nanos, denom, numer)
}

/// `value * numer / denom` without overflowing on the way, saturating at the end.
fn scale(value: u64, numer: u64, denom: u64) -> u64 {
    if numer == denom {
        return value;
    }
    u64::try_from(u128::from(value) * u128::from(numer) / u128::from(denom)).unwrap_or(u64::MAX)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[repr(C)]
    #[derive(Default)]
    struct TimebaseInfo {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut TimebaseInfo) -> i32;
    }

    pub(super) fn nanos_per_tick() -> (u64, u64) {
        /// The numerator in the high half, the denominator in the low; 0 until read.
        /// Threads that race to read it store the same value.
        static RATIO: AtomicU64 = AtomicU64::new(0);
        let mut packed = RATIO.load(Ordering::Relaxed);
        if packed == 0 {
            let mut info = TimebaseInfo::default();
            // SAFETY: `info` is a live `mach_timebase_info_data_t`-shaped struct (two
            // `u32`s, `repr(C)`) the call fills.
            let status = unsafe { mach_timebase_info(&mut info) };
            if status != 0 || info.numer == 0 || info.denom == 0 {
                info = TimebaseInfo { numer: 1, denom: 1 };
            }
            packed = u64::from(info.numer) << 32 | u64::from(info.denom);
            RATIO.store(packed, Ordering::Relaxed);
        }
        (packed >> 32, packed & u64::from(u32::MAX))
    }

    pub(super) fn now_ticks() -> u64 {
        // SAFETY: takes no arguments and has no preconditions.
        unsafe { mach_absolute_time() }
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};

    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };

    pub(super) fn nanos_per_tick() -> (u64, u64) {
        /// Ticks per second; 0 until read. Threads that race to read it store the same
        /// value.
        static FREQUENCY: AtomicU64 = AtomicU64::new(0);
        let mut ticks_per_second = FREQUENCY.load(Ordering::Relaxed);
        if ticks_per_second == 0 {
            let mut frequency = 0i64;
            // SAFETY: `frequency` is a live out value; the call cannot fail on any
            // Windows version Rust supports.
            unsafe { QueryPerformanceFrequency(&mut frequency) };
            ticks_per_second = u64::try_from(frequency).unwrap_or(0).max(1);
            FREQUENCY.store(ticks_per_second, Ordering::Relaxed);
        }
        (1_000_000_000, ticks_per_second)
    }

    pub(super) fn now_ticks() -> u64 {
        let mut counter = 0i64;
        // SAFETY: `counter` is a live out value; the call cannot fail on any Windows
        // version Rust supports.
        unsafe { QueryPerformanceCounter(&mut counter) };
        u64::try_from(counter).unwrap_or(0)
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
mod imp {
    pub(super) fn nanos_per_tick() -> (u64, u64) {
        (1, 1)
    }

    pub(super) fn now_ticks() -> u64 {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a live out value, and CLOCK_MONOTONIC exists on every Unix
        // this builds for, so the call cannot fail.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        (now.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(now.tv_nsec as u64)
    }
}

// Targets with no audio or MIDI devices (WebAssembly): the clock exists so the crate
// builds, and never advances.
#[cfg(not(any(unix, windows)))]
mod imp {
    pub(super) fn nanos_per_tick() -> (u64, u64) {
        (1, 1)
    }

    pub(super) fn now_ticks() -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_moves_forward_at_wall_clock_speed() {
        let before = now_ns();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let elapsed = now_ns() - before;
        assert!(elapsed >= 1_000_000, "{elapsed} ns");
        assert!(elapsed < 1_000_000_000, "{elapsed} ns");
    }

    #[test]
    fn ticks_and_nanoseconds_convert_both_ways() {
        // One hour: far past where a 32-bit product would overflow.
        let nanos = 3_600_000_000_000u64;
        let back = ticks_to_nanos(nanos_to_ticks(nanos));
        // Each direction rounds down by less than one unit of the coarser scale.
        let (numer, denom) = imp::nanos_per_tick();
        assert!(nanos - back <= numer.max(denom), "{nanos} -> {back}");
    }

    #[test]
    fn scaling_does_not_overflow_and_saturates() {
        assert_eq!(scale(u64::MAX, 3, 3), u64::MAX);
        assert_eq!(scale(u64::MAX, 125, 3), u64::MAX);
        assert_eq!(scale(u64::MAX / 2, 1_000_000_000, 10_000_000), u64::MAX);
        assert_eq!(scale(24_000_000, 125, 3), 1_000_000_000);
    }
}
