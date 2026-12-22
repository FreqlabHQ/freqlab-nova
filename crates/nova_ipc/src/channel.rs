//! Framed messages over a Unix socket, with file descriptors.

use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::quirks;

/// The largest header or payload a [`Channel`] accepts: plugin states are the big ones.
pub const MAX_MESSAGE: usize = 256 << 20;
/// File descriptors one message may carry, however its bytes arrive.
const MAX_FDS: usize = 4;
/// How much a receive buffer grows ahead of the bytes that have arrived. A length prefix
/// is only a claim: a peer that sends eight bytes can't make this side allocate
/// [`MAX_MESSAGE`].
const GROWTH_STEP: usize = 1 << 20;

/// One received message: its header (JSON, for the protocols here), a binary payload, and
/// any file descriptors sent with it. The descriptors are close-on-exec.
#[derive(Debug, Default)]
pub struct Frame {
    /// The header bytes, at most [`MAX_MESSAGE`].
    pub header: Vec<u8>,
    /// The payload bytes, at most [`MAX_MESSAGE`].
    pub payload: Vec<u8>,
    /// The descriptors that came with the message, owned by the receiver now.
    pub fds: Vec<OwnedFd>,
}

/// A stream of framed messages over a Unix socket: `[header length u32][payload length
/// u32][header][payload]`, little-endian, with file descriptors riding on the length
/// prefix (`SCM_RIGHTS`).
///
/// A send or receive that fails after part of a message has crossed leaves the stream out
/// of step, so the channel is then broken for good: every later call fails with
/// [`io::ErrorKind::BrokenPipe`]. A receive that times out or reaches the end of the stream
/// before a message's first byte leaves the channel usable.
#[derive(Debug)]
pub struct Channel {
    stream: UnixStream,
    broken: bool,
}

impl Channel {
    /// Two channels connected to each other, for a parent and the child it hands one to.
    ///
    /// # Errors
    ///
    /// The OS error when the socket pair can't be created or configured.
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = UnixStream::pair()?;
        Ok((Self::from_stream(a)?, Self::from_stream(b)?))
    }

    /// A channel over a connected stream. On macOS the socket is set not to raise `SIGPIPE`
    /// when the peer is gone (a send answers `BrokenPipe` instead).
    ///
    /// # Errors
    ///
    /// The OS error when the socket option can't be set (macOS only; never elsewhere).
    pub fn from_stream(stream: UnixStream) -> io::Result<Self> {
        no_sigpipe(&stream)?;
        Ok(Self {
            stream,
            broken: false,
        })
    }

    /// The underlying socket, for polling it or shutting it down; reading or writing it
    /// directly would put the channel out of step.
    pub fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// Sends one message, with `fds` riding on its first byte; the descriptors stay owned
    /// by the caller (the peer receives duplicates). Blocks until every byte is written.
    ///
    /// # Errors
    ///
    /// - `BrokenPipe` when an earlier message failed part-way.
    /// - `InvalidInput` when `header` or `payload` is over [`MAX_MESSAGE`] or there are
    ///   more than four descriptors; nothing is sent.
    /// - The OS error when a write fails (`BrokenPipe` when the peer is gone). If part of
    ///   the message had been written, the channel is broken from then on.
    pub fn send(&mut self, header: &[u8], payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
        self.check_usable()?;
        if header.len() > MAX_MESSAGE || payload.len() > MAX_MESSAGE || fds.len() > MAX_FDS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message too large",
            ));
        }
        let mut prefix = [0_u8; 8];
        prefix[..4].copy_from_slice(&(header.len() as u32).to_le_bytes());
        prefix[4..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        let mut started = false;
        let sent = send_with_fds(&self.stream, &prefix, fds, &mut started)
            .and_then(|()| send_with_fds(&self.stream, header, &[], &mut started))
            .and_then(|()| send_with_fds(&self.stream, payload, &[], &mut started));
        if sent.is_err() && started {
            self.broken = true;
        }
        sent
    }

    /// The next message. `timeout` bounds the whole receive, from the wait for its first
    /// byte to its last.
    ///
    /// # Errors
    ///
    /// - `BrokenPipe` when an earlier message failed part-way.
    /// - `WouldBlock` or `TimedOut` when no message started before `timeout`.
    /// - `UnexpectedEof` when the peer closed its end.
    /// - `InvalidData` when the prefix claims more than [`MAX_MESSAGE`] or more than four
    ///   descriptors came.
    /// - Any other OS error from the socket.
    ///
    /// Any error after the message's first byte arrived breaks the channel for good.
    pub fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Frame> {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        self.recv_until(deadline, None)
    }

    /// The next message, if one starts within `wait`; a message that has started then has
    /// `rest` to arrive whole. For a loop that looks for a message between other work: a
    /// short `wait` must not cut a message whose sender was slow between its parts, since
    /// that would break the channel.
    ///
    /// # Errors
    ///
    /// As for [`recv`](Self::recv), with `wait` in place of its timeout and `rest`
    /// bounding the rest of a message once it started.
    pub fn recv_if_started_within(&mut self, wait: Duration, rest: Duration) -> io::Result<Frame> {
        self.recv_until(Some(Instant::now() + wait), Some(rest))
    }

    fn recv_until(
        &mut self,
        deadline: Option<Instant>,
        rest: Option<Duration>,
    ) -> io::Result<Frame> {
        self.check_usable()?;
        let mut started = false;
        let received = self.recv_by(deadline, rest, &mut started);
        if received.is_err() && started {
            self.broken = true;
        }
        received
    }

    fn recv_by(
        &mut self,
        deadline: Option<Instant>,
        rest: Option<Duration>,
        started: &mut bool,
    ) -> io::Result<Frame> {
        let mut prefix = [0_u8; 8];
        let (fds, deadline) = self.recv_prefix(&mut prefix, deadline, rest, started)?;
        let [h0, h1, h2, h3, p0, p1, p2, p3] = prefix;
        let header_len = u32::from_le_bytes([h0, h1, h2, h3]) as usize;
        let payload_len = u32::from_le_bytes([p0, p1, p2, p3]) as usize;
        if header_len > MAX_MESSAGE || payload_len > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
        let mut frame = Frame {
            fds,
            ..Frame::default()
        };
        self.recv_body(header_len, deadline, &mut frame.header)?;
        self.recv_body(payload_len, deadline, &mut frame.payload)?;
        Ok(frame)
    }

    fn check_usable(&self) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "an earlier message failed part-way; the channel is out of step",
            ));
        }
        Ok(())
    }

    /// Sets the socket's receive timeout to what is left until `deadline`.
    fn arm(&self, deadline: Option<Instant>) -> io::Result<()> {
        let left = match deadline {
            None => None,
            Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                Some(left) if !left.is_zero() => Some(left.max(Duration::from_micros(1))),
                _ => return Err(io::ErrorKind::TimedOut.into()),
            },
        };
        match self.stream.set_read_timeout(left) {
            // The read that follows reports the end of the stream.
            Err(error) if quirks::receive_timeout_refused_after_shutdown(&error) => Ok(()),
            armed => armed,
        }
    }

    /// Fills `prefix`, collecting the descriptors that ride on it. Returns them with the
    /// deadline for the rest of the message: `deadline`, or with `rest`, that long after
    /// the first bytes came.
    fn recv_prefix(
        &mut self,
        prefix: &mut [u8; 8],
        mut deadline: Option<Instant>,
        rest: Option<Duration>,
        started: &mut bool,
    ) -> io::Result<(Vec<OwnedFd>, Option<Instant>)> {
        let mut fds = Vec::new();
        let mut received = 0;
        while received < prefix.len() {
            self.arm(deadline)?;
            let mut taken = false;
            let step = recv_with_fds(&self.stream, &mut prefix[received..], &mut fds, &mut taken);
            if taken {
                if let (false, Some(rest)) = (*started, rest) {
                    deadline = Some(Instant::now() + rest);
                }
                *started = true;
            }
            received += step?;
            // Each receive takes at most `MAX_FDS`; a peer that sends the prefix a byte
            // at a time could attach that many to every byte.
            if fds.len() > MAX_FDS {
                return Err(too_many_fds());
            }
        }
        Ok((fds, deadline))
    }

    /// Reads `len` bytes into the empty `body`, growing it as they arrive.
    fn recv_body(
        &mut self,
        len: usize,
        deadline: Option<Instant>,
        body: &mut Vec<u8>,
    ) -> io::Result<()> {
        let mut filled = 0;
        while filled < len {
            if filled == body.len() {
                body.resize(len.min(filled + GROWTH_STEP), 0);
            }
            self.arm(deadline)?;
            match self.stream.read(&mut body[filled..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// `sendmsg` flags: no `SIGPIPE` for a peer that's gone (see the crate docs).
#[cfg(target_os = "linux")]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: libc::c_int = 0;

/// `recvmsg` flags: received descriptors are close-on-exec from the moment they exist, so
/// a program this process starts meanwhile can't inherit them.
#[cfg(target_os = "linux")]
const RECV_FLAGS: libc::c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(target_os = "linux"))]
const RECV_FLAGS: libc::c_int = 0;

/// Linux needs nothing here (`SEND_FLAGS`); macOS has no `MSG_NOSIGNAL`, so the socket
/// itself is told not to raise `SIGPIPE`.
fn no_sigpipe(stream: &UnixStream) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let on: libc::c_int = 1;
        // SAFETY: `stream` is an open socket, and the option value points at `on`, a live
        // int of the size passed.
        let result = unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    let _ = stream;
    Ok(())
}

/// Marks a descriptor close-on-exec where `recvmsg` can't (no `MSG_CMSG_CLOEXEC` outside
/// Linux). Another thread's `exec` between the two calls can still inherit it; the
/// platform offers nothing atomic.
#[cfg(not(target_os = "linux"))]
fn close_on_exec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: `fd` is an open descriptor for the call; F_SETFD takes an int flag set.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn too_many_fds() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "more file descriptors than a message may carry",
    )
}

/// The control buffer for [`MAX_FDS`] descriptors, aligned as `cmsghdr` needs.
#[repr(C)]
union ControlBuffer {
    _align: libc::cmsghdr,
    bytes: [u8; CONTROL_SPACE],
}

/// `CMSG_SPACE(MAX_FDS * size_of::<RawFd>())` on the platforms here: the header and the
/// data, each rounded up to the header's alignment, with room to spare.
const CONTROL_SPACE: usize = 64;

impl ControlBuffer {
    fn new() -> Self {
        Self {
            bytes: [0; CONTROL_SPACE],
        }
    }

    fn as_mut_ptr(&mut self) -> *mut libc::c_void {
        (self as *mut Self).cast()
    }
}

/// The control length for `count` descriptors.
fn control_len(count: usize) -> usize {
    // SAFETY: `CMSG_SPACE` is arithmetic on its argument; it touches no memory.
    let space = unsafe { libc::CMSG_SPACE((count * size_of::<RawFd>()) as u32) } as usize;
    assert!(
        space <= CONTROL_SPACE,
        "the control buffer holds MAX_FDS descriptors"
    );
    space
}

/// Sends all of `bytes`, with `fds` on the first byte. `started` is set once any byte has
/// gone out.
fn send_with_fds(
    stream: &UnixStream,
    bytes: &[u8],
    fds: &[RawFd],
    started: &mut bool,
) -> io::Result<()> {
    let mut control = ControlBuffer::new();
    // SAFETY: `msghdr` is integers and pointers, for which all-zero bytes are valid (null
    // name and control, no iovecs).
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    if !fds.is_empty() {
        message.msg_control = control.as_mut_ptr();
        message.msg_controllen = control_len(fds.len()) as _;
        // SAFETY: `msg_control` points at `control`, zeroed, aligned for `cmsghdr` and at
        // least `msg_controllen` bytes (`control_len` asserts it), so `CMSG_FIRSTHDR`
        // returns a header inside it with room for `fds.len()` descriptors after it; the
        // data is written unaligned-safe by a byte copy.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of_val(fds) as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(header),
                size_of_val(fds),
            );
        }
    }
    let mut sent = 0;
    while sent < bytes.len() {
        let mut iov = libc::iovec {
            iov_base: bytes[sent..].as_ptr() as *mut libc::c_void,
            iov_len: bytes.len() - sent,
        };
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        // SAFETY: `stream` is an open socket; `message` points at `iov` (which covers the
        // unsent part of `bytes`) and at `control` or null, all alive across the call.
        // `sendmsg` only reads through them.
        let result = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, SEND_FLAGS) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result > 0 {
            *started = true;
        }
        sent += result as usize;
        // The descriptors went with the first byte.
        message.msg_control = std::ptr::null_mut();
        message.msg_controllen = 0;
    }
    Ok(())
}

/// One `recvmsg` into `bytes`: how many bytes came, with any descriptors appended to
/// `fds`. The end of the stream is `UnexpectedEof`. `taken` is set once bytes have left
/// the stream, which an error after that point doesn't undo.
fn recv_with_fds(
    stream: &UnixStream,
    bytes: &mut [u8],
    fds: &mut Vec<OwnedFd>,
    taken: &mut bool,
) -> io::Result<usize> {
    let mut control = ControlBuffer::new();
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let received = loop {
        // SAFETY: as in `send_with_fds`: all-zero bytes are a valid `msghdr`.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr();
        message.msg_controllen = control_len(MAX_FDS) as _;
        // SAFETY: `stream` is an open socket; `message` points at `iov` (the writable
        // `bytes`) and at `control`, at least `msg_controllen` writable bytes, all alive
        // across the call.
        let result = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, RECV_FLAGS) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        *taken = result > 0;
        // SAFETY: the kernel filled `control` up to the `msg_controllen` it wrote back, so
        // `CMSG_FIRSTHDR`/`CMSG_NXTHDR` yield only whole headers inside it, and an
        // `SCM_RIGHTS` header is followed by `cmsg_len - CMSG_LEN(0)` bytes of new
        // descriptors that this process now owns and nothing else has wrapped. They are
        // read unaligned.
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                {
                    let data = libc::CMSG_DATA(header).cast::<RawFd>();
                    let data_len =
                        ((*header).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                    for index in 0..data_len / size_of::<RawFd>() {
                        fds.push(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
                    }
                }
                header = libc::CMSG_NXTHDR(&message, header);
            }
        }
        if message.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(too_many_fds());
        }
        break result as usize;
    };
    #[cfg(not(target_os = "linux"))]
    for fd in fds.iter() {
        close_on_exec(fd)?;
    }
    if received == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::SharedMemory;

    #[test]
    fn messages_and_descriptors_cross_a_channel() {
        let (mut a, mut b) = Channel::pair().unwrap();
        let memory = SharedMemory::create(4096).unwrap();
        // SAFETY: the mapping is 4096 writable bytes that only this test touches.
        unsafe { *memory.as_ptr() = 42 };
        a.send(b"{\"x\":1}", &[1, 2, 3], &[memory.fd()]).unwrap();
        let frame = b.recv(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(frame.header, b"{\"x\":1}");
        assert_eq!(frame.payload, [1, 2, 3]);
        let mut fds = frame.fds;
        let fd = fds.remove(0);
        let again = fd.try_clone().unwrap();
        let other = SharedMemory::from_fd(fd, 4096).unwrap();
        // SAFETY: both mappings are 4096 bytes of the same region, used by this test only.
        unsafe {
            assert_eq!(*other.as_ptr(), 42, "the same memory");
            *other.as_ptr().add(1) = 7;
            assert_eq!(*memory.as_ptr().add(1), 7);
        }
        assert!(SharedMemory::from_fd(again, 1 << 20).is_err());
    }

    #[test]
    fn received_descriptors_are_close_on_exec() {
        let (mut a, mut b) = Channel::pair().unwrap();
        let memory = SharedMemory::create(64).unwrap();
        a.send(b"", &[], &[memory.fd(), memory.fd()]).unwrap();
        let frame = b.recv(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(frame.fds.len(), 2);
        for fd in &frame.fds {
            // SAFETY: `fd` is an open descriptor; F_GETFD only reads its flags.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }
    }

    #[test]
    fn a_receive_times_out_and_a_closed_peer_is_an_end_of_file() {
        let (a, mut b) = Channel::pair().unwrap();
        let error = b.recv(Some(Duration::from_millis(20))).unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        drop(a);
        assert_eq!(
            b.recv(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_timeout_before_a_message_starts_leaves_the_channel_usable() {
        let (mut a, mut b) = Channel::pair().unwrap();
        assert!(b.recv(Some(Duration::from_millis(10))).is_err());
        a.send(b"late", &[], &[]).unwrap();
        let frame = b.recv(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(frame.header, b"late");
    }

    #[test]
    fn a_short_wait_for_a_message_does_not_cut_one_that_has_started() {
        let (mut receiver, sender) = Channel::pair().unwrap();
        let wait = Duration::from_millis(10);
        let rest = Duration::from_secs(5);
        let nothing = receiver.recv_if_started_within(wait, rest).unwrap_err();
        assert!(matches!(
            nothing.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        // A sender held up between the parts of a message, for longer than the wait.
        let slow = std::thread::spawn(move || {
            let mut prefix = [0_u8; 8];
            prefix[..4].copy_from_slice(&2_u32.to_le_bytes());
            prefix[4..].copy_from_slice(&3_u32.to_le_bytes());
            (&sender.stream).write_all(&prefix).unwrap();
            std::thread::sleep(Duration::from_millis(60));
            (&sender.stream).write_all(b"hi").unwrap();
            std::thread::sleep(Duration::from_millis(60));
            (&sender.stream).write_all(b"abc").unwrap();
            sender
        });
        let frame = loop {
            match receiver.recv_if_started_within(wait, rest) {
                Ok(frame) => break frame,
                Err(error) => assert!(
                    matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ),
                    "the channel stays usable: {error}"
                ),
            }
        };
        assert_eq!(
            (&frame.header[..], &frame.payload[..]),
            (&b"hi"[..], &b"abc"[..])
        );
        // A message that never finishes still fails, and breaks the channel as before.
        let sender = slow.join().unwrap();
        (&sender.stream).write_all(&[9, 0, 0, 0]).unwrap();
        let cut = receiver
            .recv_if_started_within(wait, Duration::from_millis(30))
            .unwrap_err();
        assert!(matches!(
            cut.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        assert_eq!(
            receiver.recv(Some(wait)).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn the_time_limit_covers_the_whole_message_not_each_read() {
        let (a, mut b) = Channel::pair().unwrap();
        // A peer that trickles a 64-byte header, one byte every 20 ms: each read arrives
        // well inside the limit, the message as a whole does not.
        let give_up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let trickle = std::thread::spawn({
            let give_up = give_up.clone();
            move || {
                let mut stream = a.stream();
                let mut prefix = [0_u8; 8];
                prefix[..4].copy_from_slice(&64_u32.to_le_bytes());
                stream.write_all(&prefix).unwrap();
                for _ in 0..64 {
                    std::thread::sleep(Duration::from_millis(20));
                    if give_up.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    stream.write_all(b" ").unwrap();
                }
            }
        });
        let started = Instant::now();
        let error = b.recv(Some(Duration::from_millis(150))).unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        assert!(started.elapsed() < Duration::from_millis(600));
        // `b` stays open until the peer has stopped: these are plain writes, and another
        // test here restores the default `SIGPIPE` action for the whole process.
        give_up.store(true, std::sync::atomic::Ordering::Relaxed);
        trickle.join().unwrap();
    }

    #[test]
    fn a_failure_part_way_through_a_message_breaks_the_channel_for_good() {
        let (a, mut b) = Channel::pair().unwrap();
        // Half a prefix, then nothing: the receive times out inside a message.
        a.stream().write_all(&[4, 0, 0]).unwrap();
        assert!(b.recv(Some(Duration::from_millis(20))).is_err());
        // The rest arriving later must not be read as the start of a message.
        a.stream().write_all(b"\0\0\0\0\0abcd").unwrap();
        let error = b.recv(Some(Duration::from_millis(20))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        let error = b.send(b"", &[], &[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_length_over_the_limit_is_refused_and_breaks_the_channel() {
        let (a, mut b) = Channel::pair().unwrap();
        let mut prefix = [0_u8; 8];
        prefix[..4].copy_from_slice(&(MAX_MESSAGE as u32 + 1).to_le_bytes());
        a.stream().write_all(&prefix).unwrap();
        let error = b.recv(Some(Duration::from_secs(1))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            b.recv(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn descriptors_spread_over_a_trickled_prefix_count_as_one_message() {
        let (a, mut b) = Channel::pair().unwrap();
        let memory = SharedMemory::create(64).unwrap();
        let three = [memory.fd(); 3];
        // Two sends of one prefix byte each, three descriptors on both: six in all.
        for _ in 0..2 {
            send_with_fds(a.stream(), &[0], &three, &mut false).unwrap();
        }
        let error = b.recv(Some(Duration::from_secs(1))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            b.recv(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe,
            "the channel is out of step and stays refused"
        );
    }

    /// Sends `byte` with `count` descriptors of `fd`, more than [`send_with_fds`] allows.
    fn send_byte_with_fds(stream: &UnixStream, byte: u8, fd: RawFd, count: usize) {
        let fds = vec![fd; count];
        let data_len = size_of_val(fds.as_slice());
        // SAFETY: CMSG_SPACE only computes a size.
        let space = unsafe { libc::CMSG_SPACE(data_len as u32) } as usize;
        // u64s, so the buffer is aligned for `cmsghdr`.
        let mut control = vec![0_u64; space.div_ceil(size_of::<u64>())];
        let mut iov = libc::iovec {
            iov_base: (&raw const byte) as *mut libc::c_void,
            iov_len: 1,
        };
        // SAFETY: all-zero bytes are a valid `msghdr`.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = space as _;
        // SAFETY: `control` is zeroed, aligned and `space` bytes long, which holds one
        // header and `count` descriptors; `message` points at it and at `iov`, both alive
        // across the call.
        let sent = unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(data_len as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr().cast::<u8>(),
                libc::CMSG_DATA(header),
                data_len,
            );
            libc::sendmsg(stream.as_raw_fd(), &message, SEND_FLAGS)
        };
        assert_eq!(sent, 1, "{}", io::Error::last_os_error());
    }

    #[test]
    fn too_many_descriptors_on_a_messages_first_byte_break_the_channel() {
        let (a, mut b) = Channel::pair().unwrap();
        let memory = SharedMemory::create(64).unwrap();
        send_byte_with_fds(a.stream(), 0, memory.fd(), MAX_FDS + 1);
        let error = b.recv(Some(Duration::from_secs(1))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        // That byte was taken off the stream: what follows is not a message's start.
        a.stream().write_all(&[0; 7]).unwrap();
        assert_eq!(
            b.recv(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn a_claimed_length_allocates_only_as_bytes_arrive() {
        let (a, mut b) = Channel::pair().unwrap();
        // The largest length a prefix may claim, sixteen bytes of it, and the peer is gone.
        a.stream().write_all(&[0; 16]).unwrap();
        drop(a);
        let mut body = Vec::new();
        let error = b.recv_body(MAX_MESSAGE, None, &mut body).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(body.capacity() <= 2 * GROWTH_STEP, "{}", body.capacity());
    }

    #[test]
    fn a_message_larger_than_one_growth_step_arrives_whole() {
        let (mut a, mut b) = Channel::pair().unwrap();
        let payload: Vec<u8> = (0..3 * GROWTH_STEP + 17).map(|i| i as u8).collect();
        let expected = payload.clone();
        let sender = std::thread::spawn(move || a.send(b"big", &payload, &[]).unwrap());
        let frame = b.recv(Some(Duration::from_secs(10))).unwrap();
        sender.join().unwrap();
        assert_eq!(frame.header, b"big");
        assert!(frame.payload == expected);
    }

    #[test]
    fn a_send_to_a_closed_peer_fails_without_a_signal() {
        // Rust programs ignore SIGPIPE; a host may not. With the default action back, a
        // write that raised the signal would end this test process.
        // SAFETY: `signal` with `SIG_DFL` installs no handler code; it only restores the
        // default disposition, which the other tests here never depend on.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let (mut a, b) = Channel::pair().unwrap();
        drop(b);
        let error = a.send(b"{}", &[0; 64], &[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
