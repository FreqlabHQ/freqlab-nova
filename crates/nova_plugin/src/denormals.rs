//! Flush-to-zero for the audio thread.
//!
//! Filter and reverb states decay into denormal numbers when the input goes silent, and
//! arithmetic on denormals is many times slower on x86, which shows up as CPU spikes on idle
//! tracks (Apple silicon handles them at full speed; there the mode only keeps results the
//! same whatever the host's mode is). Nova's DSP always runs with the CPU's flush-to-zero
//! (and, on x86, denormals-are-zero) mode on. [`FlushToZero`] chooses how `process` gets
//! there; every other audio-thread callback uses [`ScopedFlushToZero`], which sets the mode
//! for the call and restores the host's afterwards.

/// How `process` turns flush-to-zero on when the host's audio thread runs without it
/// ([`Dsp::FLUSH_TO_ZERO`](crate::Dsp::FLUSH_TO_ZERO)). Most DAWs set it on their audio
/// threads themselves; then both choices cost one register read per call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlushToZero {
    /// Set it on the host's audio thread at the first `process` call and leave it on.
    /// Every call reads the mode and sets it again if the host cleared it. The host's own
    /// processing on that thread then flushes denormals too, as it does in most DAWs.
    #[default]
    Thread,
    /// Set it for each `process` call and restore the host's mode afterwards. Two
    /// writes of the control register per call, which stall the pipeline: about 22 ns
    /// per call on Apple silicon when the host runs without flush-to-zero.
    PerCall,
}

/// Turns flush-to-zero on for this thread and leaves it on ([`FlushToZero::Thread`]).
/// One register read when it is already on. (The web build has no control register and
/// no `process` of this kind.)
#[cfg(not(target_family = "wasm"))]
#[inline]
pub(crate) fn flush_to_zero_on_this_thread() {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    imp::enable();
}

/// Restores the previous floating-point control state when dropped.
pub(crate) struct ScopedFlushToZero {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    previous: usize,
}

#[cfg(target_arch = "x86_64")]
mod imp {
    /// MXCSR flush-to-zero (bit 15) and denormals-are-zero (bit 6).
    const FTZ_DAZ: u32 = (1 << 15) | (1 << 6);

    #[inline]
    pub(super) fn enable() -> usize {
        let mut csr: u32 = 0;
        // SAFETY: stmxcsr/ldmxcsr only read and write this thread's MXCSR register. The
        // load isn't `preserves_flags`: MXCSR's exception flags count among the flags that
        // option promises to leave alone, and the load rewrites them.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
            let next = csr | FTZ_DAZ;
            if next != csr {
                std::arch::asm!("ldmxcsr [{}]", in(reg) &next, options(nostack));
            }
        }
        csr as usize
    }

    #[inline]
    pub(super) fn restore(previous: usize) {
        let previous = previous as u32;
        let mut csr: u32 = 0;
        // SAFETY: as above.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
            if csr != previous {
                std::arch::asm!("ldmxcsr [{}]", in(reg) &previous, options(nostack));
            }
        }
    }

    #[cfg(test)]
    pub(super) fn current() -> usize {
        let mut csr: u32 = 0;
        // SAFETY: as above.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags))
        };
        csr as usize
    }
}

#[cfg(target_arch = "aarch64")]
mod imp {
    /// FPCR flush-to-zero (bit 24). AArch64 has no separate DAZ bit: FZ covers inputs too.
    const FZ: usize = 1 << 24;

    #[inline]
    pub(super) fn enable() -> usize {
        let fpcr: usize;
        // SAFETY: mrs/msr fpcr only read and write this thread's FPCR register.
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack, preserves_flags));
            if fpcr & FZ == 0 {
                // No `nomem` on the writes: it would let LLVM move floating-point
                // code across the FPCR change, so maths could run in the wrong mode.
                std::arch::asm!("msr fpcr, {}", in(reg) fpcr | FZ, options(nostack, preserves_flags));
            }
        }
        fpcr
    }

    #[inline]
    pub(super) fn restore(previous: usize) {
        let fpcr: usize;
        // SAFETY: as above.
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack, preserves_flags));
            if fpcr != previous {
                std::arch::asm!("msr fpcr, {}", in(reg) previous, options(nostack, preserves_flags));
            }
        }
    }

    #[cfg(test)]
    pub(super) fn current() -> usize {
        let fpcr: usize;
        // SAFETY: as above.
        unsafe {
            std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack, preserves_flags))
        };
        fpcr
    }
}

impl ScopedFlushToZero {
    #[inline]
    pub(crate) fn enter() -> Self {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            Self {
                previous: imp::enable(),
            }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Self {}
        }
    }
}

impl Drop for ScopedFlushToZero {
    #[inline]
    fn drop(&mut self) {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        imp::restore(self.previous);
    }
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use super::*;

    #[test]
    fn flushes_denormals_inside_the_scope_and_restores_the_mode() {
        // x86 MXCSR's low six bits are sticky exception flags that arithmetic sets; compare
        // the control bits only.
        #[cfg(target_arch = "x86_64")]
        let control = |csr: usize| csr & !0x3f;
        #[cfg(target_arch = "aarch64")]
        let control = |fpcr: usize| fpcr;
        let before = control(imp::current());
        let tiny = std::hint::black_box(f32::MIN_POSITIVE);
        // Outside the scope (Rust's default mode) a denormal result survives.
        assert!(std::hint::black_box(tiny * 0.5) > 0.0);
        {
            let _ftz = ScopedFlushToZero::enter();
            assert_eq!(std::hint::black_box(tiny) * std::hint::black_box(0.5), 0.0);
            // DAZ: a denormal input reads as zero too (x86; AArch64's FZ covers inputs).
            let denormal = std::hint::black_box(f32::from_bits(1));
            assert_eq!(denormal * std::hint::black_box(2.0), 0.0);
        }
        assert_eq!(control(imp::current()), before);
        assert!(std::hint::black_box(tiny * 0.5) > 0.0);
    }

    #[test]
    fn the_thread_mode_stays_on_and_comes_back_after_the_host_clears_it() {
        let tiny = std::hint::black_box(f32::MIN_POSITIVE);
        let host_mode = imp::current();
        flush_to_zero_on_this_thread();
        // Still on after the call: nothing restores it.
        assert_eq!(std::hint::black_box(tiny) * std::hint::black_box(0.5), 0.0);
        // A scoped callback inside leaves it on too (it restores what it found).
        drop(ScopedFlushToZero::enter());
        assert_eq!(std::hint::black_box(tiny) * std::hint::black_box(0.5), 0.0);
        // The host clears it; the next call sets it again.
        imp::restore(host_mode);
        assert!(std::hint::black_box(tiny * 0.5) > 0.0);
        flush_to_zero_on_this_thread();
        assert_eq!(std::hint::black_box(tiny) * std::hint::black_box(0.5), 0.0);
        imp::restore(host_mode);
    }
}
