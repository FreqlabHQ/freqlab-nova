//! An editor in a helper process (Unix): starting the helper, talking to it, and noticing
//! when it ends.
//!
//! On Linux the WebView editor runs in `nova-webview-helper`, a small GTK program that
//! embeds itself in the host's X11 window, so the plugin links no GTK or WebKit and a
//! WebKit crash can't take the host down. Nothing here knows about WebViews: a
//! [`HelperProcess`] is a child process with a socket of framed messages
//! ([`nova_ipc::Channel`]) on file descriptor [`HELPER_SOCKET_FD`].
//!
//! Threads: the host's GUI thread must never wait on the helper, so a reader thread and a
//! writer thread own the socket. Messages arrive on the reader thread
//! ([`HelperEvents::message`]); it answers what needs no GUI thread there and posts the rest
//! to the GUI thread itself. Sends queue to the writer thread and return at once.
//!
//! Lifetime: dropping the [`HelperProcess`] closes the socket, which ends the helper's
//! editor; the helper gets [`EXIT_GRACE`] to exit and is then killed. Both threads are
//! joined before the drop returns, so no thread runs this library's code after a host
//! unloads it. The drop is bounded, so nothing the helper does can hold the host's GUI
//! thread: queued messages get [`EXIT_GRACE`] to go out before the socket is shut down
//! under the writer; threads the shutdown didn't end by [`EXIT_GRACE`] after the helper's
//! own grace are ended by killing the helper, whose end of the socket then closes; a
//! thread still running after that (held up in [`HelperEvents::message`]) is left to end
//! on its own, with the library kept loaded for it. A host that dies closes the socket
//! too, so a helper never outlives its host.
//!
//! A helper that stops reading: what is queued for it is bounded ([`MAX_QUEUED_MESSAGES`],
//! [`MAX_QUEUED_BYTES`]), and a helper that takes nothing for [`STALL_TIMEOUT`], or lets
//! the queue fill, is killed and reported as gone ([`HelperEvents::exited`]) like one that
//! crashed. [`NO_STALL_KILL_ENV`] turns the kill off, for a helper held in a debugger.

mod environment;
mod program;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use environment::{HelperEnvironment, HelperWindowSystem};
use nova_ipc::{Channel, Frame};
use parking_lot::{Condvar, Mutex};
pub use program::HelperProgram;

/// The descriptor the helper finds its end of the socket on.
pub const HELPER_SOCKET_FD: RawFd = 3;

/// How long a closed helper may take to exit before it is killed.
pub const EXIT_GRACE: Duration = Duration::from_millis(500);

/// How long a helper may go without taking a message that is waiting for it before it is
/// taken to be hung, and killed. A healthy helper reads on a thread of its own and takes
/// each message within microseconds.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// The environment variable that, set in the host to anything but `0` or nothing, leaves a
/// helper that stops reading alone: a developer who pauses the helper in a debugger would
/// otherwise have it killed after [`STALL_TIMEOUT`]. What can't be queued for it meanwhile
/// is dropped.
pub const NO_STALL_KILL_ENV: &str = "NOVA_HELPER_NO_STALL_KILL";

/// How long a helper may stall, from [`NO_STALL_KILL_ENV`]'s value: `None` for as long as
/// it likes.
fn stall_limit(no_stall_kill: Option<&std::ffi::OsStr>) -> Option<Duration> {
    let off = no_stall_kill.is_none_or(|value| value.is_empty() || value == "0");
    off.then_some(STALL_TIMEOUT)
}

/// The most messages that may wait for the helper. Past it the helper is taken to be hung.
pub const MAX_QUEUED_MESSAGES: usize = 4096;

/// The most header and payload bytes that may wait for the helper. A single message may
/// exceed it when nothing else is waiting.
pub const MAX_QUEUED_BYTES: usize = 64 << 20;

/// How a helper ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HelperExit {
    /// It exited with this code.
    Code(i32),
    /// A signal ended it (a crash, or `kill`).
    Signal(i32),
}

impl HelperExit {
    /// The dynamic loader's exit code when a library the program needs can't be found or
    /// loaded (glibc's `ld.so` "error while loading shared libraries").
    pub const LIBRARY_MISSING: i32 = 127;

    fn from_status(status: ExitStatus) -> Self {
        match (status.code(), status.signal()) {
            (Some(code), _) => Self::Code(code),
            (None, Some(signal)) => Self::Signal(signal),
            // Neither is only possible for a stopped process, which `wait` doesn't report.
            (None, None) => Self::Code(-1),
        }
    }
}

impl std::fmt::Display for HelperExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(code) => write!(f, "exit code {code}"),
            Self::Signal(signal) => write!(f, "signal {signal}"),
        }
    }
}

/// What a running helper reports, on its reader thread.
pub trait HelperEvents: Send + 'static {
    /// One message from the helper.
    fn message(&mut self, frame: Frame);
    /// The helper is gone (its socket closed, then the process was reaped). Called once,
    /// also when the [`HelperProcess`] was dropped.
    fn exited(&mut self, exit: Option<HelperExit>);
}

/// One message to the helper: a header, a payload and file descriptors to pass along.
struct Outgoing {
    header: Vec<u8>,
    payload: Vec<u8>,
    fds: Vec<OwnedFd>,
    /// The state this message sets, when a newer message for the same state may take its
    /// place ([`HelperSender::send_latest`]).
    state: Option<u32>,
}

impl Outgoing {
    fn bytes(&self) -> usize {
        self.header.len() + self.payload.len()
    }
}

/// What waits for the writer thread.
#[derive(Default)]
struct Outbox {
    queue: VecDeque<Outgoing>,
    bytes: usize,
    /// The writer ends once the queue is empty.
    stopping: bool,
    /// The writer has ended, or the helper is being killed: nothing more is taken.
    closed: bool,
}

/// What a helper's sender and its two threads share.
struct Link {
    outbox: Mutex<Outbox>,
    /// Signalled when the outbox changes.
    changed: Condvar,
    /// Under a lock so a stalled helper can be killed from the thread that noticed, while
    /// the reader thread waits for it to end.
    child: Mutex<Child>,
    /// Whether a helper that stops reading is killed ([`NO_STALL_KILL_ENV`]).
    kills_stalled: bool,
}

impl Outbox {
    /// Takes `message`, or answers how many were waiting when there was no room for it.
    fn offer(&mut self, message: Outgoing) -> Result<(), usize> {
        // Only the newest waiting message is replaced, so nothing changes places.
        if let Some(newest) = self.queue.back_mut()
            && message.state.is_some()
            && newest.state == message.state
        {
            self.bytes = self.bytes - newest.bytes() + message.bytes();
            *newest = message;
            return Ok(());
        }
        let full = self.queue.len() >= MAX_QUEUED_MESSAGES
            || (!self.queue.is_empty() && self.bytes + message.bytes() > MAX_QUEUED_BYTES);
        if full {
            return Err(self.queue.len());
        }
        self.bytes += message.bytes();
        self.queue.push_back(message);
        Ok(())
    }

    /// Refuses further sends and drops what was waiting (with its descriptors).
    fn close(&mut self) {
        self.closed = true;
        self.queue.clear();
        self.bytes = 0;
    }
}

impl Link {
    fn push(&self, message: Outgoing) -> io::Result<()> {
        let mut outbox = self.outbox.lock();
        if outbox.closed || outbox.stopping {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let offered = outbox.offer(message);
        if offered.is_err() && self.kills_stalled {
            outbox.close();
        }
        drop(outbox);
        self.changed.notify_all();
        offered.map_err(|waiting| {
            if !self.kills_stalled {
                // The helper is being debugged: this message is lost, the helper is not.
                return io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "the editor helper's queue is full",
                );
            }
            self.kill_stalled(&format!("left {waiting} messages waiting"));
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the editor helper stopped reading",
            )
        })
    }

    /// The next message to write, waiting for one; `None` once the outbox is closed, or
    /// stopping and empty.
    fn next(&self) -> Option<Outgoing> {
        let mut outbox = self.outbox.lock();
        loop {
            if outbox.closed {
                return None;
            }
            if let Some(message) = outbox.queue.pop_front() {
                outbox.bytes -= message.bytes();
                return Some(message);
            }
            if outbox.stopping {
                return None;
            }
            self.changed.wait(&mut outbox);
        }
    }

    /// Kills a helper that stopped reading; the reader thread then reports it as gone.
    fn kill_stalled(&self, why: &str) {
        log::error!(
            "editor helper {} stopped reading ({why}); ending it",
            self.child.lock().id()
        );
        self.kill();
    }

    /// Kills the helper; the reader thread then reports it as gone.
    fn kill(&self) {
        let mut child = self.child.lock();
        // A helper that has already been reaped is left alone: `kill` signals nothing then.
        if let Err(error) = child.kill() {
            log::warn!("editor helper {}: kill failed: {error}", child.id());
        }
    }
}

/// Sends to a helper from any thread. Sends after the helper is gone fail.
#[derive(Clone)]
pub struct HelperSender {
    link: Arc<Link>,
}

/// Shown by [`HelperSender`]'s and [`HelperProcess`]'s `Debug`: the queue's size and state,
/// without its messages. Takes the outbox lock briefly.
impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let outbox = self.outbox.lock();
        f.debug_struct("Link")
            .field("queued", &outbox.queue.len())
            .field("queued_bytes", &outbox.bytes)
            .field("stopping", &outbox.stopping)
            .field("closed", &outbox.closed)
            .field("kills_stalled", &self.kills_stalled)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for HelperSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperSender")
            .field("link", &self.link)
            .finish()
    }
}

impl HelperSender {
    /// Queues a message; it is written in order by the writer thread. Never waits for the
    /// helper (it takes a lock held only briefly).
    ///
    /// # Errors
    ///
    /// See [`Self::send_latest`].
    pub fn send(&self, header: Vec<u8>, payload: Vec<u8>, fds: Vec<OwnedFd>) -> io::Result<()> {
        self.link.push(Outgoing {
            header,
            payload,
            fds,
            state: None,
        })
    }

    /// Queues a message that sets `state` (a number the caller picks per kind of state: a
    /// size, a visibility) to its latest value. If the newest message still waiting set
    /// the same state, this one takes its place: the helper never needed the older value.
    /// Messages keep their order, and one that isn't the newest is never replaced.
    ///
    /// # Errors
    ///
    /// - [`io::ErrorKind::BrokenPipe`] when the helper is gone or closing, or when the queue
    ///   is full ([`MAX_QUEUED_MESSAGES`], [`MAX_QUEUED_BYTES`]): the helper is then taken
    ///   to be hung and killed.
    /// - [`io::ErrorKind::WouldBlock`] when the queue is full and [`NO_STALL_KILL_ENV`] is
    ///   set: this message is dropped, the helper left alone.
    pub fn send_latest(&self, state: u32, header: Vec<u8>, payload: Vec<u8>) -> io::Result<()> {
        self.link.push(Outgoing {
            header,
            payload,
            fds: Vec::new(),
            state: Some(state),
        })
    }
}

/// A running helper program. See the module docs.
#[derive(Debug)]
pub struct HelperProcess {
    link: Arc<Link>,
    socket: UnixStream,
    pid: u32,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    /// Disconnects when the writer thread has ended.
    writer_ended: mpsc::Receiver<()>,
    /// Disconnects when the reader thread has ended.
    reader_ended: mpsc::Receiver<()>,
}

/// A helper that has started but whose threads haven't taken it over: dropped before
/// then (a thread or a descriptor couldn't be made), the helper is ended and reaped
/// instead of being left running with nobody to close it.
struct Starting(Option<Arc<Link>>);

impl Starting {
    fn started(mut self) {
        self.0 = None;
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        let Some(link) = self.0.take() else {
            return;
        };
        link.outbox.lock().close();
        link.changed.notify_all();
        let mut child = link.child.lock();
        log::warn!(
            "editor helper {}: ending it, its threads couldn't start",
            child.id()
        );
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl HelperProcess {
    /// Starts `program` with `args` in `environment`, its end of the socket on
    /// [`HELPER_SOCKET_FD`], stdin and stdout on `/dev/null` and stderr shared with the
    /// host's (where a helper's crash report goes). `events` hears from it until it ends.
    ///
    /// # Errors
    ///
    /// - None of the program's ways to start worked (the error from the last one tried):
    ///   no such file, an embedded program that couldn't be put in memory or the cache
    ///   folder, or the exec itself failing.
    /// - The socket pair, a copy of it, its write timeout, or a reader or writer thread
    ///   couldn't be made; the started helper is then killed and reaped.
    pub fn spawn(
        program: &HelperProgram,
        args: &[OsString],
        environment: &HelperEnvironment,
        events: impl HelperEvents,
    ) -> io::Result<Self> {
        let stall_limit = stall_limit(std::env::var_os(NO_STALL_KILL_ENV).as_deref());
        if stall_limit.is_none() {
            log::warn!("{NO_STALL_KILL_ENV} is set: a hung editor helper won't be ended");
        }
        Self::spawn_watched(program, args, environment, events, stall_limit)
    }

    /// [`Self::spawn`], with the time a helper may go without reading (`None`: any).
    fn spawn_watched(
        program: &HelperProgram,
        args: &[OsString],
        environment: &HelperEnvironment,
        events: impl HelperEvents,
        stall_limit: Option<Duration>,
    ) -> io::Result<Self> {
        let (ours, theirs) = UnixStream::pair()?;
        let child = start(program, args, environment, &theirs)?;
        drop(theirs);
        let pid = child.id();
        log::debug!("editor helper {pid} started");
        let link = Arc::new(Link {
            outbox: Mutex::default(),
            changed: Condvar::new(),
            child: Mutex::new(child),
            kills_stalled: stall_limit.is_some(),
        });
        let starting = Starting(Some(link.clone()));

        let (writer_alive, writer_ended) = mpsc::channel();
        let writer = {
            let mut channel = Channel::from_stream(ours.try_clone()?)?;
            // The stall watch: a send the helper doesn't take in this long fails.
            channel.stream().set_write_timeout(stall_limit)?;
            let link = link.clone();
            std::thread::Builder::new()
                .name("nova-helper-writer".into())
                .spawn(move || {
                    write_until_stopped(&mut channel, &link);
                    drop(writer_alive);
                })?
        };
        let (reader_alive, reader_ended) = mpsc::channel();
        let reader = {
            let channel = Channel::from_stream(ours.try_clone()?)?;
            let link = link.clone();
            std::thread::Builder::new()
                .name("nova-helper-reader".into())
                .spawn(move || {
                    read_until_closed(channel, &link, events);
                    drop(reader_alive);
                })?
        };
        starting.started();
        Ok(Self {
            link,
            socket: ours,
            pid,
            reader: Some(reader),
            writer: Some(writer),
            writer_ended,
            reader_ended,
        })
    }

    /// A sender for this helper, usable from any thread and after this is dropped (its sends
    /// then fail).
    pub fn sender(&self) -> HelperSender {
        HelperSender {
            link: self.link.clone(),
        }
    }

    /// The helper's process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        // The writer stops after what is queued, so a last message to the helper goes out.
        // A helper that stopped reading leaves the writer blocked in a send once the
        // socket's buffer is full, so the wait for it is bounded; the shutdown then fails
        // that send, and wakes the reader with an end of file even if the helper doesn't
        // close its end.
        self.link.outbox.lock().stopping = true;
        self.link.changed.notify_all();
        if self.writer_ended.recv_timeout(EXIT_GRACE) == Err(mpsc::RecvTimeoutError::Timeout) {
            log::warn!(
                "editor helper {} isn't reading; dropping what was still queued for it",
                self.pid
            );
        }
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        // The reader gives the helper EXIT_GRACE to exit before killing it: the threads
        // have that and as long again. One the shutdown didn't end is waiting on the
        // socket, which the helper's death closes for good.
        if !self.threads_end_within(EXIT_GRACE * 2) {
            log::warn!(
                "editor helper {}: its threads didn't end at the shutdown; killing it",
                self.pid
            );
            self.link.kill();
            if !self.threads_end_within(EXIT_GRACE) {
                // Held up in an event handler: joining would hold the host's GUI thread
                // as long as it is. The thread is left to end on its own, in a library
                // that stays loaded for it.
                nova_format_runtime::keep_library_loaded();
                log::error!(
                    "editor helper {}: a thread is still busy after the helper was killed; leaving it to end",
                    self.pid
                );
                return;
            }
        }
        for (name, thread) in [
            ("writer", self.writer.take()),
            ("reader", self.reader.take()),
        ] {
            if thread.is_some_and(|thread| thread.join().is_err()) {
                log::error!("editor helper {}: its {name} thread panicked", self.pid);
            }
        }
        log::debug!("editor helper {} closed", self.pid);
    }
}

impl HelperProcess {
    /// Whether both threads have ended (or end) within `limit`.
    fn threads_end_within(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        [&self.writer_ended, &self.reader_ended]
            .into_iter()
            .all(|ended| {
                // Nothing is ever sent: the channel disconnects when its thread ends.
                let left = deadline.saturating_duration_since(Instant::now());
                ended.recv_timeout(left) == Err(mpsc::RecvTimeoutError::Disconnected)
            })
    }
}

/// Starts the first of `program`'s executables that starts.
fn start(
    program: &HelperProgram,
    args: &[OsString],
    environment: &HelperEnvironment,
    socket: &UnixStream,
) -> io::Result<Child> {
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no helper program");
    for candidate in program.candidates() {
        let started = candidate.prepare().and_then(|executable| {
            let mut command = Command::new(executable.path());
            command
                .args(args)
                .env_clear()
                .envs(environment.variables())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit());
            let socket_fd = socket.as_raw_fd();
            // SAFETY: the closure runs in the forked child before `exec`, where only
            // async-signal-safe calls are allowed: it makes system calls (`dup2`, `fcntl`,
            // `close_range`, `getrlimit`), allocates nothing, and captures only an integer.
            // `socket_fd` is open in the child, a copy of the parent's descriptor table
            // entry.
            unsafe {
                command.pre_exec(move || {
                    // The socket alone goes across, at the number the helper looks for.
                    let ok = if socket_fd == HELPER_SOCKET_FD {
                        libc::fcntl(socket_fd, libc::F_SETFD, 0) == 0
                    } else {
                        libc::dup2(socket_fd, HELPER_SOCKET_FD) == HELPER_SOCKET_FD
                    };
                    if !ok {
                        return Err(io::Error::last_os_error());
                    }
                    // This library's descriptors are close-on-exec already. The host's and
                    // other plugins' need not be, and the helper must not hold their files,
                    // sockets or devices open.
                    close_on_exec_from(HELPER_SOCKET_FD + 1);
                    Ok(())
                });
            }
            // `spawn` returns once the child has executed the program (or failed to), so the
            // executable may close after it.
            command.spawn().inspect_err(|error| {
                log::warn!(
                    "editor helper: couldn't start {}: {error}",
                    executable.path().display()
                );
            })
        });
        match started {
            Ok(child) => return Ok(child),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// The descriptors past the ones a helper gets that are swept when the kernel can't mark
/// a whole range at once.
const SWEPT_DESCRIPTORS: RawFd = 1 << 16;

/// Marks every open descriptor from `first` up close-on-exec. Only async-signal-safe
/// calls: it runs between `fork` and `exec`.
fn close_on_exec_from(first: RawFd) {
    // Linux 5.11 and newer mark the whole range in one call.
    #[cfg(target_os = "linux")]
    {
        // SAFETY: a system call on integers; it touches no memory of ours, and one the
        // kernel doesn't know fails with ENOSYS or EINVAL.
        let marked = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                first as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if marked == 0 {
            return;
        }
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a live, writable `rlimit`.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0;
    let end = if known {
        RawFd::try_from(limit.rlim_cur).unwrap_or(RawFd::MAX)
    } else {
        SWEPT_DESCRIPTORS
    };
    for fd in first..end.min(first + SWEPT_DESCRIPTORS) {
        // SAFETY: `fcntl` with F_SETFD takes any descriptor number and an int flag set,
        // and fails cleanly on a closed one.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

fn write_until_stopped(channel: &mut Channel, link: &Link) {
    while let Some(message) = link.next() {
        let fds: Vec<RawFd> = message.fds.iter().map(AsRawFd::as_raw_fd).collect();
        let Err(error) = channel.send(&message.header, &message.payload, &fds) else {
            continue;
        };
        if matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            link.kill_stalled("took nothing within the stall timeout");
        } else {
            // The helper is gone; the reader reports how it ended.
            log::debug!("editor helper: write failed: {error}");
        }
        break;
    }
    link.outbox.lock().close();
}

fn read_until_closed(mut channel: Channel, link: &Link, mut events: impl HelperEvents) {
    // A panic in `events` must not skip the reaping below: the helper would be left
    // running, and the editor never told that it has gone.
    nova_format_runtime::guard("editor helper reader", (), || {
        loop {
            match channel.recv(None) {
                Ok(frame) => events.message(frame),
                Err(error) => {
                    if error.kind() != io::ErrorKind::UnexpectedEof {
                        log::debug!("editor helper: read failed: {error}");
                    }
                    break;
                }
            }
        }
    });
    let exit = reap(&link.child);
    log::debug!(
        "editor helper {} ended: {}",
        link.child.lock().id(),
        exit.map_or_else(|| "unknown".to_string(), |exit| exit.to_string())
    );
    events.exited(exit);
}

/// Waits up to [`EXIT_GRACE`] for the helper to exit after its socket closed, then kills it.
fn reap(child: &Mutex<Child>) -> Option<HelperExit> {
    let deadline = Instant::now() + EXIT_GRACE;
    loop {
        // Locked for each look only, so a stalled helper can be killed meanwhile.
        let mut child = child.lock();
        match child.try_wait() {
            Ok(Some(status)) => return Some(HelperExit::from_status(status)),
            Ok(None) if Instant::now() < deadline => {
                drop(child);
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                log::warn!(
                    "editor helper {} didn't exit within {} ms; killing it",
                    child.id(),
                    EXIT_GRACE.as_millis()
                );
                let _ = child.kill();
                return child.wait().ok().map(HelperExit::from_status);
            }
            Err(error) => {
                log::warn!("editor helper {}: wait failed: {error}", child.id());
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
