//! The helper process, with this test binary as the helper: run with
//! `NOVA_TEST_HELPER_ROLE` set, the `helper_role` test plays that role on the socket at
//! [`HELPER_SOCKET_FD`] instead of testing anything.

use std::os::fd::FromRawFd;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;
use crate::quirks::helper_environment::HelperWindowSystem;

const ROLE: &str = "NOVA_TEST_HELPER_ROLE";

/// The helper side. Not a test unless the role is set: then it echoes frames (`echo`),
/// reports its environment and descriptors (`inspect`), or ignores the socket, open or
/// closed, and sleeps (`hang`), after one message (`say-and-hang`).
#[test]
fn helper_role() {
    let Some(role) = std::env::var_os(ROLE) else {
        return;
    };
    // SAFETY: the parent put its socket on this descriptor before `exec`, and nothing else
    // in this process owns it.
    let stream = unsafe { UnixStream::from_raw_fd(HELPER_SOCKET_FD) };
    let mut channel = Channel::from_stream(stream).unwrap();
    match role.to_str().unwrap() {
        "echo" => {
            while let Ok(frame) = channel.recv(None) {
                channel.send(&frame.header, &frame.payload, &[]).unwrap();
            }
        }
        "inspect" => {
            let backend = std::env::var("GDK_BACKEND").unwrap_or_default();
            // Descriptors 4 to 63 should all be closed: only the socket came across.
            let open: Vec<i32> = (4..64)
                // SAFETY: F_GETFD only reads a descriptor's flags and fails cleanly on a
                // closed one.
                .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } != -1)
                .collect();
            let report = format!("{backend} {open:?}");
            channel.send(report.as_bytes(), &[], &[]).unwrap();
            let _ = channel.recv(None);
        }
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(60));
        },
        "say-and-hang" => {
            channel.send(b"{}", &[], &[]).unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        other => panic!("unknown role {other}"),
    }
}

enum Heard {
    Message(Frame),
    Exited(Option<HelperExit>),
}

struct Recorder(mpsc::Sender<Heard>);

impl HelperEvents for Recorder {
    fn message(&mut self, frame: Frame) {
        let _ = self.0.send(Heard::Message(frame));
    }

    fn exited(&mut self, exit: Option<HelperExit>) {
        let _ = self.0.send(Heard::Exited(exit));
    }
}

fn spawn(role: &str, environment: &HelperEnvironment) -> (HelperProcess, mpsc::Receiver<Heard>) {
    spawn_program(
        &HelperProgram::Path(std::env::current_exe().unwrap()),
        role,
        environment,
    )
}

fn spawn_program(
    program: &HelperProgram,
    role: &str,
    environment: &HelperEnvironment,
) -> (HelperProcess, mpsc::Receiver<Heard>) {
    let mut environment = environment.clone();
    environment.set(ROLE, role);
    let (sender, heard) = mpsc::channel();
    let process = HelperProcess::spawn(program, &role_args(), &environment, Recorder(sender));
    (process.unwrap(), heard)
}

fn role_args() -> [OsString; 3] {
    ["helper::tests::helper_role", "--exact", "--test-threads=1"].map(OsString::from)
}

fn next(heard: &mpsc::Receiver<Heard>) -> Heard {
    heard
        .recv_timeout(Duration::from_secs(20))
        .expect("the helper answered")
}

fn x11() -> HelperEnvironment {
    HelperEnvironment::from_host(HelperWindowSystem::X11)
}

#[test]
fn messages_cross_to_the_helper_and_back() {
    let (process, heard) = spawn("echo", &x11());
    process
        .sender()
        .send(b"{\"hello\":1}".to_vec(), vec![1, 2, 3], Vec::new())
        .unwrap();
    let Heard::Message(frame) = next(&heard) else {
        panic!("a message first");
    };
    assert_eq!(frame.header, b"{\"hello\":1}");
    assert_eq!(frame.payload, [1, 2, 3]);
    drop(process);
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Code(0)))
    ));
}

#[test]
fn a_killed_helper_is_reported() {
    let (process, heard) = spawn("echo", &x11());
    // SAFETY: `kill` takes a pid and a signal number; the pid is our own child's, which
    // the reader thread has not reaped yet (it reaps only after the socket closes).
    unsafe { libc::kill(process.pid() as i32, libc::SIGKILL) };
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
    // Sending to a dead helper neither panics nor raises SIGPIPE; whether the send is
    // refused depends on whether the writer thread has noticed yet.
    let _ = process.sender().send(Vec::new(), Vec::new(), Vec::new());
}

#[test]
fn a_helper_that_ignores_the_closed_socket_is_killed() {
    let (process, heard) = spawn("hang", &x11());
    let started = Instant::now();
    drop(process);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= EXIT_GRACE && elapsed < EXIT_GRACE * 4,
        "closing took {elapsed:?}"
    );
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
}

#[test]
fn a_helper_that_stopped_reading_cannot_hold_the_drop() {
    let (process, heard) = spawn("hang", &x11());
    // Far more than a socket buffer holds, so the writer thread blocks in its send.
    for _ in 0..8 {
        process
            .sender()
            .send(Vec::new(), vec![0; 1 << 20], Vec::new())
            .unwrap();
    }
    let started = Instant::now();
    drop(process);
    let elapsed = started.elapsed();
    assert!(elapsed < EXIT_GRACE * 6, "closing took {elapsed:?}");
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
}

/// Events whose message handler waits until the test lets it return.
struct HeldUp {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    heard: mpsc::Sender<Heard>,
}

impl HelperEvents for HeldUp {
    fn message(&mut self, _frame: Frame) {
        let _ = self.entered.send(());
        let _ = self.release.recv();
    }

    fn exited(&mut self, exit: Option<HelperExit>) {
        let _ = self.heard.send(Heard::Exited(exit));
    }
}

#[test]
fn a_reader_held_up_in_a_handler_cannot_hold_the_drop() {
    let (entered_sender, entered) = mpsc::channel();
    let (release, release_receiver) = mpsc::channel();
    let (heard_sender, heard) = mpsc::channel();
    let mut environment = x11();
    environment.set(ROLE, "say-and-hang");
    let process = HelperProcess::spawn(
        &HelperProgram::Path(std::env::current_exe().unwrap()),
        &role_args(),
        &environment,
        HeldUp {
            entered: entered_sender,
            release: release_receiver,
            heard: heard_sender,
        },
    )
    .unwrap();
    entered
        .recv_timeout(Duration::from_secs(20))
        .expect("the helper's message reached the handler");
    let started = Instant::now();
    drop(process);
    let elapsed = started.elapsed();
    // The wait after the shutdown, then the one after the kill: not as long as the handler.
    assert!(
        elapsed >= EXIT_GRACE * 3 && elapsed < EXIT_GRACE * 6,
        "closing took {elapsed:?}"
    );
    // The helper was killed; the reader reports it once the handler returns.
    release.send(()).unwrap();
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
}

#[test]
fn the_helper_gets_its_environment_and_only_its_socket() {
    // The cleaning itself is tested in `quirks::helper_environment`.
    let (process, heard) = spawn("inspect", &x11());
    let Heard::Message(frame) = next(&heard) else {
        panic!("a report first");
    };
    assert_eq!(String::from_utf8(frame.header).unwrap(), "x11 []");
    drop(process);
}

#[test]
fn a_descriptor_the_host_left_inheritable_does_not_reach_the_helper() {
    // What a host or another plugin does: a descriptor without close-on-exec.
    // SAFETY: a copy of our own standard error at the first free number from 40 up; it
    // is closed below.
    let inheritable = unsafe { libc::fcntl(2, libc::F_DUPFD, 40) };
    assert!(
        (4..64).contains(&inheritable),
        "within what `inspect` reports"
    );
    let (process, heard) = spawn("inspect", &x11());
    let Heard::Message(frame) = next(&heard) else {
        panic!("a report first");
    };
    // SAFETY: our own descriptor, not used again.
    unsafe { libc::close(inheritable) };
    assert_eq!(String::from_utf8(frame.header).unwrap(), "x11 []");
    drop(process);
}

fn message(state: Option<u32>, tag: u8) -> Outgoing {
    Outgoing {
        header: vec![tag],
        payload: Vec::new(),
        fds: Vec::new(),
        state,
    }
}

fn tags(outbox: &Outbox) -> Vec<u8> {
    outbox
        .queue
        .iter()
        .map(|message| message.header[0])
        .collect()
}

#[test]
fn a_newer_value_replaces_only_the_newest_waiting_message_for_the_same_state() {
    const SIZE: Option<u32> = Some(1);
    const VISIBLE: Option<u32> = Some(2);
    let mut outbox = Outbox::default();
    outbox.offer(message(SIZE, 1)).unwrap();
    outbox.offer(message(SIZE, 2)).unwrap();
    assert_eq!(tags(&outbox), [2], "the older size was never needed");
    outbox.offer(message(VISIBLE, 3)).unwrap();
    assert_eq!(tags(&outbox), [2, 3], "another state is another message");
    outbox.offer(message(None, 4)).unwrap();
    outbox.offer(message(None, 5)).unwrap();
    outbox.offer(message(SIZE, 6)).unwrap();
    assert_eq!(
        tags(&outbox),
        [2, 3, 4, 5, 6],
        "a size behind other messages stays where it is, and plain messages all stay"
    );
    assert_eq!(outbox.bytes, 5);
}

#[test]
fn the_queue_is_bounded_in_messages_and_bytes() {
    let mut outbox = Outbox::default();
    for _ in 0..MAX_QUEUED_MESSAGES {
        outbox.offer(message(None, 0)).unwrap();
    }
    assert_eq!(outbox.offer(message(None, 0)), Err(MAX_QUEUED_MESSAGES));

    let big = || Outgoing {
        payload: vec![0; MAX_QUEUED_BYTES],
        ..message(None, 0)
    };
    let mut outbox = Outbox::default();
    outbox.offer(big()).unwrap();
    assert_eq!(
        outbox.offer(message(None, 0)).map_err(|_| ()),
        Err(()),
        "one message past the byte limit"
    );
}

#[test]
fn a_helper_that_lets_its_queue_fill_is_killed_and_reported() {
    let (process, heard) = spawn("hang", &x11());
    let sender = process.sender();
    // The writer takes a few before it blocks in a send; the rest wait.
    let refused = (0..2 * (MAX_QUEUED_BYTES >> 20))
        .map(|_| sender.send(Vec::new(), vec![0; 1 << 20], Vec::new()))
        .find_map(Result::err)
        .expect("the queue filled");
    assert_eq!(refused.kind(), io::ErrorKind::BrokenPipe);
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
    assert!(sender.send(Vec::new(), Vec::new(), Vec::new()).is_err());
}

#[test]
fn a_helper_that_takes_nothing_for_the_stall_timeout_is_killed_and_reported() {
    let mut environment = x11();
    environment.set(ROLE, "hang");
    let (recorder, heard) = mpsc::channel();
    let process = HelperProcess::spawn_watched(
        &HelperProgram::Path(std::env::current_exe().unwrap()),
        &role_args(),
        &environment,
        Recorder(recorder),
        Some(Duration::from_millis(200)),
    )
    .unwrap();
    // More than a socket buffer holds, and far less than the queue's limit.
    for _ in 0..8 {
        process
            .sender()
            .send(Vec::new(), vec![0; 1 << 20], Vec::new())
            .unwrap();
    }
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
}

/// Panics on the helper's first message.
struct Faulty(mpsc::Sender<Heard>);

impl HelperEvents for Faulty {
    fn message(&mut self, _frame: Frame) {
        panic!("a fault in the editor's handler");
    }

    fn exited(&mut self, exit: Option<HelperExit>) {
        let _ = self.0.send(Heard::Exited(exit));
    }
}

#[test]
fn a_panic_on_the_reader_thread_still_ends_and_reports_the_helper() {
    let mut environment = x11();
    environment.set(ROLE, "echo");
    let (recorder, heard) = mpsc::channel();
    let process = HelperProcess::spawn(
        &HelperProgram::Path(std::env::current_exe().unwrap()),
        &role_args(),
        &environment,
        Faulty(recorder),
    )
    .unwrap();
    process
        .sender()
        .send(b"x".to_vec(), Vec::new(), Vec::new())
        .unwrap();
    // The helper is still echoing; nobody reads it any more, so it is ended.
    assert!(matches!(
        next(&heard),
        Heard::Exited(Some(HelperExit::Signal(libc::SIGKILL)))
    ));
    drop(process);
}

#[test]
fn the_stall_kill_is_on_unless_the_switch_is_set() {
    let limit = |value: Option<&str>| stall_limit(value.map(std::ffi::OsStr::new));
    assert_eq!(limit(None), Some(STALL_TIMEOUT));
    assert_eq!(limit(Some("")), Some(STALL_TIMEOUT));
    assert_eq!(limit(Some("0")), Some(STALL_TIMEOUT));
    assert_eq!(limit(Some("1")), None);
}

/// A helper paused in a debugger takes nothing for as long as the developer looks at it.
#[test]
fn a_stalled_helper_is_left_alone_when_the_stall_kill_is_off() {
    let mut environment = x11();
    environment.set(ROLE, "hang");
    let (recorder, heard) = mpsc::channel();
    let process = HelperProcess::spawn_watched(
        &HelperProgram::Path(std::env::current_exe().unwrap()),
        &role_args(),
        &environment,
        Recorder(recorder),
        None,
    )
    .unwrap();
    let sender = process.sender();
    // Past the queue's limit a message is dropped, and the helper isn't ended for it.
    let refused = (0..2 * (MAX_QUEUED_BYTES >> 20))
        .map(|_| sender.send(Vec::new(), vec![0; 1 << 20], Vec::new()))
        .find_map(Result::err)
        .expect("the queue filled");
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    assert!(
        heard.recv_timeout(Duration::from_millis(500)).is_err(),
        "the helper is still running"
    );
    // Closing the editor still ends it.
    drop(process);
    assert!(matches!(next(&heard), Heard::Exited(Some(_))));
}

#[test]
fn a_helper_whose_threads_never_started_is_ended_and_reaped() {
    let child = Command::new("sleep").arg("60").spawn().unwrap();
    let link = Arc::new(Link {
        outbox: Mutex::default(),
        changed: Condvar::new(),
        child: Mutex::new(child),
        kills_stalled: true,
    });

    drop(Starting(Some(link.clone())));

    assert!(link.outbox.lock().closed);
    // Reaped already: this neither waits nor finds it running.
    let status = link.child.lock().try_wait().unwrap().expect("reaped");
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

#[cfg(target_os = "linux")]
#[test]
fn an_embedded_helper_runs_from_memory() {
    let bytes: &'static [u8] = std::fs::read(std::env::current_exe().unwrap())
        .unwrap()
        .leak();
    let program = HelperProgram::Embedded {
        name: "nova-helper-test",
        bytes,
    };
    let first = program.candidates()[0].prepare().unwrap();
    assert!(
        first.path().starts_with("/proc/self/fd"),
        "from memory first"
    );
    let (process, heard) = spawn_program(&program, "echo", &x11());
    process
        .sender()
        .send(b"x".to_vec(), Vec::new(), Vec::new())
        .unwrap();
    assert!(matches!(next(&heard), Heard::Message(_)));
}
