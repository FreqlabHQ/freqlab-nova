//! Making a thread of the host's own an audio thread: the out-of-process helper's, and the
//! thread pool's. The time-constraint policy on macOS, MMCSS "Pro Audio" on Windows,
//! `SCHED_FIFO` on Linux. Best effort: a refusal leaves a normal thread and is logged.

use std::time::Duration;

/// Asks the scheduler to treat the calling thread as an audio thread with `period` between
/// blocks, for the rest of its life. A refusal is logged (`what` names the thread).
pub(crate) fn promote(period: Duration, what: &str) {
    let period = period.clamp(Duration::from_micros(500), Duration::from_millis(100));
    if let Err(error) = imp::promote(period) {
        log::debug!(
            target: "nova_plugin_host::realtime",
            "couldn't make the {what} thread real-time ({error})"
        );
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::time::Duration;

    #[expect(
        deprecated,
        reason = "libc points at the mach2 crate for these; the calls are stable"
    )]
    pub(super) fn promote(period: Duration) -> Result<(), String> {
        let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: an out-struct.
        if unsafe { libc::mach_timebase_info(&mut timebase) } != 0 || timebase.numer == 0 {
            return Err("no timebase".into());
        }
        let ticks = |time: Duration| {
            (time.as_nanos() as u64 * u64::from(timebase.denom) / u64::from(timebase.numer))
                .min(u64::from(u32::MAX)) as u32
        };
        // Set up like CoreAudio's own IO threads: computation up to half the period, and
        // the whole period as the constraint.
        let mut policy = libc::thread_time_constraint_policy {
            period: ticks(period),
            computation: ticks(period / 2),
            constraint: ticks(period),
            preemptible: 1,
        };
        // SAFETY: this thread's own port and a policy of the declared size.
        let result = unsafe {
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                &mut policy as *mut _ as libc::thread_policy_t,
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(result.to_string())
        }
    }
}

/// The thread joins MMCSS's "Pro Audio" task, as audio drivers' threads do. The
/// registration lasts as long as the thread.
#[cfg(windows)]
mod imp {
    use std::time::Duration;

    pub(super) fn promote(_period: Duration) -> Result<(), String> {
        use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let task: Vec<u16> = "Pro Audio".encode_utf16().chain(Some(0)).collect();
        let mut index = 0;
        // SAFETY: a NUL-terminated task name and an out-value.
        let registered = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
        if registered.is_null() {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use std::time::Duration;

    pub(super) fn promote(_period: Duration) -> Result<(), String> {
        let param = libc::sched_param { sched_priority: 70 };
        // SAFETY: this thread; refused without the privilege (rtkit or limits), which
        // leaves it a normal thread.
        let result =
            unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
        if result == 0 {
            Ok(())
        } else {
            Err(result.to_string())
        }
    }
}
