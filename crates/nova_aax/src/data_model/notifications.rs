//! The host's notifications to the data model: the transport's recording state, offline
//! bounces and AudioSuite passes, and the track's name.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use super::with_instance;
use crate::string;
use crate::sys::*;

/// `NotificationReceived`.
///
/// # Safety
///
/// The vtable contract (the data model's module docs): `data` is null or `size` bytes of
/// the notification's own type.
pub(super) unsafe extern "system" fn notification_received(
    this: *mut c_void,
    kind: AAX_CTypeID,
    data: *const c_void,
    size: u32,
) -> AAX_Result {
    // SAFETY: the caller's guarantee.
    unsafe {
        with_instance("aax NotificationReceived", this, |instance| {
            match kind {
                // Sent because the describe phase asks to observe the transport.
                AAX_eNotificationEvent_TransportStateChanged => {
                    if let Some(recording) = transport_recording(data, size) {
                        instance.recording.store(recording, Ordering::Relaxed);
                    }
                }
                AAX_eNotificationEvent_EnteringOfflineMode => {
                    instance.update_offline(|offline| offline.set_bounce(true));
                }
                AAX_eNotificationEvent_ExitingOfflineMode => {
                    instance.update_offline(|offline| offline.set_bounce(false));
                }
                crate::quirks::AUDIOSUITE_PROCESSING_STATE => {
                    if let Some(state) = read_i32(data, size) {
                        instance.update_offline(|offline| {
                            if !offline.set_audiosuite_state(state) {
                                log::debug!("aax: unknown AudioSuite processing state {state}");
                            }
                        });
                    }
                }
                AAX_eNotificationEvent_TrackNameChanged => {
                    // This notification's data is the name, as an `AAX_IString`.
                    if let Some(name) = string::read(data.cast()) {
                        instance.set_track_name(name);
                    }
                }
                _ => {}
            }
            AAX_SUCCESS
        })
    }
}

/// Whether the host is recording, from a transport notification's payload; `None` for a
/// payload too short to say.
///
/// # Safety
///
/// `data` is null or readable for `size` bytes.
unsafe fn transport_recording(data: *const c_void, size: u32) -> Option<bool> {
    if data.is_null() || (size as usize) < size_of::<AAX_TransportStateInfo_V1>() {
        return None;
    }
    // SAFETY: not null and long enough (checked above); the host's alignment is not
    // relied on.
    let info = unsafe { data.cast::<AAX_TransportStateInfo_V1>().read_unaligned() };
    Some(info.mIsRecording != 0)
}

/// An `int32_t` payload; `None` for one too short.
///
/// # Safety
///
/// `data` is null or readable for `size` bytes.
unsafe fn read_i32(data: *const c_void, size: u32) -> Option<i32> {
    if data.is_null() || (size as usize) < size_of::<i32>() {
        return None;
    }
    // SAFETY: not null and long enough (checked above).
    Some(unsafe { data.cast::<i32>().read_unaligned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_notification_says_whether_the_host_records() {
        let mut info = AAX_TransportStateInfo_V1 {
            mIsRecording: 1,
            ..Default::default()
        };
        let data = (&raw const info).cast::<c_void>();
        let size = size_of::<AAX_TransportStateInfo_V1>() as u32;
        // SAFETY: `data` is the live struct above, `size` bytes long, or null.
        unsafe {
            assert_eq!(transport_recording(data, size), Some(true));
            assert_eq!(transport_recording(data, size - 1), None, "cut short");
            assert_eq!(transport_recording(std::ptr::null(), size), None);
            info.mIsRecording = 0;
            assert_eq!(
                transport_recording((&raw const info).cast(), size),
                Some(false)
            );
        }
    }

    #[test]
    fn an_int_payload_is_read_only_when_whole() {
        let value: i32 = 3;
        let data = (&raw const value).cast::<c_void>();
        // SAFETY: `data` is the live value above, four bytes long, or null.
        unsafe {
            assert_eq!(read_i32(data, 4), Some(3));
            assert_eq!(read_i32(data, 2), None);
            assert_eq!(read_i32(std::ptr::null(), 4), None);
        }
    }
}
