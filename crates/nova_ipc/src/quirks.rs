//! Platform behaviours the channel works around, one named entry each: which system, what
//! it does, how the channel answers, where the behaviour is documented, what would let the
//! entry go, and the test that holds it in place.

use std::io;

/// **macOS refuses every socket option once a socket has been shut down in both
/// directions** (all versions; XNU's `sosetoptlock` answers `EINVAL` when the socket can
/// neither send nor receive). A peer that closed its end leaves a Unix socket in that
/// state, so arming a receive timeout (`SO_RCVTIMEO`) fails just when the next read would
/// report the end of the stream. On macOS the channel takes that refusal as "nothing to
/// arm" and lets the read answer; on other systems `EINVAL` here stays an error.
///
/// Source: XNU `bsd/kern/uipc_socket.c`, `sosetoptlock` ("the socket has been shutdown, no
/// more sockopt's"),
/// <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/uipc_socket.c>.
/// Remove: when macOS accepts `SO_RCVTIMEO` on a shut-down socket. Tests:
/// `tests::a_refused_receive_timeout_is_passed_over_only_on_macos`, and
/// `channel::tests::a_receive_times_out_and_a_closed_peer_is_an_end_of_file` for the
/// behaviour.
pub(crate) fn receive_timeout_refused_after_shutdown(error: &io::Error) -> bool {
    cfg!(any(target_os = "macos", target_os = "ios")) && error.raw_os_error() == Some(libc::EINVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_receive_timeout_is_passed_over_only_on_macos() {
        let refused = io::Error::from_raw_os_error(libc::EINVAL);
        assert_eq!(
            receive_timeout_refused_after_shutdown(&refused),
            cfg!(any(target_os = "macos", target_os = "ios"))
        );
        let other = io::Error::from_raw_os_error(libc::EBADF);
        assert!(!receive_timeout_refused_after_shutdown(&other));
    }
}
