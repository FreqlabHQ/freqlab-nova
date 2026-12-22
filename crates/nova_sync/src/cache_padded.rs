use std::ops::{Deref, DerefMut};

/// Aligns a value to its own cache line, so two values written by different threads
/// (a queue's head and tail) don't share one and bounce it between cores.
///
/// 128 bytes on x86-64 and AArch64: Intel prefetches cache lines in adjacent pairs, and
/// Apple's M-series cores use 128-byte lines. 64 bytes elsewhere.
#[cfg_attr(any(target_arch = "x86_64", target_arch = "aarch64"), repr(align(128)))]
#[cfg_attr(
    not(any(target_arch = "x86_64", target_arch = "aarch64")),
    repr(align(64))
)]
#[derive(Debug, Default)]
pub struct CachePadded<T>(T);

impl<T> CachePadded<T> {
    /// Pads `value`.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// The padded value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for CachePadded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for CachePadded<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_land_on_different_cache_lines() {
        let pair = [CachePadded::new(1_u64), CachePadded::new(2_u64)];
        let distance =
            std::ptr::from_ref(&*pair[1]) as usize - std::ptr::from_ref(&*pair[0]) as usize;
        assert!(distance >= 64, "{distance}");
        let [first, second] = pair;
        assert_eq!((first.into_inner(), *second), (1, 2));
    }
}
