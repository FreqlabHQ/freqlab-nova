//! Zeros a render hands the host when it can't run the plugin and was given no buffers.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use parking_lot::Mutex;

/// A block of zeroed samples the render thread reaches without a lock. It only grows, and
/// blocks it outgrew are kept until the engine goes, so a pointer a render handed out stays
/// valid for as long as the unit does.
pub struct Silence {
    /// Samples (of 8 bytes, so either sample type fits) the current block holds.
    frames: AtomicUsize,
    samples: AtomicPtr<f64>,
    /// Every block made, the current one last.
    blocks: Mutex<Vec<Box<[f64]>>>,
}

impl std::fmt::Debug for Silence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Silence")
            .field("frames", &self.frames.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl Silence {
    pub(super) const fn new() -> Self {
        Self {
            frames: AtomicUsize::new(0),
            samples: AtomicPtr::new(std::ptr::null_mut()),
            blocks: Mutex::new(Vec::new()),
        }
    }

    /// Makes room for renders of `frames`. `[non-realtime]`
    pub(super) fn reserve(&self, frames: usize) {
        let mut blocks = self.blocks.lock();
        if frames <= self.frames.load(Ordering::Acquire) {
            return;
        }
        let mut block = vec![0.0f64; frames].into_boxed_slice();
        // The pointer first: a render that reads the old length with the new pointer is
        // within the larger block.
        self.samples.store(block.as_mut_ptr(), Ordering::Release);
        self.frames.store(frames, Ordering::Release);
        blocks.push(block);
    }

    /// `frames` zeroed samples of either type, or null when none that long were reserved.
    /// The host is handed them as an output buffer and must only read them, as it must any
    /// buffer a unit lends. `[realtime-safe]`
    pub fn samples(&self, frames: usize) -> *mut c_void {
        // The length first (see `reserve`).
        if frames > self.frames.load(Ordering::Acquire) {
            return std::ptr::null_mut();
        }
        self.samples.load(Ordering::Acquire).cast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_handed_out_outlives_a_larger_reservation() {
        let silence = Silence::new();
        assert!(silence.samples(1).is_null(), "nothing reserved yet");
        silence.reserve(64);
        let first = silence.samples(64).cast::<f64>();
        assert!(!first.is_null());
        assert!(silence.samples(65).is_null());
        silence.reserve(4096);
        silence.reserve(16);
        assert!(!silence.samples(4096).is_null());
        // SAFETY: the first block is kept while `silence` lives.
        assert_eq!(unsafe { std::slice::from_raw_parts(first, 64) }, [0.0; 64]);
    }
}
