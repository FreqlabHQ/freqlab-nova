//! Making a thread an audio thread, for backends that run their own (WASAPI, ALSA, the null
//! device): the time-constraint policy on macOS, MMCSS "Pro Audio" on Windows, `SCHED_FIFO`
//! on Linux. Best effort: a refusal leaves a normal thread and is logged.
//!
//! CoreAudio, JACK, PipeWire and ASIO call back on threads their API already made real-time.

use std::time::Duration;

/// Keeps the calling thread's real-time scheduling until dropped (Windows reverts MMCSS
/// then). Drop it on the thread that made it.
pub(crate) struct RealtimeThread {
    #[cfg(windows)]
    mmcss: Option<isize>,
    /// Not `Send`: the scheduling belongs to the thread.
    _thread: std::marker::PhantomData<*const ()>,
}

/// Asks the scheduler to run the calling thread as an audio thread that wakes every
/// `period` (one device cycle). `None` when it refused.
pub(crate) fn promote_current_thread(period: Duration) -> Option<RealtimeThread> {
    let period = period.clamp(Duration::from_micros(500), Duration::from_millis(100));
    imp::promote(period)
}

#[cfg(target_os = "macos")]
mod imp {
    use nova_format_runtime::clock::nanos_to_ticks;

    use super::*;

    pub(super) fn promote(period: Duration) -> Option<RealtimeThread> {
        let ticks = |time: Duration| {
            let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
            u32::try_from(nanos_to_ticks(nanos)).unwrap_or(u32::MAX)
        };
        // As CoreAudio's own IO threads: the period, up to half of it computing, all of it
        // as the constraint.
        let mut policy = libc::thread_time_constraint_policy {
            period: ticks(period),
            computation: ticks(period / 2),
            constraint: ticks(period),
            preemptible: 1,
        };
        // SAFETY: the port is this thread's own, and `policy` is a live
        // `thread_time_constraint_policy` whose size in words is the count passed.
        let result = unsafe {
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                &mut policy as *mut _ as libc::thread_policy_t,
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            )
        };
        if result != 0 {
            log::warn!("the system refused real-time scheduling for the audio thread ({result})");
            return None;
        }
        Some(RealtimeThread {
            _thread: std::marker::PhantomData,
        })
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::System::Threading::{
        AVRT_PRIORITY_CRITICAL, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
        AvSetMmThreadPriority,
    };

    pub(super) fn promote(_period: Duration) -> Option<RealtimeThread> {
        // MMCSS's own task for professional audio; the scheduler gives it its period.
        let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut index = 0u32;
        // SAFETY: `task` is a NUL-terminated UTF-16 string and `index` a live out value.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
        if handle.is_null() {
            log::warn!(
                "MMCSS refused the audio thread (error {})",
                std::io::Error::last_os_error()
            );
            return None;
        }
        // SAFETY: `handle` is the non-null MMCSS handle the call above returned for this
        // thread.
        unsafe { AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL) };
        Some(RealtimeThread {
            mmcss: Some(handle as isize),
            _thread: std::marker::PhantomData,
        })
    }

    impl Drop for RealtimeThread {
        fn drop(&mut self) {
            if let Some(handle) = self.mmcss.take() {
                // SAFETY: the handle `promote` got on this thread: the type isn't `Send`, so
                // this is still that thread, and `take` means it is reverted once.
                unsafe { AvRevertMmThreadCharacteristics(handle as _) };
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::*;

    pub(super) fn promote(_period: Duration) -> Option<RealtimeThread> {
        // Under the RTKit or rtprio limits most audio setups configure.
        let param = libc::sched_param { sched_priority: 70 };
        // SAFETY: `pthread_self` is this thread and `param` a live `sched_param`. A refusal
        // (no privilege) leaves the thread as it was.
        let result =
            unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
        if result != 0 {
            log::warn!(
                "the system refused SCHED_FIFO for the audio thread ({result}); add the user \
                 to the audio group or raise its rtprio limit"
            );
            return None;
        }
        Some(RealtimeThread {
            _thread: std::marker::PhantomData,
        })
    }
}
