//! The socket to the plugin. Messages from it are read on a thread of their own and
//! handed to GTK's main loop; messages to it are written from whichever thread has one
//! (GTK's, or the logger's caller), one at a time.
//!
//! The reading thread never runs far ahead of GTK's ([`Handover`]): a main loop that has
//! stopped leaves the plugin's messages in the socket, where the plugin sees them pile up
//! and ends the helper (`nova_gui_host::helper`), instead of in this process's memory.
//! While it waits for the main loop it still watches for the plugin going away, so a
//! stuck loop can't keep the helper running after its host.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use nova_ipc::{Channel, Frame};
use nova_webview::remote::protocol::{self, FromHelper, HELPER_SOCKET_FD, LogLevel, ToHelper};

/// How long the plugin may take to send `Open` after starting the helper.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long GTK's main loop may take to end after the plugin closed the socket before the
/// process exits anyway. Well inside the plugin's own wait (`EXIT_GRACE`), after which it
/// kills the helper.
const QUIT_GRACE: Duration = Duration::from_millis(200);
/// The most messages, and message bytes, that may wait for GTK's main loop. A single
/// message may exceed the byte limit when nothing else is waiting.
const MAX_WAITING_MESSAGES: usize = 256;
const MAX_WAITING_BYTES: usize = 16 << 20;
/// How often the reading thread, waiting for the main loop to catch up, looks whether the
/// plugin has closed the socket.
const HANG_UP_POLL: Duration = Duration::from_millis(100);

static OUTBOUND: OnceLock<Mutex<Channel>> = OnceLock::new();
static HANDOVER: Handover = Handover::new();

/// What the reading thread has handed to GTK's main loop and the loop hasn't handled.
struct Handover {
    waiting: Mutex<Waiting>,
    handled: Condvar,
}

#[derive(Default, Clone, Copy)]
struct Waiting {
    messages: usize,
    bytes: usize,
}

impl Handover {
    const fn new() -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                messages: 0,
                bytes: 0,
            }),
            handled: Condvar::new(),
        }
    }

    /// Counts a message of `bytes` in, once there is room for it. `false`, with nothing
    /// counted, when `plugin_gone` says so while there is none: the message has nobody
    /// left to matter to.
    fn admit(&self, bytes: usize, plugin_gone: impl Fn() -> bool) -> bool {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        while waiting.messages >= MAX_WAITING_MESSAGES
            || (waiting.messages > 0 && waiting.bytes + bytes > MAX_WAITING_BYTES)
        {
            let (still_waiting, wait) = self
                .handled
                .wait_timeout(waiting, HANG_UP_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            waiting = still_waiting;
            if wait.timed_out() && plugin_gone() {
                return false;
            }
        }
        waiting.messages += 1;
        waiting.bytes += bytes;
        true
    }

    /// Counts a message of `bytes` out.
    fn release(&self, bytes: usize) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.messages -= 1;
        waiting.bytes -= bytes;
        drop(waiting);
        self.handled.notify_one();
    }
}

/// Messages from the plugin, before and after the main loop starts.
pub(crate) struct Inbound {
    channel: Channel,
    archive: Option<OwnedFd>,
}

/// The plugin's socket, or `None` when [`HELPER_SOCKET_FD`] isn't one.
pub(crate) fn connect() -> Option<Inbound> {
    // SAFETY: `stat` is plain integers, for which all-zero bytes are a valid value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fstat` takes any descriptor number (failing cleanly on a closed one) and
    // `stat` is a live, writable struct.
    let is_open = unsafe { libc::fstat(HELPER_SOCKET_FD, &mut stat) } == 0;
    if !is_open || stat.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return None;
    }
    // The socket stays out of the processes this one starts (WebKit's): the plugin takes
    // its closing as the helper's end.
    // SAFETY: F_SETFD takes an open descriptor (checked above) and an int flag set.
    if unsafe { libc::fcntl(HELPER_SOCKET_FD, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return None;
    }
    // SAFETY: the plugin passed its socket at this descriptor, which nothing else owns.
    let stream = unsafe { UnixStream::from_raw_fd(HELPER_SOCKET_FD) };
    let outbound = Channel::from_stream(stream.try_clone().ok()?).ok()?;
    let _ = OUTBOUND.set(Mutex::new(outbound));
    Some(Inbound {
        channel: Channel::from_stream(stream).ok()?,
        archive: None,
    })
}

impl Inbound {
    /// The first message, which should be `Open`; its attached descriptor is kept for
    /// [`Self::archive`].
    pub(crate) fn open(&mut self) -> io::Result<ToHelper> {
        let mut frame = self.channel.recv(Some(OPEN_TIMEOUT))?;
        let message = protocol::decode(&frame)?;
        self.archive = frame.fds.pop();
        Ok(message)
    }

    /// The editor bundle's shared memory, when `Open` carried one.
    pub(crate) fn archive(&mut self) -> Option<OwnedFd> {
        self.archive.take()
    }

    /// Reads the rest on a thread, handing each message to GTK's main loop; the loop ends
    /// when the plugin closes the socket, and the process with it even if the loop is
    /// stuck.
    pub(crate) fn start(mut self) -> io::Result<()> {
        let socket = self.channel.stream().as_raw_fd();
        std::thread::Builder::new()
            .name("nova-helper-inbound".into())
            .spawn(move || {
                loop {
                    let frame = match self.channel.recv(None) {
                        Ok(frame) => frame,
                        Err(error) => {
                            if error.kind() != io::ErrorKind::UnexpectedEof {
                                log::warn!("reading from the plugin failed: {error}");
                            }
                            break;
                        }
                    };
                    match protocol::decode::<ToHelper>(&frame) {
                        Ok(message) => {
                            if !deliver(message, frame, socket) {
                                break;
                            }
                        }
                        Err(error) => log::warn!("unreadable message from the plugin: {error}"),
                    }
                }
                gtk::glib::MainContext::default().invoke(gtk::main_quit);
                // `main` exits the process as soon as the loop ends. A loop that doesn't
                // (GTK's thread is stuck) must not keep the editor's window up.
                std::thread::sleep(QUIT_GRACE);
                std::process::exit(0);
            })
            .map(drop)
    }
}

/// Hands `message` to GTK's main loop. `false` when the plugin closed `socket` while the
/// loop was too far behind to take it.
fn deliver(message: ToHelper, frame: Frame, socket: RawFd) -> bool {
    let bytes = frame.header.len() + frame.payload.len();
    if !HANDOVER.admit(bytes, || hung_up(socket)) {
        return false;
    }
    gtk::glib::MainContext::default().invoke(move || {
        crate::editor::handle(message, frame);
        HANDOVER.release(bytes);
    });
    true
}

/// Whether the other side of `socket` has closed it. What it sent before is still there
/// to read.
fn hung_up(socket: RawFd) -> bool {
    let mut poll = libc::pollfd {
        fd: socket,
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: one live, writable `pollfd`; a zero timeout only looks.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && poll.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0
}

/// Sends `message` to the plugin, with `payload`. A plugin that's gone is not an error
/// here: the inbound thread sees the closed socket and ends the main loop.
pub(crate) fn send(message: &FromHelper, payload: &[u8]) {
    let Some(outbound) = OUTBOUND.get() else {
        return;
    };
    // A sender that panicked mid-message leaves the stream broken either way; dropping
    // every later message would only hide that.
    let mut channel = outbound.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(error) = protocol::send(&mut channel, message, payload, &[])
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        // Not through `log`: its logger sends here.
        eprintln!("nova-webview-helper: sending to the plugin failed: {error}");
    }
}

/// Sends log lines to the plugin's log (info and above), and errors to stderr too.
struct PluginLogger;

impl log::Log for PluginLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            log::Level::Error => LogLevel::Error,
            log::Level::Warn => LogLevel::Warn,
            log::Level::Info => LogLevel::Info,
            log::Level::Debug | log::Level::Trace => LogLevel::Debug,
        };
        let message = record.args().to_string();
        if level == LogLevel::Error {
            eprintln!("nova-webview-helper: {message}");
        }
        send(&FromHelper::Log { level, message }, &[]);
    }

    fn flush(&self) {}
}

pub(crate) fn install_logger() {
    static LOGGER: PluginLogger = PluginLogger;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn the_reading_thread_waits_once_the_main_loop_is_a_full_handover_behind() {
        let handover = Arc::new(Handover::new());
        let admitted = Arc::new(AtomicUsize::new(0));
        let reader = std::thread::spawn({
            let (handover, admitted) = (handover.clone(), admitted.clone());
            move || {
                for _ in 0..MAX_WAITING_MESSAGES + 1 {
                    assert!(handover.admit(1, || false));
                    admitted.fetch_add(1, Ordering::Release);
                }
            }
        });
        while admitted.load(Ordering::Acquire) < MAX_WAITING_MESSAGES {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            admitted.load(Ordering::Acquire),
            MAX_WAITING_MESSAGES,
            "one more waits for the loop"
        );

        handover.release(1);
        reader.join().unwrap();
        assert_eq!(admitted.load(Ordering::Acquire), MAX_WAITING_MESSAGES + 1);
    }

    #[test]
    fn a_message_larger_than_the_byte_limit_is_taken_when_nothing_waits() {
        let handover = Handover::new();
        assert!(handover.admit(MAX_WAITING_BYTES + 1, || false));
        handover.release(MAX_WAITING_BYTES + 1);
        let waiting = *handover.waiting.lock().unwrap();
        assert_eq!((waiting.messages, waiting.bytes), (0, 0));
    }

    #[test]
    fn the_wait_for_a_stuck_main_loop_ends_when_the_plugin_goes() {
        let handover = Handover::new();
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(
                handover.admit(1, || true),
                "room: the plugin isn't asked about"
            );
        }
        assert!(!handover.admit(1, || true));
        let waiting = *handover.waiting.lock().unwrap();
        assert_eq!(
            (waiting.messages, waiting.bytes),
            (MAX_WAITING_MESSAGES, MAX_WAITING_MESSAGES),
            "the refused message isn't counted"
        );
    }

    #[test]
    fn a_closed_socket_is_seen_past_what_it_still_holds() {
        use std::io::Write;

        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"unread").unwrap();
        assert!(!hung_up(ours.as_raw_fd()));
        drop(theirs);
        assert!(hung_up(ours.as_raw_fd()));
    }
}
