//! Platform and driver behaviours the device backends work around, one named entry each.
//!
//! Every entry says which API or driver behaves so, what it does, how the backend answers,
//! where the behaviour is documented or was seen, what would let the entry go, and which
//! test holds it in place. Code that works around a platform goes through an entry here.
//! The entries are built everywhere under test, so their tests run on any machine.

/// **WASAPI stops signalling a stream whose endpoint is gone** (Windows, every version
/// with event-driven streams). An endpoint that is unplugged or reconfigured is reported
/// only as `AUDCLNT_E_DEVICE_INVALIDATED` from the next call on its client, and an
/// event-driven stream makes that call when its event fires, which no longer happens. The
/// audio thread therefore waits with [`WASAPI_EVENT_TIMEOUT_MS`], and a wait that runs out
/// ends the stream as [`WasapiWait::Silent`]: its owner hears
/// [`DeviceEvent::DeviceLost`](crate::DeviceEvent::DeviceLost) or
/// [`DeviceEvent::RestartNeeded`](crate::DeviceEvent::RestartNeeded), depending on
/// whether the system still lists the endpoint.
///
/// Source: Microsoft's exclusive-mode sample waits for its event with the same two
/// seconds and gives up on a timeout
/// (<https://learn.microsoft.com/en-us/windows/win32/coreaudio/exclusive-mode-streams>);
/// the error arrives only through method calls
/// (<https://learn.microsoft.com/en-us/windows/win32/coreaudio/recovering-from-an-invalid-device-error>).
/// Not reproduced on hardware. The timeout is the only notice: the stream doesn't register
/// `IAudioSessionEvents::OnSessionDisconnected`. Test:
/// `quirks::tests::a_wasapi_wait_that_runs_out_is_a_silent_endpoint_not_an_os_failure`.
#[cfg(any(windows, test))]
pub(crate) fn wasapi_wait(result: u32, handles: usize) -> WasapiWait {
    /// winbase.h; `WAIT_OBJECT_0` is 0, so a signalled handle's index is the result.
    const WAIT_TIMEOUT: u32 = 258;
    match result {
        WAIT_TIMEOUT => WasapiWait::Silent,
        index if (index as usize) < handles => WasapiWait::Signalled(index),
        _ => WasapiWait::Failed,
    }
}

/// How long a WASAPI stream waits for its events ([`wasapi_wait`]).
#[cfg(windows)]
pub(crate) const WASAPI_EVENT_TIMEOUT_MS: u32 = 2_000;

/// What `WaitForMultipleObjects` on a WASAPI stream's handles came back with
/// ([`wasapi_wait`]).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WasapiWait {
    /// The handle at this index was signalled.
    Signalled(u32),
    /// Nothing was signalled within the timeout: the endpoint is gone.
    Silent,
    /// The wait itself failed; the thread's last error says why.
    Failed,
}

/// **jack2's `jack_client_close` crashes on a client whose server has gone** (Linux,
/// libjack2). When the server exits under its clients, libjack2 tears down each client's
/// internals itself, and a later `jack_client_close` on that client then crashes. A client
/// that heard the server shut down is therefore left allocated ([`JackEnd::Leak`]), with
/// the notifications its threads could still reach, which costs a small leak per server
/// exit.
///
/// Source: the jack-devel thread "Cleanup of clients in libjack2 causes crash"
/// (<https://jackaudio.org/mailing_list_archive/mail/1366138591.851_0.ltw:2,a/index.html>),
/// and QEMU's JACK backend, which skips the close for the same reason
/// (<https://patchew.org/QEMU/20200819010741.91DAE3A0788@moya.office.hostfission.com/>).
/// Seen when a jack2 server exited under a Nova stream. Goes once libjack2 closes such a
/// client cleanly. Test: `quirks::tests::a_jack_client_without_a_server_is_left_open`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn jack_end(server_gone: bool) -> JackEnd {
    if server_gone {
        JackEnd::Leak
    } else {
        JackEnd::Close
    }
}

/// How a JACK client is ended ([`jack_end`]).
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JackEnd {
    /// `jack_client_close`, which deactivates the client first.
    Close,
    /// Left allocated, with what its threads could reach.
    Leak,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wasapi_wait_that_runs_out_is_a_silent_endpoint_not_an_os_failure() {
        assert_eq!(wasapi_wait(0, 3), WasapiWait::Signalled(0));
        assert_eq!(wasapi_wait(2, 3), WasapiWait::Signalled(2));
        assert_eq!(wasapi_wait(258, 3), WasapiWait::Silent);
        // A handle the stream didn't wait on, an abandoned mutex, `WAIT_FAILED`.
        assert_eq!(wasapi_wait(2, 2), WasapiWait::Failed);
        assert_eq!(wasapi_wait(0x80, 3), WasapiWait::Failed);
        assert_eq!(wasapi_wait(u32::MAX, 3), WasapiWait::Failed);
    }

    #[test]
    fn a_jack_client_without_a_server_is_left_open() {
        assert_eq!(jack_end(true), JackEnd::Leak);
        assert_eq!(jack_end(false), JackEnd::Close);
    }
}
