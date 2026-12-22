//! Property listeners: devices coming and going, a stream's devices dying, overloads
//! and rate changes made by other apps, turned into [`DeviceEvent`]s.
//!
//! Each listener is a block that owns a reference to its [`ListenerContext`], so the
//! context lives for as long as CoreAudio holds, or is still running, any copy of the
//! block: nothing here depends on when removing a listener stops its calls.

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use objc2_core_audio::{
    AudioObjectAddPropertyListenerBlock, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, AudioObjectRemovePropertyListenerBlock,
    kAudioDeviceProcessorOverload, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyNominalSampleRate, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyScopeGlobal,
};

use super::property::{address, get, os_error};
use crate::{AudioResult, DeviceEvent, EventSink};

/// What the property listeners see.
pub(super) struct ListenerContext {
    events: EventSink,
    /// Set when the listeners are removed: a call still on its way delivers nothing.
    removed: AtomicBool,
    /// Overloads the device reported.
    pub(super) xruns: AtomicU64,
    /// The stream being watched; `None` for the system-wide watch.
    stream: Option<WatchedStream>,
}

/// What a stream's listeners compare the device against.
pub(super) struct WatchedStream {
    /// The rate the stream runs at.
    pub(super) sample_rate: u32,
    /// UIDs of the stream's devices, by object ID.
    pub(super) device_uids: Vec<(AudioObjectID, String)>,
}

type ListenerBlock = RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>;

/// Property listeners, removed on drop.
pub(super) struct Listeners {
    context: Arc<ListenerContext>,
    /// Serialises the notifications, off CoreAudio's own threads.
    queue: DispatchRetained<DispatchQueue>,
    registered: Vec<(AudioObjectID, AudioObjectPropertySelector, ListenerBlock)>,
}

// SAFETY: the blocks are never called from this side, only handed to CoreAudio and back
// for removal, and what they capture (the context) is `Send + Sync`.
unsafe impl Send for Listeners {}

impl Listeners {
    pub(super) fn new(
        events: EventSink,
        stream: Option<WatchedStream>,
        properties: Vec<(AudioObjectID, AudioObjectPropertySelector)>,
    ) -> AudioResult<Self> {
        let mut listeners = Self {
            context: Arc::new(ListenerContext {
                events,
                removed: AtomicBool::new(false),
                xruns: AtomicU64::new(0),
                stream,
            }),
            queue: DispatchQueue::new("com.freqlab.nova.audio-device.listeners", None),
            registered: Vec::new(),
        };
        for (object, selector) in properties {
            let block = listener_block(listeners.context.clone(), object);
            let mut address = address(selector, kAudioObjectPropertyScopeGlobal);
            // CoreAudio calls an overload listener synchronously from the IO thread, where
            // waiting on a queue would be a priority inversion: it is invoked directly
            // (no queue) and only adds to an atomic.
            let queue = (selector != kAudioDeviceProcessorOverload).then_some(&*listeners.queue);
            // SAFETY: `address` is live for the call, and CoreAudio copies the block,
            // which keeps the context it captured alive until its last call returns.
            let status = unsafe {
                AudioObjectAddPropertyListenerBlock(
                    object,
                    NonNull::from(&mut address),
                    queue,
                    RcBlock::as_ptr(&block),
                )
            };
            if status != 0 {
                return Err(os_error("listening to an audio device", status));
            }
            listeners.registered.push((object, selector, block));
        }
        Ok(listeners)
    }

    pub(super) fn context(&self) -> &ListenerContext {
        &self.context
    }
}

impl Drop for Listeners {
    fn drop(&mut self) {
        self.context.removed.store(true, Ordering::Release);
        for (object, selector, block) in &self.registered {
            let mut address = address(*selector, kAudioObjectPropertyScopeGlobal);
            let queue = (*selector != kAudioDeviceProcessorOverload).then_some(&*self.queue);
            // SAFETY: the object, address, queue and block `new` registered together.
            unsafe {
                AudioObjectRemovePropertyListenerBlock(
                    *object,
                    NonNull::from(&mut address),
                    queue,
                    RcBlock::as_ptr(block),
                )
            };
        }
    }
}

/// The block CoreAudio calls when a watched property of `object` changes.
fn listener_block(context: Arc<ListenerContext>, object: AudioObjectID) -> ListenerBlock {
    RcBlock::new(
        move |count: u32, addresses: NonNull<AudioObjectPropertyAddress>| {
            // SAFETY: CoreAudio passes `count` addresses, live for the call.
            let addresses =
                unsafe { std::slice::from_raw_parts(addresses.as_ptr(), count as usize) };
            // The sink has its own guard (`crate::guarded`); this one keeps a panic in the
            // listener's own code out of libdispatch.
            nova_format_runtime::guard("coreaudio property listener", (), || {
                property_changed(&context, object, addresses);
            });
        },
    )
}

fn property_changed(
    context: &ListenerContext,
    object: AudioObjectID,
    addresses: &[AudioObjectPropertyAddress],
) {
    if context.removed.load(Ordering::Acquire) {
        return;
    }
    for address in addresses {
        match address.mSelector {
            kAudioHardwarePropertyDevices => (context.events)(DeviceEvent::DevicesChanged),
            kAudioHardwarePropertyDefaultInputDevice
            | kAudioHardwarePropertyDefaultOutputDevice => {
                (context.events)(DeviceEvent::DefaultDeviceChanged)
            }
            kAudioDeviceProcessorOverload => {
                context.xruns.fetch_add(1, Ordering::Relaxed);
            }
            kAudioDevicePropertyDeviceIsAlive => {
                let alive = get::<u32>(
                    object,
                    kAudioDevicePropertyDeviceIsAlive,
                    kAudioObjectPropertyScopeGlobal,
                )
                .unwrap_or(0);
                if alive == 0 {
                    let uid = context
                        .stream
                        .iter()
                        .flat_map(|stream| &stream.device_uids)
                        .find(|(device, _)| *device == object)
                        .map_or_else(|| object.to_string(), |(_, uid)| uid.clone());
                    (context.events)(DeviceEvent::DeviceLost(uid));
                }
            }
            kAudioDevicePropertyNominalSampleRate => {
                let Some(stream) = &context.stream else {
                    continue;
                };
                let rate = get::<f64>(
                    object,
                    kAudioDevicePropertyNominalSampleRate,
                    kAudioObjectPropertyScopeGlobal,
                )
                .map_or(0, |rate| rate.round() as u32);
                if rate != 0 && rate != stream.sample_rate {
                    (context.events)(DeviceEvent::RestartNeeded(format!(
                        "the device's rate changed to {rate} Hz"
                    )));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use objc2_core_audio::kAudioObjectSystemObject;

    use super::*;

    fn context(events: EventSink) -> Arc<ListenerContext> {
        Arc::new(ListenerContext {
            events,
            removed: AtomicBool::new(false),
            xruns: AtomicU64::new(0),
            stream: None,
        })
    }

    fn call(block: &ListenerBlock, selector: AudioObjectPropertySelector) {
        let mut changed = address(selector, kAudioObjectPropertyScopeGlobal);
        block.call((1, NonNull::from(&mut changed)));
    }

    #[test]
    fn a_sink_that_panics_does_not_unwind_out_of_the_listener() {
        let context = context(Arc::new(|_| panic!("injected fault")));
        let block = listener_block(context.clone(), kAudioObjectSystemObject as AudioObjectID);
        call(&block, kAudioHardwarePropertyDevices);
        // Still usable afterwards: an overload is counted.
        call(&block, kAudioDeviceProcessorOverload);
        assert_eq!(context.xruns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_call_that_arrives_after_removal_delivers_nothing_and_outlives_the_owner() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events = seen.clone();
        let context = context(Arc::new(move |event| events.lock().unwrap().push(event)));
        let block = listener_block(context.clone(), kAudioObjectSystemObject as AudioObjectID);
        call(&block, kAudioHardwarePropertyDevices);
        context.removed.store(true, Ordering::Release);
        // The owner's reference goes; the block's own keeps the context alive.
        drop(context);
        call(&block, kAudioHardwarePropertyDefaultOutputDevice);
        assert_eq!(*seen.lock().unwrap(), vec![DeviceEvent::DevicesChanged]);
    }

    #[test]
    fn listeners_register_on_the_system_object_and_are_removed_on_drop() {
        let listeners = Listeners::new(
            Arc::new(|_| {}),
            None,
            vec![(
                kAudioObjectSystemObject as AudioObjectID,
                kAudioHardwarePropertyDevices,
            )],
        )
        .unwrap();
        assert_eq!(listeners.registered.len(), 1);
        drop(listeners);
    }
}
