//! The AU parameter event listener: parameter changes from the unit's own editor or the
//! unit itself, queued for `poll`.

use super::*;

/// A parameter event from the unit's side: its own editor (`AUParameterSet`), or the unit
/// itself (`AUEventListenerNotify`, as clap-wrapper's AUs send their plugin's edits).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ParamEvent {
    Value(u32, f32),
    Gesture(u32, bool),
}

/// Parameter events kept between polls; more are dropped.
pub(super) const PARAM_EVENTS: usize = 4096;

pub(super) type ParamEvents = Mutex<VecDeque<ParamEvent>>;

/// Queues one event from the parameter listener (`AUEventListener`), into storage reserved
/// up front. The listener runs on a private serial dispatch queue: AudioToolbox only
/// delivers run-loop listeners on the main thread, and a host may poll from another. Events
/// arrive asynchronously, so `poll` lets callbacks already on the queue run first.
///
/// # Safety
///
/// `event` is null or an `AudioUnitEvent` valid for the call.
pub(super) unsafe fn param_event(events: &ParamEvents, event: *const AudioUnitEvent, value: f32) {
    // SAFETY: valid when not null, as the caller promises.
    let Some(event) = (unsafe { event.as_ref() }) else {
        return;
    };
    let id = event.mArgument.mID;
    let item = match event.mEventType {
        kind if kind == kAudioUnitEvent_ParameterValueChange => ParamEvent::Value(id, value),
        kind if kind == kAudioUnitEvent_BeginParameterChangeGesture => {
            ParamEvent::Gesture(id, true)
        }
        kind if kind == kAudioUnitEvent_EndParameterChangeGesture => ParamEvent::Gesture(id, false),
        _ => return,
    };
    let mut queue = events.lock().unwrap_or_else(|poison| poison.into_inner());
    if queue.len() < PARAM_EVENTS {
        queue.push_back(item);
    }
}

/// `AUEventListenerBlock`.
pub(super) type ListenerBlock = block2::RcBlock<dyn Fn(*mut c_void, *const c_void, u64, f32)>;

pub(super) unsafe extern "C" fn nothing(_: *mut c_void) {}

/// The parameter event listener and its dispatch queue.
pub(super) struct Listener {
    pub(super) listener: AUEventListenerRef,
    queue: DispatchQueue,
    _block: ListenerBlock,
}

impl Listener {
    pub(super) fn new(events: &ParamEvents) -> Option<Self> {
        let address = events as *const ParamEvents as usize;
        let block: ListenerBlock = block2::RcBlock::new(
            move |_object: *mut c_void, event: *const c_void, _time: u64, value: f32| {
                // SAFETY: the unit's boxed queue, which outlives the listener (disposed
                // and drained first when the unit goes), and AudioToolbox's event for
                // the call.
                unsafe {
                    if let Some(events) = (address as *const ParamEvents).as_ref() {
                        param_event(events, event as *const AudioUnitEvent, value);
                    }
                }
            },
        );
        // SAFETY: a fresh serial queue (null attributes), released in Drop.
        let queue = unsafe { dispatch_queue_create(c"nova.au.parameters".as_ptr(), ptr::null()) };
        if queue.is_null() {
            return None;
        }
        let mut listener = ptr::null_mut();
        let pointer: *const block2::Block<dyn Fn(*mut c_void, *const c_void, u64, f32)> = &*block;
        // SAFETY: the block and queue outlive the listener. No interval: every change is
        // delivered, none coalesced.
        let made = unsafe {
            AUEventListenerCreateWithDispatchQueue(
                &mut listener,
                0.0,
                0.0,
                queue,
                pointer as *const c_void,
            )
        };
        if made != 0 || listener.is_null() {
            log::debug!(
                target: "nova_plugin_host::au",
                "AUEventListenerCreateWithDispatchQueue failed with OSStatus {}",
                crate::os_status_text(made)
            );
            // SAFETY: made above, unused.
            unsafe { dispatch_release(queue) };
            return None;
        }
        Some(Self {
            listener,
            queue,
            _block: block,
        })
    }

    /// Waits for the callbacks already queued on the dispatch queue.
    pub(super) fn flush(&self) {
        // SAFETY: a live serial queue; the work item does nothing.
        unsafe { dispatch_sync_f(self.queue, ptr::null_mut(), nothing) };
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: made in `new`; once disposed no new callbacks are queued, and those
        // already queued run before the flush returns.
        unsafe { AUListenerDispose(self.listener) };
        self.flush();
        // SAFETY: the queue was created in `new` and is owned by this listener; the listener is
        // disposed and its callbacks flushed, so nothing uses the queue after this release.
        unsafe { dispatch_release(self.queue) };
    }
}
