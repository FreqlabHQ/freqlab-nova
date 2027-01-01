//! Framed messages over two named pipes, with handles (Windows).
//!
//! The host makes two single-instance pipes with random names, one for each direction,
//! readable and writable by their owner only, and hands the names to the helper it starts
//! ([`Listener`]). The helper opens them ([`Channel::connect`]), and the host accepts only
//! the process it started ([`Listener::accept`]). A thread per channel reads whole
//! messages, so a receive can wait with a time limit; the host writes with one too, so a
//! helper that stopped reading can't hold the host's thread.
//!
//! Handles are duplicated into the receiver's process by the sender, which needs a handle
//! to that process: the host has the helper's and sends handles; the helper sends none,
//! and a channel that wasn't told it may take handles refuses a message that brings any.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, WaitForSingleObject};

/// The largest header or payload a [`Channel`] accepts: plugin states are the big ones.
pub const MAX_MESSAGE: usize = 256 << 20;
/// Handles one message may carry.
const MAX_HANDLES: usize = 4;
/// How much a receive buffer grows ahead of the bytes that have arrived.
const GROWTH_STEP: usize = 1 << 20;
/// The pipes' buffers: a block of audio's requests fit without waiting for the reader.
const PIPE_BUFFER: u32 = 1 << 20;
/// The pipes' security: full access for their owner only (the user the host runs as).
const OWNER_ONLY: &str = "D:P(A;;GA;;;OW)";

/// One received message: its header (JSON, for the protocols here), a binary payload, and
/// any handles sent with it, already in this process and owned by the receiver.
#[derive(Debug, Default)]
pub struct Frame {
    /// The header bytes, at most [`MAX_MESSAGE`].
    pub header: Vec<u8>,
    /// The payload bytes, at most [`MAX_MESSAGE`].
    pub payload: Vec<u8>,
    /// The handles that came with the message.
    pub handles: Vec<OwnedHandle>,
}

/// A stream of framed messages over two pipes: `[header length u32][payload length
/// u32][handle count u32][handles u64…][header][payload]`, little-endian.
///
/// A send that fails after part of a message was written, or a read that fails part-way,
/// leaves the stream out of step, so the channel is then broken for good: every later call
/// fails with [`io::ErrorKind::BrokenPipe`].
#[derive(Debug)]
pub struct Channel {
    write: OwnedHandle,
    /// The host's pipes are opened overlapped, so a write can wait with a time limit
    /// ([`set_write_timeout`](Channel::set_write_timeout)); the helper's block until done.
    overlapped: bool,
    write_timeout: Option<Duration>,
    frames: mpsc::Receiver<io::Result<Frame>>,
    /// The process handles are duplicated into when sent.
    peer: Option<OwnedHandle>,
    broken: bool,
}

/// The host's end before the helper connects: the two pipes and their names.
#[derive(Debug)]
pub struct Listener {
    outbound: OwnedHandle,
    inbound: OwnedHandle,
    names: String,
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

/// An unguessable suffix for the pipes' names: the time, the process and the address
/// space's layout, mixed.
fn nonce() -> u128 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos()),
    );
    let first = hasher.finish();
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(first);
    hasher.write_u32(std::process::id());
    u128::from(first) << 64 | u128::from(hasher.finish())
}

/// An event for an overlapped operation (manual-reset, as overlapped I/O wants).
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes or name; a manual-reset event, not set.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just created, owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}

/// Runs an overlapped `start` (a read, a write or a connect) and waits for it `timeout` at
/// most; cancelled and `TimedOut` when it doesn't finish. Returns the bytes moved.
fn overlapped(
    handle: HANDLE,
    timeout: Option<Duration>,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> io::Result<u32> {
    let done = event()?;
    // SAFETY: plain integers and a handle; all-zero is a valid, empty OVERLAPPED.
    let mut operation: OVERLAPPED = unsafe { std::mem::zeroed() };
    operation.hEvent = done.as_raw_handle();
    if start(&mut operation) == 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if code as u32 == ERROR_IO_PENDING => {}
            Some(code) if code as u32 == ERROR_PIPE_CONNECTED => return Ok(0),
            _ => return Err(error),
        }
    }
    let millis = timeout.map_or(u32::MAX, |timeout| {
        timeout.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
    });
    // SAFETY: the operation's own event.
    if unsafe { WaitForSingleObject(done.as_raw_handle(), millis) } != WAIT_OBJECT_0 {
        // SAFETY: the operation started on `handle` above; it must end before its
        // OVERLAPPED goes, so its result is waited for after the cancel.
        unsafe {
            CancelIoEx(handle, &operation);
            let mut moved = 0;
            GetOverlappedResult(handle, &operation, &mut moved, 1);
        }
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the pipe didn't answer in time",
        ));
    }
    let mut moved = 0;
    // SAFETY: the operation finished (its event is set).
    if unsafe { GetOverlappedResult(handle, &operation, &mut moved, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(moved)
}

/// Waits for the helper `process` to connect to `pipe`, `timeout` at most, giving up when
/// the process exits first.
fn connect(pipe: &OwnedHandle, process: &OwnedHandle, timeout: Duration) -> io::Result<()> {
    use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
    let handle = pipe.as_raw_handle();
    let done = event()?;
    // SAFETY: plain integers and a handle; all-zero is a valid, empty OVERLAPPED.
    let mut operation: OVERLAPPED = unsafe { std::mem::zeroed() };
    operation.hEvent = done.as_raw_handle();
    // SAFETY: the pipe, opened overlapped; the operation outlives the connect (waited for
    // or cancelled below).
    if unsafe { ConnectNamedPipe(handle, &mut operation) } == 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code) if code as u32 == ERROR_PIPE_CONNECTED => return Ok(()),
            Some(code) if code as u32 == ERROR_IO_PENDING => {}
            _ => return Err(error),
        }
    }
    let waits = [done.as_raw_handle(), process.as_raw_handle()];
    let millis = timeout.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
    // SAFETY: two live handles; any of them ends the wait.
    let woke = unsafe { WaitForMultipleObjects(2, waits.as_ptr(), 0, millis) };
    if woke == WAIT_OBJECT_0 {
        let mut moved = 0;
        // SAFETY: the connect finished (its event is set).
        if unsafe { GetOverlappedResult(handle, &operation, &mut moved, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }
    // SAFETY: the connect started above; it ends before its OVERLAPPED goes.
    unsafe {
        CancelIoEx(handle, &operation);
        let mut moved = 0;
        GetOverlappedResult(handle, &operation, &mut moved, 1);
    }
    Err(if woke == WAIT_OBJECT_0 + 1 {
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            "the helper exited before it connected",
        )
    } else {
        io::Error::new(io::ErrorKind::TimedOut, "the helper didn't connect in time")
    })
}

impl Listener {
    /// Two new pipes, with names no other process can guess, for one helper.
    ///
    /// # Errors
    ///
    /// The OS error when a pipe can't be made.
    pub fn new() -> io::Result<Self> {
        let base = format!(r"\\.\pipe\nova-{}-{:032x}", std::process::id(), nonce());
        let outbound = pipe(&format!("{base}-in"), PIPE_ACCESS_OUTBOUND)?;
        let inbound = pipe(&format!("{base}-out"), PIPE_ACCESS_INBOUND)?;
        Ok(Self {
            outbound,
            inbound,
            names: base,
        })
    }

    /// What the helper passes to [`Channel::connect`].
    pub fn names(&self) -> &str {
        &self.names
    }

    /// Waits `timeout` at most for the helper to connect, and accepts it only when it is
    /// `process` (the helper this host started, whose handle handles are sent to).
    ///
    /// # Errors
    ///
    /// `TimedOut` when it doesn't connect in time, `BrokenPipe` when it exits first,
    /// `PermissionDenied` when another process connected, and the OS error otherwise.
    pub fn accept(self, process: OwnedHandle, timeout: Duration) -> io::Result<Channel> {
        let deadline = Instant::now() + timeout;
        for pipe in [&self.outbound, &self.inbound] {
            let left = deadline.saturating_duration_since(Instant::now());
            connect(pipe, &process, left)?;
            let mut client = 0;
            // SAFETY: a connected pipe; the id is written to a local.
            let known =
                unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) } != 0;
            // SAFETY: a process handle from the caller.
            let expected = unsafe {
                windows_sys::Win32::System::Threading::GetProcessId(process.as_raw_handle())
            };
            if !known || client != expected {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "another process connected to the helper's pipe",
                ));
            }
        }
        let inbound = self.inbound;
        Ok(Channel {
            write: self.outbound,
            overlapped: true,
            write_timeout: None,
            frames: reader(inbound, true, false),
            peer: Some(process),
            broken: false,
        })
    }
}

/// A single-instance pipe for one direction, overlapped, for the owner only.
fn pipe(name: &str, access: u32) -> io::Result<OwnedHandle> {
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let sddl = wide(OWNER_ONLY);
    // SAFETY: a NUL-terminated SDDL string; the descriptor is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = wide(name);
    // SAFETY: a NUL-terminated name; one instance, refused if another has the name; the
    // attributes live through the call.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            access | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER,
            PIPE_BUFFER,
            0,
            &attributes,
        )
    };
    // SAFETY: the descriptor the conversion allocated.
    unsafe { LocalFree(descriptor) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just created, owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Reads whole messages from `pipe` on a thread of its own and hands them over; ends at the
/// first error (the peer gone included), which it hands over too. `overlapped` says how
/// the pipe was opened; `handles` whether a message may bring handles.
///
/// One message waits at most: past that the thread stops reading, and a peer sending more
/// than is taken fills the pipe and is held up (or times out) instead of growing this
/// process's memory.
fn reader(
    pipe: OwnedHandle,
    overlapped_pipe: bool,
    handles: bool,
) -> mpsc::Receiver<io::Result<Frame>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("nova-ipc-read".into())
        .spawn(move || {
            loop {
                let frame = read_frame(&pipe, overlapped_pipe, handles);
                let failed = frame.is_err();
                if sender.send(frame).is_err() || failed {
                    break;
                }
            }
        });
    if let Err(error) = spawned {
        let (sender, failed) = mpsc::sync_channel(1);
        let _ = sender.send(Err(error));
        return failed;
    }
    receiver
}

/// A pipe whose other end is gone reads as the end of the stream, as a closed socket does.
fn ended(error: io::Error) -> io::Error {
    /// `ERROR_BROKEN_PIPE`, `ERROR_NO_DATA` and `ERROR_PIPE_NOT_CONNECTED`.
    const GONE: [i32; 3] = [109, 232, 233];
    match error.raw_os_error() {
        Some(code) if GONE.contains(&code) => io::ErrorKind::UnexpectedEof.into(),
        _ => error,
    }
}

fn read_exact(pipe: &OwnedHandle, overlapped_pipe: bool, buffer: &mut [u8]) -> io::Result<()> {
    let handle = pipe.as_raw_handle();
    let mut filled = 0;
    while filled < buffer.len() {
        let rest = &mut buffer[filled..];
        let want = rest.len().min(u32::MAX as usize) as u32;
        let read = if overlapped_pipe {
            // SAFETY: the pipe and a buffer that outlive the operation (it is waited for).
            overlapped(handle, None, |operation| unsafe {
                ReadFile(
                    handle,
                    rest.as_mut_ptr(),
                    want,
                    std::ptr::null_mut(),
                    operation,
                )
            })
            .map_err(ended)?
        } else {
            let mut read = 0;
            // SAFETY: the pipe and a buffer of `want` bytes.
            if unsafe {
                ReadFile(
                    handle,
                    rest.as_mut_ptr(),
                    want,
                    &mut read,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(ended(io::Error::last_os_error()));
            }
            read
        };
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += read as usize;
    }
    Ok(())
}

fn read_frame(
    pipe: &OwnedHandle,
    overlapped_pipe: bool,
    handles_allowed: bool,
) -> io::Result<Frame> {
    let mut prefix = [0_u8; 12];
    read_exact(pipe, overlapped_pipe, &mut prefix)?;
    let number = |at: usize| {
        u32::from_le_bytes([prefix[at], prefix[at + 1], prefix[at + 2], prefix[at + 3]])
    };
    let (header_len, payload_len, count) =
        (number(0) as usize, number(4) as usize, number(8) as usize);
    if header_len > MAX_MESSAGE || payload_len > MAX_MESSAGE || count > MAX_HANDLES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    if count > 0 && !handles_allowed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "handles from a peer that may not send any",
        ));
    }
    let mut values = vec![0_u8; count * 8];
    read_exact(pipe, overlapped_pipe, &mut values)?;
    // Each handle is owned from here, so it closes if the rest of the message fails.
    let handles = values
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| {
            // SAFETY: the sender duplicated this handle into this process for it.
            unsafe {
                OwnedHandle::from_raw_handle(u64::from_le_bytes(*bytes) as usize as RawHandle)
            }
        })
        .collect();
    let header = read_grown(pipe, overlapped_pipe, header_len)?;
    let payload = read_grown(pipe, overlapped_pipe, payload_len)?;
    Ok(Frame {
        header,
        payload,
        handles,
    })
}

/// `len` bytes, the buffer growing only as they arrive (a length is only a claim).
fn read_grown(pipe: &OwnedHandle, overlapped_pipe: bool, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while bytes.len() < len {
        let start = bytes.len();
        let step = (len - start).min(GROWTH_STEP);
        bytes.resize(start + step, 0);
        read_exact(pipe, overlapped_pipe, &mut bytes[start..])?;
    }
    Ok(bytes)
}

impl Channel {
    /// The helper's end: opens the pipes the host named ([`Listener::names`]). It sends no
    /// handles; the host's messages may bring some.
    ///
    /// # Errors
    ///
    /// The OS error when a pipe can't be opened.
    pub fn connect(names: &str) -> io::Result<Self> {
        let open = |suffix: &str, access: u32| -> io::Result<OwnedHandle> {
            let name = wide(&format!("{names}-{suffix}"));
            // SAFETY: a NUL-terminated name; no sharing, attributes or template.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    access,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: just opened, owned here.
            Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
        };
        let inbound = open("in", GENERIC_READ)?;
        let outbound = open("out", GENERIC_WRITE)?;
        Ok(Self {
            write: outbound,
            overlapped: false,
            write_timeout: None,
            frames: reader(inbound, false, true),
            peer: None,
            broken: false,
        })
    }

    /// Sends one message, with `handles` duplicated into the peer's process (the host's
    /// channel only); they stay owned by the caller.
    ///
    /// # Errors
    ///
    /// - `BrokenPipe` when an earlier message failed part-way.
    /// - `InvalidInput` when `header` or `payload` is over [`MAX_MESSAGE`], there are more
    ///   than four handles, or handles go from a channel with no peer process.
    /// - `TimedOut` when the peer stopped reading (the host's channel); the OS error when
    ///   a write fails. Either breaks the channel if part of the message was written.
    pub fn send(&mut self, header: &[u8], payload: &[u8], handles: &[RawHandle]) -> io::Result<()> {
        self.check_usable()?;
        if header.len() > MAX_MESSAGE || payload.len() > MAX_MESSAGE || handles.len() > MAX_HANDLES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message too large",
            ));
        }
        let mut message = Vec::with_capacity(12 + handles.len() * 8);
        message.extend_from_slice(&(header.len() as u32).to_le_bytes());
        message.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        message.extend_from_slice(&(handles.len() as u32).to_le_bytes());
        for &handle in handles {
            message.extend_from_slice(&self.duplicate(handle)?.to_le_bytes());
        }
        let mut started = false;
        let sent = self
            .write_all(&message, &mut started)
            .and_then(|()| self.write_all(header, &mut started))
            .and_then(|()| self.write_all(payload, &mut started));
        if sent.is_err() && started {
            self.broken = true;
        }
        sent
    }

    /// How long a write waits for the peer to take its bytes (the host's channel): one that
    /// takes none for that long is stuck, and the write fails with `TimedOut`. The helper's
    /// writes always wait.
    ///
    /// # Errors
    ///
    /// None: a setting of the channel's own.
    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.write_timeout = timeout;
        Ok(())
    }

    /// Ends the stream: the peer's next read finds it closed.
    ///
    /// # Errors
    ///
    /// The OS error when the pipe can't be disconnected.
    pub fn shutdown(&self) -> io::Result<()> {
        use windows_sys::Win32::System::Pipes::DisconnectNamedPipe;
        if !self.overlapped {
            // The helper's end is a client's, which closes with the channel.
            return Ok(());
        }
        // SAFETY: the host's own pipe.
        if unsafe { DisconnectNamedPipe(self.write.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// `handle` duplicated into the peer's process, as the value it has there.
    fn duplicate(&self, handle: RawHandle) -> io::Result<u64> {
        let peer = self.peer.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no process to send handles to")
        })?;
        let mut duplicate: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's handle and the peer's live process handle; the new handle
        // is the peer's, closed by it (or with it).
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle,
                peer.as_raw_handle(),
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(duplicate as usize as u64)
    }

    fn write_all(&self, mut bytes: &[u8], started: &mut bool) -> io::Result<()> {
        let handle = self.write.as_raw_handle();
        while !bytes.is_empty() {
            let want = bytes.len().min(u32::MAX as usize) as u32;
            let written = match self.overlapped {
                // SAFETY: the pipe and bytes that outlive the operation (it is waited for).
                true => overlapped(handle, self.write_timeout, |operation| unsafe {
                    WriteFile(
                        handle,
                        bytes.as_ptr(),
                        want,
                        std::ptr::null_mut(),
                        operation,
                    )
                })?,
                false => {
                    let mut written = 0;
                    // SAFETY: the pipe and `want` bytes.
                    if unsafe {
                        WriteFile(
                            handle,
                            bytes.as_ptr(),
                            want,
                            &mut written,
                            std::ptr::null_mut(),
                        )
                    } == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    written
                }
            };
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            *started = true;
            bytes = &bytes[written as usize..];
        }
        Ok(())
    }

    /// The next message. `timeout` bounds the wait for it.
    ///
    /// # Errors
    ///
    /// - `BrokenPipe` when an earlier message failed part-way.
    /// - `TimedOut` when no message came before `timeout`.
    /// - `UnexpectedEof` when the peer closed its end.
    /// - `InvalidData` for a message too large, or handles the channel may not take.
    pub fn recv(&mut self, timeout: Option<Duration>) -> io::Result<Frame> {
        self.check_usable()?;
        let received = match timeout {
            Some(timeout) => match self.frames.recv_timeout(timeout) {
                Ok(frame) => frame,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "no message in time",
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(io::ErrorKind::UnexpectedEof.into())
                }
            },
            None => self
                .frames
                .recv()
                .unwrap_or_else(|_| Err(io::ErrorKind::UnexpectedEof.into())),
        };
        if let Err(error) = &received
            && error.kind() != io::ErrorKind::TimedOut
        {
            self.broken = true;
        }
        received
    }

    /// The next message, if one arrives within `wait`. The reader thread takes whole
    /// messages, so one that has started always arrives whole; `rest` is for the same
    /// interface as on Unix.
    ///
    /// # Errors
    ///
    /// As for [`recv`](Self::recv), with `wait` as its timeout.
    pub fn recv_if_started_within(&mut self, wait: Duration, rest: Duration) -> io::Result<Frame> {
        let _ = rest;
        self.recv(Some(wait))
    }

    fn check_usable(&self) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the channel broke part-way through a message",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This process's handle, as a host holds its helper's.
    fn this_process() -> OwnedHandle {
        let mut duplicate: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle duplicated into a real one, owned by the caller.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            );
            OwnedHandle::from_raw_handle(duplicate)
        }
    }

    fn pair() -> (Channel, Channel) {
        let listener = Listener::new().unwrap();
        let names = listener.names().to_owned();
        let helper = std::thread::spawn(move || Channel::connect(&names).unwrap());
        let host = listener
            .accept(this_process(), Duration::from_secs(5))
            .unwrap();
        (host, helper.join().unwrap())
    }

    #[test]
    fn messages_and_handles_cross_and_a_silent_peer_times_out() {
        let (mut host, mut helper) = pair();
        let memory = crate::SharedMemory::create(4096).unwrap();
        host.send(b"header", b"payload", &[memory.handle()])
            .unwrap();
        let frame = helper.recv(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(
            (frame.header.as_slice(), frame.payload.as_slice()),
            (&b"header"[..], &b"payload"[..])
        );
        assert_eq!(frame.handles.len(), 1);
        let mapped =
            crate::SharedMemory::from_handle(frame.handles.into_iter().next().unwrap(), 4096)
                .unwrap();
        // SAFETY: both mappings of one region.
        unsafe { *memory.as_ptr() = 9 };
        // SAFETY: as above.
        assert_eq!(unsafe { *mapped.as_ptr() }, 9);

        let big = vec![7_u8; 3 << 20];
        helper.send(b"state", &big, &[]).unwrap();
        let frame = host.recv(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(frame.payload, big);

        let silent = host.recv(Some(Duration::from_millis(50))).unwrap_err();
        assert_eq!(silent.kind(), io::ErrorKind::TimedOut);
        // A timeout leaves the channel usable.
        helper.send(b"late", b"", &[]).unwrap();
        assert_eq!(
            host.recv(Some(Duration::from_secs(5))).unwrap().header,
            b"late"
        );

        // The helper can't send handles, and the host takes none.
        assert!(helper.send(b"h", b"", &[memory.handle()]).is_err());
        drop(helper);
        assert_eq!(
            host.recv(Some(Duration::from_secs(5))).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn only_the_process_started_is_accepted() {
        let listener = Listener::new().unwrap();
        let names = listener.names().to_owned();
        let helper = std::thread::spawn(move || Channel::connect(&names));
        // A handle to another process, alive while the helper connects.
        let mut other = std::process::Command::new("ping")
            .args(["-n", "5", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = {
            use std::os::windows::io::AsHandle;
            other.as_handle().try_clone_to_owned().unwrap()
        };
        let refused = listener
            .accept(process, Duration::from_secs(5))
            .unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        let _ = helper.join();
        let _ = other.kill();
        let _ = other.wait();
    }

    #[test]
    fn a_signal_wakes_a_waiter_across_threads() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};
        let word = Arc::new(AtomicU32::new(0));
        let signal = Arc::new(crate::Signal::new().unwrap());
        let waiter = {
            let (word, signal) = (word.clone(), signal.clone());
            std::thread::spawn(move || {
                let started = Instant::now();
                while word.load(Ordering::Acquire) == 0 {
                    signal.wait(&word, 0, Duration::from_secs(5));
                }
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(20));
        word.store(1, Ordering::Release);
        signal.wake(&word);
        assert!(waiter.join().unwrap() < Duration::from_secs(2));
    }
}
