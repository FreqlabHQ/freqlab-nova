//! A send to a closed peer, in a test binary of its own: it restores the default `SIGPIPE`
//! action for the whole process, which no other test should run under.

#![cfg(unix)]

use std::io;

use nova_ipc::Channel;

#[test]
fn a_send_to_a_closed_peer_fails_without_a_signal() {
    // Rust programs ignore SIGPIPE; a host may not. With the default action back, a write
    // that raised the signal would end this test process.
    // SAFETY: `signal` with `SIG_DFL` installs no handler code; it only restores the
    // default disposition.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let (mut a, b) = Channel::pair().unwrap();
    drop(b);
    let error = a.send(b"{}", &[0; 64], &[]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}
