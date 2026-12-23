//! Allocation checking for real-time code.
//!
//! Install [`CheckingAllocator`] as the global allocator (Nova's `export_plugin!` does this
//! in debug builds), then run audio-thread code inside [`assert_no_alloc`]. Any allocation,
//! reallocation or deallocation inside the scope is a violation:
//!
//! - [`Mode::Abort`] (the default) prints the size and a backtrace, then aborts. Tests use
//!   this: the failure points at the allocating line.
//! - [`Mode::Report`] counts violations instead ([`take_violations`]), so a debug plugin can
//!   keep running in a DAW and log them. Select it with `NOVA_ALLOC_CHECK=report` (read by
//!   [`init_from_env`], which Nova calls at plugin load on the main thread).
//!
//! [`permit_alloc`] re-allows allocation inside a guarded scope (for deliberate, rare
//! exceptions), however deeply the scopes nest. Without the checking allocator installed,
//! the guards cost a thread-local counter update and check nothing.
//!
//! With the `rtsan` feature (dev only, `tools/rtsan.sh`), each guarded scope is also a
//! RealtimeSanitizer real-time context and [`permit_alloc`] a disabled one, so the same
//! scopes catch locks, blocking syscalls and sleeps, which an allocator can't see.
//!
//! The idea is the `assert_no_alloc` crate's; this implementation adds the report mode
//! and backtraces, and depends on `std` alone.

#![cfg_attr(docsrs, feature(doc_cfg))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// What a violation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Print the allocation size and a backtrace, then abort.
    Abort,
    /// Count the violation and continue.
    Report,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Abort as u8);
static VIOLATIONS: AtomicU64 = AtomicU64::new(0);
static LAST_SIZE: AtomicUsize = AtomicUsize::new(0);

// Per-thread counters. On Apple platforms a plugin bundle's `thread_local` storage is
// created with malloc on each thread's first access (that is what RealtimeSanitizer flags
// on a new audio thread), so they live in pthread keys there, whose get/set never allocate.
#[cfg(target_vendor = "apple")]
mod counters {
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Key = usize; // pthread_key_t is `unsigned long` on Apple platforms.
    unsafe extern "C" {
        fn pthread_key_create(
            key: *mut Key,
            destructor: Option<unsafe extern "C" fn(*mut u8)>,
        ) -> i32;
        fn pthread_key_delete(key: Key) -> i32;
        fn pthread_getspecific(key: Key) -> *mut u8;
        fn pthread_setspecific(key: Key, value: *const u8) -> i32;
    }

    /// No key yet. Keys are small indices, so the top of the range is free for marks.
    const UNSET: usize = usize::MAX;
    /// The system refused a key: nothing is counted and nothing is checked.
    const UNAVAILABLE: usize = usize::MAX - 1;

    // An atomic, not a `OnceLock`: this runs inside the allocator, and a `OnceLock` makes
    // a thread that arrives during another's initialisation wait, which first builds that
    // thread's `std::thread` handle on the heap. That allocation comes back here, and the
    // standard library aborts the process on the re-entry.
    static KEY: AtomicUsize = AtomicUsize::new(UNSET);

    fn key() -> Option<Key> {
        match KEY.load(Ordering::Acquire) {
            UNSET => create_key(),
            UNAVAILABLE => None,
            key => Some(key),
        }
    }

    /// Makes a key and offers it as the process's. Threads that race here each make one;
    /// the first to store wins and the others delete theirs, so nobody waits.
    #[cold]
    fn create_key() -> Option<Key> {
        let mut created = 0;
        // SAFETY: `created` is a valid place for the new key; no destructor is set.
        let made = unsafe { pthread_key_create(&mut created, None) == 0 };
        let offered = if made { created } else { UNAVAILABLE };
        let stored = match KEY.compare_exchange(UNSET, offered, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => offered,
            Err(stored) => {
                if made {
                    // SAFETY: `created` is a key this call made and no thread has used.
                    unsafe { pthread_key_delete(created) };
                }
                stored
            }
        };
        (stored != UNAVAILABLE).then_some(stored)
    }

    fn get(key: Key) -> u32 {
        // SAFETY: the key was created by `key`. Values are small integers stored without
        // provenance, never real pointers.
        unsafe { pthread_getspecific(key).addr() as u32 }
    }

    fn set(key: Key, value: u32) {
        // SAFETY: the key was created by `key`. The value is a small integer stored
        // without provenance; nothing dereferences it.
        unsafe { pthread_setspecific(key, std::ptr::without_provenance(value as usize)) };
    }

    pub(crate) fn forbid() -> u32 {
        key().map_or(0, get)
    }
    pub(crate) fn set_forbid(value: u32) {
        if let Some(forbid) = key() {
            set(forbid, value);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_thread_that_loses_the_race_to_make_the_key_uses_the_winners() {
            let key = key().expect("a pthread key");
            // What a thread does that read "no key yet" just before this one stored its own.
            assert_eq!(create_key(), Some(key));
            assert_eq!(KEY.load(Ordering::Acquire), key);

            set_forbid(3);
            assert_eq!(forbid(), 3);
            set_forbid(0);
        }
    }
}

#[cfg(not(target_vendor = "apple"))]
mod counters {
    use std::cell::Cell;

    thread_local! {
        static FORBID: Cell<u32> = const { Cell::new(0) };
    }

    pub(crate) fn forbid() -> u32 {
        FORBID.try_with(Cell::get).unwrap_or(0)
    }
    pub(crate) fn set_forbid(value: u32) {
        let _ = FORBID.try_with(|count| count.set(value));
    }
}

/// Sets the violation mode for the whole process.
pub fn set_mode(mode: Mode) {
    MODE.store(mode as u8, Ordering::Relaxed);
}

/// The current violation mode.
pub fn mode() -> Mode {
    if MODE.load(Ordering::Relaxed) == Mode::Report as u8 {
        Mode::Report
    } else {
        Mode::Abort
    }
}

/// Reads `NOVA_ALLOC_CHECK` (`report` or `abort`). Call from a non-real-time thread.
pub fn init_from_env() {
    match std::env::var("NOVA_ALLOC_CHECK").as_deref() {
        Ok("report") => set_mode(Mode::Report),
        Ok("abort") => set_mode(Mode::Abort),
        _ => {}
    }
}

/// Violations counted in [`Mode::Report`] since the last call, with the size of the most
/// recent one. Real-time safe.
pub fn take_violations() -> Option<(u64, usize)> {
    let count = VIOLATIONS.swap(0, Ordering::Relaxed);
    (count > 0).then(|| (count, LAST_SIZE.load(Ordering::Relaxed)))
}

/// Runs `f`; with [`CheckingAllocator`] installed, any allocation inside is a violation.
#[inline]
pub fn assert_no_alloc<T>(f: impl FnOnce() -> T) -> T {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            counters::set_forbid(counters::forbid().saturating_sub(1));
        }
    }
    counters::set_forbid(counters::forbid().saturating_add(1));
    let _guard = Guard;
    #[cfg(feature = "rtsan")]
    let _realtime = rtsan_standalone::ScopedSanitizeRealtime::default();
    f()
}

/// Runs `f` with allocation allowed again, inside any number of nested [`assert_no_alloc`]
/// scopes. An `assert_no_alloc` inside `f` forbids it again for its own scope.
#[inline]
pub fn permit_alloc<T>(f: impl FnOnce() -> T) -> T {
    // Set the nesting depth aside for the call and put it back afterwards (also when `f`
    // panics), so the permission covers every enclosing scope.
    struct Guard(u32);
    impl Drop for Guard {
        fn drop(&mut self) {
            counters::set_forbid(self.0);
        }
    }
    let _guard = Guard(counters::forbid());
    counters::set_forbid(0);
    #[cfg(feature = "rtsan")]
    let _disabled = rtsan_standalone::ScopedDisabler::default();
    f()
}

/// The global allocator that enforces [`assert_no_alloc`] scopes. Forwards to the system
/// allocator.
#[derive(Debug)]
pub struct CheckingAllocator;

impl CheckingAllocator {
    #[inline]
    fn check(&self, size: usize) {
        if counters::forbid() == 0 {
            return;
        }
        // A panic inside a guarded scope allocates its payload and message; let it, so the
        // panic reaches `catch_unwind` and is reported instead of becoming an abort here.
        if std::thread::panicking() {
            return;
        }
        if mode() == Mode::Report {
            VIOLATIONS.fetch_add(1, Ordering::Relaxed);
            LAST_SIZE.store(size, Ordering::Relaxed);
            return;
        }
        // Allocation is fine from here on: we're about to abort.
        permit_alloc(|| {
            use std::io::Write;
            // Straight to stderr, not `eprintln!`: the test harness captures `eprintln!`
            // and the abort would discard it, leaving `cargo test` with only SIGABRT. A
            // write error is ignored rather than panicking inside the allocator.
            let _ = writeln!(
                std::io::stderr().lock(),
                "nova_alloc_check: {size}-byte allocation in a real-time scope (Dsp::process \
                 must not allocate: allocate in Dsp::new; NOVA_ALLOC_CHECK=report counts \
                 instead of aborting)\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        });
        std::process::abort();
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged, so
// `System`'s guarantees are this allocator's. `check` only reads counters, except on the
// abort path, where it allocates inside `permit_alloc` and so doesn't re-enter itself.
unsafe impl GlobalAlloc for CheckingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.check(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        self.check(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract for `layout`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        self.check(new_size);
        // SAFETY: `ptr` came from this allocator, which is to say from `System`, with
        // `layout`; the caller upholds the rest of `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.check(layout.size());
        // SAFETY: `ptr` came from this allocator, which is to say from `System`, with
        // `layout`, as `GlobalAlloc::dealloc` requires of the caller.
        unsafe { System.dealloc(ptr, layout) }
    }
}

// Both tests allocate inside a guarded scope on purpose, which RealtimeSanitizer (the
// `rtsan` feature) rightly stops.
#[cfg(all(test, not(feature = "rtsan")))]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOCATOR: CheckingAllocator = CheckingAllocator;

    // One test so the process-wide mode isn't raced by parallel tests.
    #[test]
    fn report_mode_counts_violations_and_permit_allows() {
        set_mode(Mode::Report);
        let _ = take_violations();
        assert_no_alloc(|| {
            let mut x = 0_u32;
            for i in 0..10 {
                x = x.wrapping_add(i);
            }
            std::hint::black_box(x);
        });
        assert_eq!(take_violations(), None, "plain arithmetic doesn't allocate");

        assert_no_alloc(|| drop(std::hint::black_box(vec![1_u8; 100])));
        let (count, size) = take_violations().expect("violations counted");
        assert_eq!(count, 2, "the allocation and the deallocation");
        assert_eq!(size, 100);

        assert_no_alloc(|| permit_alloc(|| std::hint::black_box(vec![1_u8; 10])));
        assert_eq!(take_violations(), None, "permitted");

        // Permission holds inside nested scopes too, and a scope inside it forbids again.
        assert_no_alloc(|| {
            assert_no_alloc(|| permit_alloc(|| std::hint::black_box(vec![1_u8; 10])))
        });
        assert_eq!(take_violations(), None, "permitted inside nested scopes");
        assert_no_alloc(|| {
            assert_no_alloc(|| {
                // Allocated in the inner forbidden scope, freed in the permitted one.
                permit_alloc(|| drop(assert_no_alloc(|| std::hint::black_box(vec![1_u8; 3]))))
            })
        });
        assert_eq!(take_violations().map(|(count, _)| count), Some(1));
        // After the permission, the enclosing scopes are forbidden again.
        assert_no_alloc(|| {
            assert_no_alloc(|| {
                permit_alloc(|| ());
                drop(std::hint::black_box(vec![1_u8; 5]));
            })
        });
        assert_eq!(take_violations().map(|(count, _)| count), Some(2));

        // Nested scopes stay forbidden until the outermost ends.
        assert_no_alloc(|| assert_no_alloc(|| ()));
        drop(std::hint::black_box(vec![0_u8; 4]));
        assert_eq!(take_violations(), None);
        set_mode(Mode::Abort);
    }

    #[test]
    fn a_panic_inside_a_guarded_scope_unwinds_instead_of_aborting() {
        // Abort mode: if the panic's allocations counted, this process would abort.
        let result = std::panic::catch_unwind(|| {
            assert_no_alloc(|| {
                let value = std::hint::black_box(41);
                panic!("boom {}", value + 1);
            })
        });
        assert!(result.is_err());
        // The guard was released while unwinding.
        drop(std::hint::black_box(vec![0_u8; 8]));
    }
}
