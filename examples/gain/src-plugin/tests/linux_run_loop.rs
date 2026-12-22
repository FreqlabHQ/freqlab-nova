//! Linux: the host drives Nova's run loop through CLAP posix-fd-support and timer-support.
//!
//! The test host offers both, like REAPER, Bitwig and clap-wrapper's VST3 (`IRunLoop`) and
//! standalone. Work posted from another thread runs on the host's next main-loop turn; a
//! run-loop timer gets a host timer while it is pending, and only then. Its own test binary:
//! the run loop is process-wide, and the other tests' instances would share it.
#![cfg(target_os = "linux")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nova::plugin::testing::clap_sys::ext::posix_fd_support::CLAP_POSIX_FD_READ;
use novonotes_run_loop::RunLoop;

#[test]
fn the_host_drives_novas_run_loop_through_its_fd_and_a_timer_while_one_is_pending() {
    let mut host = nova::test_host!(nova_gain);

    // plugin.init attached the instance: the wake fd is registered, no timer yet.
    let fds = host.registered_fds();
    assert_eq!(fds.len(), 1);
    assert_ne!(fds[0].1 & CLAP_POSIX_FD_READ, 0);
    assert!(host.registered_timers().is_empty());
    assert!(RunLoop::is_initialized());
    assert!(host.run_main_loop_once().fds.is_empty());

    // A post from another thread (a worker, the audio side's hand-off) wakes the host.
    let ran = Arc::new(AtomicBool::new(false));
    let ran_in_post = ran.clone();
    std::thread::spawn(move || {
        RunLoop::post(move |_| ran_in_post.store(true, Ordering::SeqCst)).unwrap()
    })
    .join()
    .unwrap();
    let calls = host.run_main_loop_once();
    assert_eq!(calls.fds.len(), 1);
    assert!(ran.load(Ordering::SeqCst));

    // A run-loop timer, scheduled on the main thread (this one: the host's).
    let fired = Arc::new(AtomicBool::new(false));
    let fired_in_timer = fired.clone();
    RunLoop::call(move |local| {
        local
            .schedule(Duration::from_millis(25), move |_| {
                fired_in_timer.store(true, Ordering::SeqCst)
            })
            .detach()
    })
    .unwrap();
    host.run_main_loop_once();
    assert_eq!(host.registered_timers(), [Duration::from_millis(10)]);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !fired.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the run-loop timer never fired");
        std::thread::sleep(Duration::from_millis(2));
        host.run_main_loop_once();
    }
    // Nothing pending: the host timer is gone again.
    assert!(host.registered_timers().is_empty());

    drop(host);
    assert!(!RunLoop::is_initialized());
}
