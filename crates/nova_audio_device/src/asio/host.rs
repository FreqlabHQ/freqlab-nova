//! The thread every ASIO driver call (but the buffer switch's) is made on.
//!
//! Drivers register as apartment-threaded COM classes, and their interface has no proxy, so
//! a driver must be created and called on one single-threaded apartment; many also post
//! window messages to that thread (control panels, resets) and stall if nobody pumps them.
//! So the backend owns one STA thread for the process, which runs commands sent to it and
//! pumps messages in between. It never ends: drivers are released on it, and the process
//! exit tears it down.

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};

use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage,
};

use crate::win::{ComThread, Event};
use crate::{AudioApi, AudioError, AudioResult};

type Command = Box<dyn FnOnce() + Send>;

struct Host {
    commands: Sender<Command>,
    wake: Event,
}

fn host() -> AudioResult<&'static Host> {
    static HOST: OnceLock<Result<Host, AudioError>> = OnceLock::new();
    HOST.get_or_init(|| {
        let (commands, receiver) = channel();
        let wake = Event::new()?;
        let wake_handle = SendHandle(wake.handle());
        std::thread::Builder::new()
            .name("nova asio host".into())
            .spawn(move || run(receiver, wake_handle))
            .map_err(|error| AudioError::Unavailable {
                api: AudioApi::Asio,
                reason: format!("no thread for the ASIO host: {error}"),
            })?;
        Ok(Host { commands, wake })
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Runs `command` on the host thread and returns what it returns.
pub(super) fn call<R: Send + 'static>(
    command: impl FnOnce() -> R + Send + 'static,
) -> AudioResult<R> {
    let host = host()?;
    let (result_tx, result_rx) = sync_channel(1);
    let sent = host.commands.send(Box::new(move || {
        // The caller waits on the other end.
        result_tx.send(command()).ok();
    }));
    if sent.is_err() {
        return Err(stopped());
    }
    host.wake.set();
    result_rx.recv().map_err(|_| stopped())
}

fn stopped() -> AudioError {
    AudioError::Unavailable {
        api: AudioApi::Asio,
        reason: "the ASIO host thread stopped".into(),
    }
}

/// The host's event handle, which lives as long as the process (in `HOST`).
struct SendHandle(windows::Win32::Foundation::HANDLE);

// SAFETY: an event handle, waitable from any thread; the `Event` owning it is never dropped.
unsafe impl Send for SendHandle {}

fn run(commands: Receiver<Command>, wake: SendHandle) {
    let _com = ComThread::single_threaded();
    loop {
        // SAFETY: a live event handle; wakes for it or for any window message.
        unsafe { MsgWaitForMultipleObjects(Some(&[wake.0]), false, INFINITE, QS_ALLINPUT) };
        while let Ok(command) = commands.try_recv() {
            // A command that panics fails its caller (its result sender drops) but must not
            // take the drivers' thread with it.
            nova_format_runtime::guard("an ASIO host command", (), command);
        }
        let mut message = MSG::default();
        // SAFETY: pumps this thread's queue into a valid MSG.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: a message PeekMessageW just filled.
            unsafe {
                // TranslateMessage only reports whether a character message was posted.
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}
