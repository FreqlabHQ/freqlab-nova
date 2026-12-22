//! Ctrl-C while a timed program runs in its own process group. In a test binary of its
//! own: the tests send this process a real SIGINT, one at a time.
#![cfg(unix)]

use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nova_build_ops::process::{CommandError, Run};

/// The SIGINTs passed on to this process.
static PASSED_ON: AtomicUsize = AtomicUsize::new(0);

extern "C" fn count(_signal: libc::c_int) {
    PASSED_ON.fetch_add(1, Ordering::Relaxed);
}

/// `count` as `sigaction` reports it.
fn counting() -> libc::sighandler_t {
    count as extern "C" fn(libc::c_int) as libc::sighandler_t
}

/// Makes SIGINT count instead of ending the tests, and starts the count at zero. The
/// guard keeps the other test from sending its signal meanwhile.
fn count_interrupts() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let guard = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // SAFETY: changes this process's own signal disposition; `count` only adds to an
    // atomic.
    unsafe { libc::signal(libc::SIGINT, counting()) };
    PASSED_ON.store(0, Ordering::Relaxed);
    guard
}

/// What SIGINT does to this process now.
fn sigint_handler() -> libc::sighandler_t {
    // SAFETY: an all-zero `sigaction` is a valid value to be overwritten, and a null new
    // action only asks for the current one.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, std::ptr::null(), &mut current);
        current.sa_sigaction
    }
}

#[test]
fn an_interrupt_stops_the_programs_group_and_is_passed_on() {
    let _one_at_a_time = count_interrupts();

    let pid_file = std::env::temp_dir().join(format!("nova-interrupt-{}", std::process::id()));
    let _ = std::fs::remove_file(&pid_file);
    let script = format!("echo $$ > '{}'; sleep 60 & wait", pid_file.display());
    let mut command = Command::new("sh");
    command.args(["-c", &script]);

    let interrupt = std::thread::spawn({
        let pid_file = pid_file.clone();
        move || {
            // Once the script runs, as the terminal would: to this process only, since
            // the script has left its group.
            while !std::fs::read_to_string(&pid_file).is_ok_and(|text| text.ends_with('\n')) {
                std::thread::sleep(Duration::from_millis(20));
            }
            // SAFETY: signals this process.
            unsafe { libc::kill(libc::getpid(), libc::SIGINT) };
        }
    });
    let started = Instant::now();
    let error = Run::new(&mut command)
        .quiet()
        .output_within(Duration::from_secs(50))
        .unwrap_err();
    interrupt.join().unwrap();

    assert!(
        matches!(&error, CommandError::Io { source, .. } if source.kind() == io::ErrorKind::Interrupted),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "it didn't wait for the timeout"
    );

    // The script led its group, which `sleep` was in too: no process of it is left.
    let group: libc::pid_t = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only asks whether the group has a process.
    while unsafe { libc::killpg(group, 0) } == 0 {
        assert!(Instant::now() < deadline, "the group is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));

    // The watch is over: SIGINT does what it did before the run, and did it once.
    assert_eq!(sigint_handler(), counting());
    assert_eq!(PASSED_ON.load(Ordering::Relaxed), 1);
    std::fs::remove_file(&pid_file).unwrap();
}

#[test]
fn an_interrupt_that_lands_as_the_program_exits_is_passed_on() {
    let _one_at_a_time = count_interrupts();

    // The program interrupts this process and exits at once, inside one sleep of the
    // waiting loop: whichever the loop sees first, the signal must not be lost.
    let mut command = Command::new("sh");
    command.args(["-c", "kill -INT $PPID"]);
    let result = Run::new(&mut command)
        .quiet()
        .output_within(Duration::from_secs(50));

    match result {
        Ok(output) => assert!(output.status.success()),
        Err(CommandError::Io { source, .. }) => {
            assert_eq!(source.kind(), io::ErrorKind::Interrupted);
        }
        Err(error) => panic!("{error}"),
    }
    assert_eq!(sigint_handler(), counting());
    assert_eq!(PASSED_ON.load(Ordering::Relaxed), 1);
}
