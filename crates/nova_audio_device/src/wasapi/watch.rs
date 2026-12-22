//! Endpoint notifications (`IMMNotificationClient`) as [`DeviceEvent`]s.
//!
//! The client is registered from a thread of Nova's own in the multithreaded apartment,
//! which holds the registration until the [`Watch`] drops: COM objects then never cross
//! apartments, whichever thread asked to watch.

use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, PKEY_AudioEngine_DeviceFormat, eConsole,
};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows_core::{PCWSTR, implement};

use super::endpoint;
use crate::win::{ComThread, Event, os_error};
use crate::{AudioError, AudioResult, DeviceEvent, EventSink, Watch};

pub(super) fn start(events: EventSink) -> AudioResult<Box<dyn Watch>> {
    let stop = Arc::new(Event::new()?);
    let (ready_tx, ready_rx) = sync_channel(1);
    let thread = {
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("nova wasapi watch".into())
            .spawn(move || {
                let _com = ComThread::multithreaded();
                // `start` waits for the result on the other end, so the sends can't fail.
                let (enumerator, client) = match register(events) {
                    Ok(registered) => {
                        ready_tx.send(Ok(())).ok();
                        registered
                    }
                    Err(error) => {
                        ready_tx.send(Err(error)).ok();
                        return;
                    }
                };
                // SAFETY: an event the watch owns until this thread is joined.
                unsafe { WaitForSingleObject(stop.handle(), INFINITE) };
                // SAFETY: `client` is the notification client `register` registered with
                // this `enumerator`, on this thread; both are alive.
                let unregistered =
                    unsafe { enumerator.UnregisterEndpointNotificationCallback(&client) };
                if let Err(error) = unregistered {
                    log::warn!("unregistering the WASAPI device watch failed: {error}");
                }
            })
    }
    .map_err(|error| AudioError::thread("the WASAPI device watch", &error))?;
    let watch = WasapiWatch {
        stop,
        thread: Some(thread),
    };
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(watch)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(AudioError::Os {
            context: "starting the WASAPI device watch (its thread stopped)".into(),
            code: -1,
        }),
    }
}

fn register(events: EventSink) -> AudioResult<(IMMDeviceEnumerator, IMMNotificationClient)> {
    let enumerator = endpoint::enumerator()?;
    let client: IMMNotificationClient = Listener { events }.into();
    // SAFETY: a COM call on a live enumerator with a live client, unregistered before
    // either is released.
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
        .map_err(|error| os_error("watching audio endpoints", &error))?;
    Ok((enumerator, client))
}

struct WasapiWatch {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Watch for WasapiWatch {}

impl Drop for WasapiWatch {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::error!("the WASAPI device watch thread panicked");
        }
    }
}

/// The notification client. Windows calls it on its own threads; it only forwards.
#[implement(IMMNotificationClient)]
struct Listener {
    events: EventSink,
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows_core::Result<()> {
        (self.events)(DeviceEvent::DevicesChanged);
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows_core::Result<()> {
        (self.events)(DeviceEvent::DevicesChanged);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows_core::Result<()> {
        (self.events)(DeviceEvent::DevicesChanged);
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        _flow: EDataFlow,
        role: ERole,
        _id: &PCWSTR,
    ) -> windows_core::Result<()> {
        // Windows reports each role (console, multimedia, communications) of one change;
        // Nova opens the console default.
        if role == eConsole {
            (self.events)(DeviceEvent::DefaultDeviceChanged);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> windows_core::Result<()> {
        // Windows reports many properties, often; only a new mix format (rates) or name
        // changes what is listed.
        let listed = [PKEY_AudioEngine_DeviceFormat, PKEY_Device_FriendlyName];
        if listed
            .iter()
            .any(|listed| listed.fmtid == key.fmtid && listed.pid == key.pid)
        {
            (self.events)(DeviceEvent::DevicesChanged);
        }
        Ok(())
    }
}
