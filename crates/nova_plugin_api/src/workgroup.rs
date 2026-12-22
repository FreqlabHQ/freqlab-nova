//! The host's audio workgroup (macOS 11 and iOS 14 and later): the threads that render audio
//! for one device cycle. A plugin that renders on threads of its own joins them to it, so the
//! system schedules them with the host's render thread and its deadline (Apple's "Adding
//! parallel real-time threads to audio workgroups"). AU hosts hand it over through
//! `kAudioUnitProperty_RenderContextObserver` (AUv3: `renderContextObserver`).

use std::ffi::c_void;
use std::marker::PhantomData;

/// The host's audio workgroup: a retained `os_workgroup_t`. Cheap to clone (a reference
/// count), and real-time safe to clone and drop while the host keeps its own reference.
pub struct AudioWorkgroup {
    raw: *mut c_void,
}

// SAFETY: an `os_workgroup_t` is a thread-safe, reference-counted OS object.
unsafe impl Send for AudioWorkgroup {}
// SAFETY: as above.
unsafe impl Sync for AudioWorkgroup {}

impl std::fmt::Debug for AudioWorkgroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioWorkgroup").finish_non_exhaustive()
    }
}

impl PartialEq for AudioWorkgroup {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod ffi {
    use std::ffi::{c_int, c_void};

    /// `os_workgroup_join_token_s`: where a join is recorded until the thread leaves.
    #[repr(C)]
    pub(super) struct JoinToken {
        pub(super) sig: u32,
        pub(super) opaque: [u8; 36],
    }

    unsafe extern "C" {
        pub(super) fn os_retain(object: *mut c_void) -> *mut c_void;
        pub(super) fn os_release(object: *mut c_void);
        pub(super) fn os_workgroup_join(group: *mut c_void, token: *mut JoinToken) -> c_int;
        pub(super) fn os_workgroup_leave(group: *mut c_void, token: *mut JoinToken);
        pub(super) fn os_workgroup_max_parallel_threads(
            group: *mut c_void,
            attributes: *mut c_void,
        ) -> c_int;
    }
}

impl AudioWorkgroup {
    /// The workgroup `raw` points at, retained; `None` for null.
    ///
    /// # Safety
    ///
    /// `raw` must be null or a live `os_workgroup_t`.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub unsafe fn retain_raw(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is a live workgroup (the caller's contract).
        let raw = unsafe { ffi::os_retain(raw) };
        Some(Self { raw })
    }

    /// The `os_workgroup_t`, for the platform's own APIs. Valid while `self` is.
    pub fn as_raw(&self) -> *mut c_void {
        self.raw
    }

    /// Joins the calling thread to the workgroup until the returned membership drops (on
    /// the same thread). `None` when the system refuses: the workgroup was cancelled, or
    /// the thread is already in one. `[non-realtime]`: call it once when a render thread of
    /// the plugin's starts.
    pub fn join(&self) -> Option<WorkgroupMembership<'_>> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let mut token = Box::new(ffi::JoinToken {
                sig: 0,
                opaque: [0; 36],
            });
            // SAFETY: a live workgroup and a token that stays put (boxed) until the leave.
            let joined = unsafe { ffi::os_workgroup_join(self.raw, &mut *token) } == 0;
            joined.then(|| WorkgroupMembership {
                group: self,
                token,
                thread: PhantomData,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        None
    }

    /// How many threads the system suggests rendering on in parallel in this workgroup.
    pub fn max_parallel_threads(&self) -> usize {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            // SAFETY: a live workgroup; no attributes.
            let threads =
                unsafe { ffi::os_workgroup_max_parallel_threads(self.raw, std::ptr::null_mut()) };
            usize::try_from(threads).unwrap_or(1).max(1)
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        1
    }
}

impl Clone for AudioWorkgroup {
    fn clone(&self) -> Self {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: a live workgroup.
        unsafe {
            ffi::os_retain(self.raw)
        };
        Self { raw: self.raw }
    }
}

impl Drop for AudioWorkgroup {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: the reference this value holds.
        unsafe {
            ffi::os_release(self.raw)
        };
    }
}

/// A thread's membership of an [`AudioWorkgroup`]; leaving it is dropping this, on the thread
/// that joined.
pub struct WorkgroupMembership<'a> {
    group: &'a AudioWorkgroup,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    token: Box<ffi::JoinToken>,
    /// Not `Send`: the thread that joined leaves.
    thread: PhantomData<*const ()>,
}

impl std::fmt::Debug for WorkgroupMembership<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkgroupMembership")
            .field("group", &self.group)
            .finish_non_exhaustive()
    }
}

impl Drop for WorkgroupMembership<'_> {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: the token of this thread's join.
        unsafe {
            ffi::os_workgroup_leave(self.group.raw, &mut *self.token)
        };
    }
}

/// The host's audio workgroup changed (AU `RenderContextObserver`): `None` when the host has
/// none now.
pub trait PluginAudioWorkgroupExtension: Send + Sync + 'static {
    /// The workgroup to join from now on; the previous one is no longer the device's. Hosts
    /// call it on the render thread, just before a render. `[realtime-safe]`
    fn workgroup_changed(&self, workgroup: Option<AudioWorkgroup>);
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioWorkIntervalCreate(
            name: *const std::ffi::c_char,
            clock: u32,
            attributes: *mut c_void,
        ) -> *mut c_void;
    }

    #[test]
    fn a_thread_joins_and_leaves_the_hosts_workgroup() {
        const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;
        // SAFETY: a static name, the clock the header names, no attributes.
        let raw = unsafe {
            AudioWorkIntervalCreate(
                c"nova test".as_ptr(),
                OS_CLOCK_MACH_ABSOLUTE_TIME,
                std::ptr::null_mut(),
            )
        };
        assert!(!raw.is_null());
        // SAFETY: a live workgroup; the test's own reference is released below.
        let group = unsafe { AudioWorkgroup::retain_raw(raw) }.unwrap();
        // SAFETY: the reference `AudioWorkIntervalCreate` returned.
        unsafe { ffi::os_release(raw) };
        let copy = group.clone();
        assert_eq!(copy, group);
        assert!(group.max_parallel_threads() >= 1);
        std::thread::spawn(move || {
            let membership = copy.join().expect("joined");
            drop(membership);
        })
        .join()
        .unwrap();
        // SAFETY: null is allowed.
        assert!(unsafe { AudioWorkgroup::retain_raw(std::ptr::null_mut()) }.is_none());
    }
}
