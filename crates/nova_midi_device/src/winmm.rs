//! [`MidiApi::WinMm`]: Windows' MIDI 1.0 API. On Windows 11 with Windows MIDI Services
//! (24H2 and later) WinMM is routed through that service, multi-client, with the same
//! calls.
//!
//! WinMM knows a port by its place in a list that changes whenever a device comes or goes,
//! and two of the same device share a name. A port's ID is therefore its name and its
//! place among the ports of that name (`Launchkey MK3 MIDI#2`), which survives devices
//! coming and going elsewhere; its name repeats as `Launchkey MK3 MIDI (2)`.
//!
//! Inputs: WinMM calls back on its own thread, where it forbids calling WinMM again, so the
//! callback only stamps each message with its receipt time and queues it; a worker thread
//! per input calls the handler and gives SysEx buffers back to the driver. Timestamps are
//! the receipt time on the host clock (WinMM's own are milliseconds since `midiInStart` on
//! another clock).
//!
//! Hot-plug: WinMM has no notification, so the watch registers for the MIDI device
//! interfaces with `CM_Register_Notification` and lists the ports again over the following
//! seconds, since WinMM's list lags the interface arrival (`quirks::WinMmRelisting`); it
//! reports a change only when the list differs.

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nova_format_runtime::guard;
use nova_midi::message::fixed_length;
use parking_lot::Mutex;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0,
    CM_NOTIFY_FILTER_0_2, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification,
    CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Media::Audio::CALLBACK_EVENT;
use windows_sys::Win32::Media::Audio::{
    CALLBACK_FUNCTION, HMIDIIN, HMIDIOUT, MHDR_DONE, MHDR_PREPARED, MIDIHDR, MIDIINCAPSW,
    MIDIOUTCAPSW, midiInAddBuffer, midiInClose, midiInGetDevCapsW, midiInGetNumDevs, midiInOpen,
    midiInPrepareHeader, midiInReset, midiInStart, midiInStop, midiInUnprepareHeader, midiOutClose,
    midiOutGetDevCapsW, midiOutGetNumDevs, midiOutLongMsg, midiOutOpen, midiOutPrepareHeader,
    midiOutReset, midiOutShortMsg, midiOutUnprepareHeader,
};
use windows_sys::Win32::Media::{MM_MIM_DATA, MM_MIM_LONGDATA, MM_MIM_LONGERROR, MMSYSERR_NOERROR};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::core::GUID;

use crate::quirks::WinMmRelisting;
use crate::{
    Midi1Parser, MidiApi, MidiBackend, MidiDeviceEvent, MidiError, MidiEventSink, MidiInputEvent,
    MidiInputHandler, MidiInputPort, MidiOutputMessage, MidiOutputPort, MidiPortInfo, MidiResult,
    check_midi1, send_ump_as_midi1,
};

/// SysEx buffers per input, and their size: a longer SysEx arrives in pieces.
const SYSEX_BUFFERS: usize = 4;
const SYSEX_BUFFER_BYTES: usize = 4096;

/// `DEVINTERFACE_MIDI_INPUT` and `DEVINTERFACE_MIDI_OUTPUT` (mmdeviceapi.h).
const MIDI_INPUT_INTERFACE: GUID = GUID::from_u128(0x504BE32C_CCF6_4D2C_B73F_6F8B3747E22B);
const MIDI_OUTPUT_INTERFACE: GUID = GUID::from_u128(0x6DC23320_AB33_4CE4_80D4_BBB3EBBF2814);

pub(crate) struct WinMmBackend;

impl WinMmBackend {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl MidiBackend for WinMmBackend {
    fn api(&self) -> MidiApi {
        MidiApi::WinMm
    }

    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(listed(true).into_iter().map(|port| port.info).collect())
    }

    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        Ok(listed(false).into_iter().map(|port| port.info).collect())
    }

    fn open_input(
        &self,
        id: &str,
        handler: MidiInputHandler,
    ) -> MidiResult<Box<dyn MidiInputPort>> {
        let port = find(true, id)?;
        Ok(Box::new(WinMmInput::open(port, handler)?))
    }

    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
        let port = find(false, id)?;
        let done = OwnedEvent::new()?;
        let mut handle: HMIDIOUT = std::ptr::null_mut();
        // SAFETY: `handle` is a live out value, the index is from the list just read, and
        // `done` is an event the port owns for longer than the handle (the handle field
        // drops first), which WinMM signals when it opens, closes or finishes a buffer.
        let status =
            unsafe { midiOutOpen(&mut handle, port.index, done.0 as usize, 0, CALLBACK_EVENT) };
        check(status, "opening a MIDI output")?;
        Ok(Box::new(WinMmOutput {
            info: port.info,
            handle: OutputHandle(handle),
            done,
        }))
    }

    fn watch(&self, events: MidiEventSink) -> MidiResult<Option<Box<dyn std::any::Any + Send>>> {
        match Watch::start(events) {
            Ok(watch) => Ok(Some(Box::new(watch))),
            // No notifications: the standalone lists the ports again every few seconds.
            Err(error) => {
                log::warn!("MIDI devices can't be watched ({error}); they will be polled");
                Ok(None)
            }
        }
    }
}

/// A port as WinMM lists it now, with its index in that list.
struct Listed {
    info: MidiPortInfo,
    index: u32,
}

/// The ports of one direction, named and numbered as the module docs say.
fn listed(input: bool) -> Vec<Listed> {
    // SAFETY: no arguments.
    let count = unsafe {
        if input {
            midiInGetNumDevs()
        } else {
            midiOutGetNumDevs()
        }
    };
    let names: Vec<(u32, String)> = (0..count)
        .filter_map(|index| device_name(input, index).map(|name| (index, name)))
        .collect();
    let ids = stable_ids(names.iter().map(|(_, name)| name.as_str()));
    names
        .into_iter()
        .zip(ids)
        .map(|((index, _), (id, name))| Listed {
            info: MidiPortInfo {
                api: MidiApi::WinMm,
                id,
                name,
                is_input: input,
            },
            index,
        })
        .collect()
}

fn device_name(input: bool, index: u32) -> Option<String> {
    let name = if input {
        // SAFETY: zeroed is a valid MIDIINCAPSW (plain data).
        let mut caps: MIDIINCAPSW = unsafe { std::mem::zeroed() };
        // SAFETY: a device index below the count and a caps structure of the given size.
        let status = unsafe {
            midiInGetDevCapsW(index as usize, &mut caps, size_of::<MIDIINCAPSW>() as u32)
        };
        (status == MMSYSERR_NOERROR).then_some(caps.szPname)?
    } else {
        // SAFETY: zeroed is a valid MIDIOUTCAPSW (plain data).
        let mut caps: MIDIOUTCAPSW = unsafe { std::mem::zeroed() };
        // SAFETY: a device index below the count and a caps structure of the given size.
        let status = unsafe {
            midiOutGetDevCapsW(index as usize, &mut caps, size_of::<MIDIOUTCAPSW>() as u32)
        };
        (status == MMSYSERR_NOERROR).then_some(caps.szPname)?
    };
    let end = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}

/// IDs and display names for ports listed with `names`, in order: the name and its place
/// among ports of that name (`name#n`), and the name with ` (n)` from the second on.
fn stable_ids<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, String)> {
    let mut seen: Vec<(&str, u32)> = Vec::new();
    names
        .map(|name| {
            let ordinal = match seen.iter_mut().find(|(seen_name, _)| *seen_name == name) {
                Some((_, count)) => {
                    *count += 1;
                    *count
                }
                None => {
                    seen.push((name, 1));
                    1
                }
            };
            let display = if ordinal == 1 {
                name.to_string()
            } else {
                format!("{name} ({ordinal})")
            };
            (format!("{name}#{ordinal}"), display)
        })
        .collect()
}

fn find(input: bool, id: &str) -> MidiResult<Listed> {
    listed(input)
        .into_iter()
        .find(|port| port.info.id == id)
        .ok_or_else(|| MidiError::NoSuchPort(id.to_string()))
}

fn check(status: u32, context: &str) -> MidiResult<()> {
    if status == MMSYSERR_NOERROR {
        Ok(())
    } else {
        Err(MidiError::Os {
            context: context.to_string(),
            code: i64::from(status),
        })
    }
}

/// What the WinMM callback queues for an input's worker.
enum Incoming {
    /// A short message, as WinMM packs it (status in the low byte).
    Short {
        message: u32,
        time_ns: u64,
    },
    /// A SysEx buffer the driver filled (`error`: it ended the SysEx unfinished).
    Long {
        header: usize,
        time_ns: u64,
        error: bool,
    },
    Stop,
}

/// An input's SysEx buffers, at fixed addresses for the driver.
struct Buffers {
    /// In cells: while a header is queued the driver writes it, and the worker reads one
    /// the driver handed back, both through raw pointers. Nothing here holds a reference
    /// to a header while the port is open.
    headers: Box<[UnsafeCell<MIDIHDR>]>,
    /// Owned here, written through the headers.
    _data: Box<[[u8; SYSEX_BUFFER_BYTES]]>,
}

// SAFETY: the headers point into `_data`, which is boxed and so stays put when `Buffers`
// moves; they are touched only through WinMM calls on the port's handle and by the port's
// worker, which the port joins before it frees them.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new() -> Buffers {
        let mut data = vec![[0u8; SYSEX_BUFFER_BYTES]; SYSEX_BUFFERS].into_boxed_slice();
        let headers = data
            .iter_mut()
            .map(|bytes| {
                // SAFETY: `MIDIHDR` is plain data (integers and pointers), for which all
                // zeroes is a valid value.
                let mut header: MIDIHDR = unsafe { std::mem::zeroed() };
                header.lpData = bytes.as_mut_ptr();
                header.dwBufferLength = SYSEX_BUFFER_BYTES as u32;
                UnsafeCell::new(header)
            })
            .collect();
        Buffers {
            headers,
            _data: data,
        }
    }
}

#[derive(Clone, Copy)]
struct InputHandle(HMIDIIN);

// SAFETY: a WinMM handle, usable from any thread.
unsafe impl Send for InputHandle {}

struct WinMmInput {
    info: MidiPortInfo,
    handle: InputHandle,
    /// The callback's queue, at a fixed address (WinMM's instance data).
    sender: Box<Sender<Incoming>>,
    buffers: Buffers,
    /// Set when closing, under the lock the worker holds to give a buffer back, so no
    /// buffer goes back to a closing device.
    closing: Arc<Mutex<bool>>,
    worker: Option<JoinHandle<()>>,
}

impl WinMmInput {
    fn open(port: Listed, handler: MidiInputHandler) -> MidiResult<WinMmInput> {
        let (sender, receiver) = channel();
        let sender = Box::new(sender);
        let mut handle: HMIDIIN = std::ptr::null_mut();
        let callback: unsafe extern "system" fn(HMIDIIN, u32, usize, usize, usize) = input_callback;
        // SAFETY: an out handle, a device index from the list just read, and the callback
        // with the sender as its instance data, which outlives the handle (closed in drop).
        let status = unsafe {
            midiInOpen(
                &mut handle,
                port.index,
                callback as usize,
                &*sender as *const Sender<Incoming> as usize,
                CALLBACK_FUNCTION,
            )
        };
        check(status, "opening a MIDI input")?;
        let closing = Arc::new(Mutex::new(false));
        let worker = {
            let closing = closing.clone();
            let handle = InputHandle(handle);
            std::thread::Builder::new()
                .name("nova winmm input".into())
                .spawn(move || run_input(receiver, handler, handle, closing))
        };
        // From here on, dropping the port closes the handle.
        let mut input = WinMmInput {
            info: port.info,
            handle: InputHandle(handle),
            sender,
            buffers: Buffers::new(),
            closing,
            worker: None,
        };
        input.worker =
            Some(worker.map_err(|error| MidiError::thread("a MIDI input thread", &error))?);
        for header in input.buffers.headers.iter() {
            // SAFETY: the handle is open, and the header and the buffer it names live as
            // long as the port, which unprepares the header in drop before freeing either.
            unsafe {
                check(
                    midiInPrepareHeader(handle, header.get(), size_of::<MIDIHDR>() as u32),
                    "preparing a MIDI input buffer",
                )?;
                check(
                    midiInAddBuffer(handle, header.get(), size_of::<MIDIHDR>() as u32),
                    "queueing a MIDI input buffer",
                )?;
            }
        }
        // SAFETY: an open handle with its buffers queued.
        check(unsafe { midiInStart(handle) }, "starting a MIDI input")?;
        Ok(input)
    }
}

impl MidiInputPort for WinMmInput {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }
}

impl Drop for WinMmInput {
    fn drop(&mut self) {
        *self.closing.lock() = true;
        let handle = self.handle.0;
        // SAFETY: the handle is open. Reset hands every queued buffer back through the
        // callback before it returns; the worker keeps them, as the port is closing.
        unsafe {
            midiInStop(handle);
            midiInReset(handle);
        }
        // The worker reads the headers and their bytes until it has seen `Stop`, which is
        // queued behind every buffer the reset handed back: it is joined before anything
        // else touches a header.
        self.sender.send(Incoming::Stop).ok();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            log::error!("the MIDI input thread for {} panicked", self.info.name);
        }
        // SAFETY: the handle is open, the driver holds no header (reset returned them
        // all) and the worker is gone, so the headers are this thread's alone. After the
        // close WinMM calls back no more, which is what lets `sender` drop after this.
        unsafe {
            for header in self.buffers.headers.iter() {
                let header = header.get();
                if (*header).dwFlags & MHDR_PREPARED != 0 {
                    midiInUnprepareHeader(handle, header, size_of::<MIDIHDR>() as u32);
                }
            }
            let status = midiInClose(handle);
            if status != MMSYSERR_NOERROR {
                log::warn!(
                    "closing the MIDI input {} failed ({status})",
                    self.info.name
                );
            }
        }
    }
}

/// WinMM's callback: stamps and queues, nothing else (WinMM forbids calling it from here).
unsafe extern "system" fn input_callback(
    _handle: HMIDIIN,
    message: u32,
    instance: usize,
    param1: usize,
    _param2: usize,
) {
    // SAFETY: the instance data is the port's boxed sender, which the port frees only
    // after it has closed the handle, when WinMM calls back no more.
    let sender = unsafe { &*(instance as *const Sender<Incoming>) };
    guard("the WinMM input callback", (), || {
        let time_ns = nova_format_runtime::clock::now_ns();
        let incoming = match message {
            MM_MIM_DATA => Incoming::Short {
                message: param1 as u32,
                time_ns,
            },
            MM_MIM_LONGDATA | MM_MIM_LONGERROR => Incoming::Long {
                header: param1,
                time_ns,
                error: message == MM_MIM_LONGERROR,
            },
            _ => return,
        };
        // Fails only once the worker has stopped, when the port is closing.
        sender.send(incoming).ok();
    });
}

/// An input's worker: calls the handler and gives SysEx buffers back.
fn run_input(
    receiver: Receiver<Incoming>,
    mut handler: MidiInputHandler,
    handle: InputHandle,
    closing: Arc<Mutex<bool>>,
) {
    let mut parser = Midi1Parser::default();
    for incoming in receiver {
        match incoming {
            Incoming::Short { message, time_ns } => {
                let bytes = message.to_le_bytes();
                if let Some(len) = fixed_length(bytes[0]) {
                    handler(MidiInputEvent::Midi1 {
                        time_ns,
                        bytes: &bytes[..len],
                    });
                }
            }
            Incoming::Long {
                header,
                time_ns,
                error,
            } => {
                let header = header as *mut MIDIHDR;
                // SAFETY: `header` is one of this port's, which the driver has handed back
                // and does not write again until it is queued below. It and its buffer of
                // `SYSEX_BUFFER_BYTES` stay alive until the port drops, which joins this
                // thread first.
                let bytes = unsafe {
                    let recorded = ((*header).dwBytesRecorded as usize).min(SYSEX_BUFFER_BYTES);
                    std::slice::from_raw_parts((*header).lpData, recorded)
                };
                if error {
                    parser = Midi1Parser::default();
                } else {
                    parser.feed(bytes, |message| {
                        handler(MidiInputEvent::Midi1 {
                            time_ns,
                            bytes: message,
                        })
                    });
                }
                let closing = closing.lock();
                if !*closing {
                    // SAFETY: the handle is open (the port sets `closing` under this lock
                    // before it resets and closes it) and the header is this port's,
                    // prepared, and no longer read here.
                    let status =
                        unsafe { midiInAddBuffer(handle.0, header, size_of::<MIDIHDR>() as u32) };
                    if status != MMSYSERR_NOERROR {
                        log::warn!("a MIDI input buffer could not be queued again ({status})");
                    }
                }
            }
            Incoming::Stop => return,
        }
    }
}

struct OutputHandle(HMIDIOUT);

// SAFETY: a WinMM handle, usable from any thread.
unsafe impl Send for OutputHandle {}

struct WinMmOutput {
    info: MidiPortInfo,
    handle: OutputHandle,
    /// Signalled by WinMM when a SysEx buffer is done. Dropped after the handle is closed.
    done: OwnedEvent,
}

impl MidiOutputPort for WinMmOutput {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }

    /// Sends now: WinMM doesn't schedule, so `time_ns` is ignored.
    fn send(&mut self, message: MidiOutputMessage<'_>, _time_ns: Option<u64>) -> MidiResult<()> {
        match message {
            MidiOutputMessage::Midi1(bytes) => self.send_midi1(bytes),
            MidiOutputMessage::Ump(words) => {
                send_ump_as_midi1(words, |bytes| self.send_midi1(bytes))
            }
        }
    }
}

impl WinMmOutput {
    fn send_midi1(&mut self, bytes: &[u8]) -> MidiResult<()> {
        check_midi1(bytes)?;
        if bytes[0] == 0xF0 {
            return self.send_sysex(bytes);
        }
        // SAFETY: the open handle.
        check(
            unsafe { midiOutShortMsg(self.handle.0, short_message(bytes)) },
            "sending MIDI",
        )
    }

    /// Sends a SysEx and waits until the driver has it (WinMM reads the buffer until then).
    fn send_sysex(&mut self, bytes: &[u8]) -> MidiResult<()> {
        let mut data = bytes.to_vec();
        // SAFETY: `MIDIHDR` is plain data (integers and pointers), for which all zeroes
        // is a valid value.
        let mut header: MIDIHDR = unsafe { std::mem::zeroed() };
        header.lpData = data.as_mut_ptr();
        header.dwBufferLength = data.len() as u32;
        header.dwBytesRecorded = data.len() as u32;
        // The driver writes the header's flags while it holds it, so from here on the
        // header is reached only through this pointer, never through a reference.
        let header: *mut MIDIHDR = &mut header;
        let size = size_of::<MIDIHDR>() as u32;
        // SAFETY: the handle is open, and `header` and `data` outlive the send: this
        // returns only once WinMM has marked the header done (or the port was reset,
        // which hands it back) and it is unprepared.
        unsafe {
            check(
                midiOutPrepareHeader(self.handle.0, header, size),
                "preparing a SysEx",
            )?;
            let sent = check(
                midiOutLongMsg(self.handle.0, header, size),
                "sending a SysEx",
            );
            if sent.is_ok() && !self.wait_until_done(header, bytes.len()) {
                log::warn!(
                    "{}: a SysEx took too long; resetting the port",
                    self.info.name
                );
                midiOutReset(self.handle.0);
            }
            midiOutUnprepareHeader(self.handle.0, header, size);
            sent
        }
    }

    /// Waits for the driver to mark `header` done, woken by the port's event. False when
    /// it took longer than the cable needs for `len` bytes, with a second to spare.
    ///
    /// # Safety
    ///
    /// `header` is a live header queued on this port with `midiOutLongMsg`.
    unsafe fn wait_until_done(&self, header: *const MIDIHDR, len: usize) -> bool {
        // MIDI's 3125 bytes a second.
        let deadline = Instant::now() + Duration::from_millis(1_000 + len as u64 * 1_000 / 3_125);
        loop {
            // SAFETY: the header is live (caller). The driver writes its flags from
            // another thread, so they are read volatile, and as bytes because `MIDIHDR`
            // is byte-packed and the field may be unaligned.
            let flags = u32::from_ne_bytes(unsafe {
                std::ptr::addr_of!((*header).dwFlags)
                    .cast::<[u8; 4]>()
                    .read_volatile()
            });
            if flags & MHDR_DONE != 0 {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            // SAFETY: the event is the port's own, alive for the call. It is also set
            // for other buffers and at open, which the loop takes as a reason to look.
            unsafe { WaitForSingleObject(self.done.0, left.as_millis().max(1) as u32) };
        }
    }
}

impl Drop for WinMmOutput {
    fn drop(&mut self) {
        // SAFETY: the handle is open and this is its last use; `done`, which WinMM
        // signals for it, drops after this returns.
        let status = unsafe {
            midiOutReset(self.handle.0);
            midiOutClose(self.handle.0)
        };
        if status != MMSYSERR_NOERROR {
            log::warn!(
                "closing the MIDI output {} failed ({status})",
                self.info.name
            );
        }
    }
}

/// A short MIDI 1.0 message (up to three bytes) packed as `midiOutShortMsg` takes it:
/// the status in the low byte.
fn short_message(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .rev()
        .fold(0, |message, &byte| (message << 8) | u32::from(byte))
}

/// The hot-plug watch: a device-interface notification that wakes a thread, which lists
/// the ports again over the next seconds and reports when they changed.
struct Watch {
    notifications: Vec<Notification>,
    wake: Arc<OwnedEvent>,
    stop: Arc<OwnedEvent>,
    thread: Option<JoinHandle<()>>,
}

struct Notification(HCMNOTIFICATION);

// SAFETY: a registration handle, unregistered from whichever thread drops it.
unsafe impl Send for Notification {}

impl Watch {
    fn start(events: MidiEventSink) -> MidiResult<Watch> {
        let wake = Arc::new(OwnedEvent::new()?);
        let stop = Arc::new(OwnedEvent::new()?);
        let mut watch = Watch {
            notifications: Vec::new(),
            wake: wake.clone(),
            stop: stop.clone(),
            thread: None,
        };
        for class in [MIDI_INPUT_INTERFACE, MIDI_OUTPUT_INTERFACE] {
            watch.notifications.push(register(class, &watch.wake)?);
        }
        // Registered first, then listed, so nothing that arrives in between is missed.
        let ports = all_ports();
        watch.thread = Some(
            std::thread::Builder::new()
                .name("nova winmm watch".into())
                .spawn(move || run_watch(events, ports, &wake, &stop))
                .map_err(|error| MidiError::thread("the MIDI watch thread", &error))?,
        );
        Ok(watch)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for notification in self.notifications.drain(..) {
            // SAFETY: a registration this watch made; unregistering waits for callbacks in
            // flight, so the wake event outlives them.
            unsafe { CM_Unregister_Notification(notification.0) };
        }
        self.stop.set();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::error!("the MIDI watch thread panicked");
        }
    }
}

fn register(class: GUID, wake: &Arc<OwnedEvent>) -> MidiResult<Notification> {
    let filter = CM_NOTIFY_FILTER {
        cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
        Flags: 0,
        FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
        Reserved: 0,
        u: CM_NOTIFY_FILTER_0 {
            DeviceInterface: CM_NOTIFY_FILTER_0_2 { ClassGuid: class },
        },
    };
    let mut notification = std::ptr::null_mut();
    // SAFETY: a complete filter, the wake event as context (alive until unregistered, as
    // the watch holds it), and an out handle.
    let status = unsafe {
        CM_Register_Notification(
            &filter,
            Arc::as_ptr(wake).cast(),
            Some(interface_changed),
            &mut notification,
        )
    };
    if status != CR_SUCCESS {
        return Err(MidiError::Os {
            context: "registering for MIDI device notifications".into(),
            code: i64::from(status),
        });
    }
    Ok(Notification(notification))
}

/// A MIDI interface arrived or left: wake the watch thread (the docs ask callbacks to
/// return quickly).
unsafe extern "system" fn interface_changed(
    _notification: HCMNOTIFICATION,
    context: *const std::ffi::c_void,
    _action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    // SAFETY: the context is the watch's wake event, alive until unregistered.
    unsafe { (*context.cast::<OwnedEvent>()).set() };
    ERROR_SUCCESS
}

/// Both directions' port IDs, to tell whether anything changed.
fn all_ports() -> Vec<(bool, String)> {
    [true, false]
        .into_iter()
        .flat_map(|input| {
            listed(input)
                .into_iter()
                .map(move |port| (input, port.info.id))
        })
        .collect()
}

fn run_watch(
    events: MidiEventSink,
    mut ports: Vec<(bool, String)>,
    wake: &OwnedEvent,
    stop: &OwnedEvent,
) {
    let handles = [stop.0, wake.0];
    let mut relisting = WinMmRelisting::default();
    loop {
        let timeout = relisting
            .next_in(Instant::now())
            .map_or(u32::MAX, |wait| wait.as_millis() as u32);
        // SAFETY: two live events, owned by the watch until this thread is joined.
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout) };
        match wait {
            WAIT_OBJECT_0 => return,
            _ if wait == WAIT_OBJECT_0 + 1 => {
                relisting.announced(Instant::now());
                continue;
            }
            WAIT_TIMEOUT => {}
            _ => {
                log::error!(
                    "the MIDI watch stopped: {}",
                    std::io::Error::last_os_error()
                );
                return;
            }
        }
        relisting.listed(Instant::now());
        let listed = all_ports();
        if listed != ports {
            ports = listed;
            events(MidiDeviceEvent::PortsChanged);
        }
    }
}

/// An auto-reset event, closed on drop.
struct OwnedEvent(HANDLE);

// SAFETY: an event handle any thread may wait on or set.
unsafe impl Send for OwnedEvent {}
// SAFETY: as above.
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
    fn new() -> MidiResult<OwnedEvent> {
        // SAFETY: default security, auto-reset, unset, unnamed.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(MidiError::io(
                "creating an event",
                &std::io::Error::last_os_error(),
            ));
        }
        Ok(OwnedEvent(event))
    }

    fn set(&self) {
        // SAFETY: an event this value owns.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: an event this value owns, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_named_ports_are_numbered_in_list_order() {
        let ids = stable_ids(["Launchkey", "loopMIDI", "Launchkey", "Launchkey"].into_iter());
        assert_eq!(
            ids,
            [
                ("Launchkey#1".to_string(), "Launchkey".to_string()),
                ("loopMIDI#1".to_string(), "loopMIDI".to_string()),
                ("Launchkey#2".to_string(), "Launchkey (2)".to_string()),
                ("Launchkey#3".to_string(), "Launchkey (3)".to_string()),
            ]
        );
    }

    #[test]
    fn short_messages_pack_status_first() {
        assert_eq!(short_message(&[0x90, 60, 100]), 0x0064_3C90);
        assert_eq!(short_message(&[0xC0, 5]), 0x0000_05C0);
        assert_eq!(short_message(&[0xF8]), 0xF8);
    }
}
