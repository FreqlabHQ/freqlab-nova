//! What the host sends between renders, from any thread: parameter values, scheduled
//! parameters, MIDI and MusicDevice notes. Each lands in the pending queue.
//!
//! Hosts make these calls on their render thread too. Nothing here allocates or enters the
//! kernel, but the queue's spin lock is waited for (`[queue lock]`): while another thread
//! is inside it, copying events in or out, the caller spins until that thread is done
//! ([`SpinLock::lock`](nova_au_common::spin::SpinLock::lock)).

use std::sync::atomic::{AtomicU32, Ordering};

use super::Instance;
use crate::pending::HostEvent;
use crate::sys::*;

impl Instance {
    /// `AudioUnitGetParameter`. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `value` must be null or the host's writable float.
    pub(crate) unsafe fn get_parameter(
        &self,
        id: u32,
        scope: u32,
        element: u32,
        value: *mut f32,
    ) -> OSStatus {
        if value.is_null() {
            return PARAM_ERR;
        }
        if let Err(status) = self.check_parameter_scope(scope, element) {
            return status;
        }
        let table = self.engine.params();
        match table.get(id) {
            Some(param) => {
                // SAFETY: the host's writable float (the caller's guarantee), checked
                // non-null above.
                unsafe { *value = param.value() };
                NO_ERR
            }
            None => kAudioUnitErr_InvalidParameter,
        }
    }

    /// Parameters live on the global element; `AUBase` answers other scopes' elements
    /// without any.
    fn check_parameter_scope(&self, scope: u32, element: u32) -> Result<(), OSStatus> {
        match scope {
            kAudioUnitScope_Global if element == 0 => Ok(()),
            kAudioUnitScope_Global => Err(kAudioUnitErr_InvalidElement),
            kAudioUnitScope_Input | kAudioUnitScope_Output => Err(kAudioUnitErr_InvalidParameter),
            _ => Err(kAudioUnitErr_InvalidScope),
        }
    }

    /// `AudioUnitSetParameter`: the value reaches the plugin at `offset` in the next render,
    /// or by the next flush if none comes. It is kept as the plugin will hold it (clamped,
    /// and whole for a stepped parameter), so the host reads back that value. `[queue lock]`
    pub(crate) fn set_parameter(
        &self,
        id: u32,
        scope: u32,
        element: u32,
        value: f32,
        offset: u32,
    ) -> OSStatus {
        if !value.is_finite() {
            return kAudioUnitErr_InvalidParameterValue;
        }
        if let Err(status) = self.check_parameter_scope(scope, element) {
            return status;
        }
        let table = self.engine.params();
        let Some(param) = table.get(id) else {
            return kAudioUnitErr_InvalidParameter;
        };
        if param.is_retired() {
            return NO_ERR;
        }
        let value = param.quantize(value);
        param.set_value(value);
        self.engine
            .pending
            .lock()
            .push(HostEvent::Param { id, value, offset });
        self.engine.requests.flush.store(true, Ordering::Release);
        if table.bypass == Some(id) {
            self.engine
                .note_bypass(table.is_bypassing(f64::from(value)), self);
        }
        NO_ERR
    }

    /// `AudioUnitScheduleParameters`. `[queue lock]`
    ///
    /// # Safety
    ///
    /// `events` must be null or `count` parameter events, each with the member its type
    /// names filled in.
    pub(crate) unsafe fn schedule_parameters(
        &self,
        events: *const ParameterEvent,
        count: u32,
    ) -> OSStatus {
        if events.is_null() || count == 0 {
            return NO_ERR;
        }
        // SAFETY: `count` events (the caller's guarantee), checked non-null above.
        let events = unsafe { std::slice::from_raw_parts(events, count as usize) };
        let valid = events.iter().all(|event| {
            // SAFETY: the event's type says which member of the union the host filled
            // in (the caller's guarantee), and both members are plain numbers.
            unsafe {
                match event.event_type {
                    PARAMETER_EVENT_IMMEDIATE => event.values.immediate.value.is_finite(),
                    PARAMETER_EVENT_RAMPED => {
                        event.values.ramp.start_value.is_finite()
                            && event.values.ramp.end_value.is_finite()
                    }
                    _ => true,
                }
            }
        });
        if !valid {
            return kAudioUnitErr_InvalidParameterValue;
        }
        for event in events {
            // SAFETY: as above.
            unsafe {
                match event.event_type {
                    PARAMETER_EVENT_IMMEDIATE => {
                        let immediate = event.values.immediate;
                        self.set_parameter(
                            event.parameter,
                            event.scope,
                            event.element,
                            immediate.value,
                            immediate.buffer_offset,
                        );
                    }
                    PARAMETER_EVENT_RAMPED => {
                        let ramp = event.values.ramp;
                        let table = self.engine.params();
                        if self
                            .check_parameter_scope(event.scope, event.element)
                            .is_ok()
                            && let Some(param) = table.get(event.parameter)
                            && !param.is_retired()
                        {
                            self.engine.pending.lock().push(HostEvent::Ramp {
                                id: event.parameter,
                                start_offset: ramp.start_buffer_offset,
                                duration: ramp.duration_in_frames,
                                start: param.quantize(ramp.start_value),
                                end: param.quantize(ramp.end_value),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        NO_ERR
    }

    /// `MusicDeviceMIDIEvent`. `[queue lock]`
    pub(crate) fn midi_event(&self, status: u32, data1: u32, data2: u32, offset: u32) -> OSStatus {
        self.engine.pending.lock().push(HostEvent::Midi {
            data: [status as u8, data1 as u8, data2 as u8],
            offset: offset & SAMPLE_OFFSET_MASK,
        });
        NO_ERR
    }

    /// `MusicDeviceSysEx`: no offset, so at the start of the next render.
    ///
    /// # Safety
    ///
    /// `data` must be null or `length` readable bytes.
    pub(crate) unsafe fn sysex(&self, data: *const u8, length: u32) -> OSStatus {
        if data.is_null() || length == 0 {
            return NO_ERR;
        }
        // SAFETY: `length` readable bytes (the caller's guarantee), checked non-null
        // above.
        let bytes = unsafe { std::slice::from_raw_parts(data, length as usize) };
        self.engine.pending.lock().push_sysex(bytes, 0);
        NO_ERR
    }

    /// `MusicDeviceMIDIEventList`: MIDI 1.0 or 2.0 Universal MIDI Packets.
    /// `[queue lock]`
    ///
    /// # Safety
    ///
    /// `list` must be null or a live event list whose packets follow its header.
    pub(crate) unsafe fn midi_event_list(
        &self,
        offset: u32,
        list: *const MIDIEventList,
    ) -> OSStatus {
        if list.is_null() {
            return PARAM_ERR;
        }
        let mut pending = self.engine.pending.lock();
        // SAFETY: a live event list with its packets (the caller's guarantee), checked
        // non-null above.
        unsafe { crate::midi::queue_event_list(&mut pending, list, offset, self.engine.dialect) };
        NO_ERR
    }

    /// `MusicDeviceStartNote`: a note with its own ID, which embeds the key so
    /// `StopNote` finds it. `[queue lock]`
    ///
    /// # Safety
    ///
    /// `note_id_out` must be null or the host's writable note ID.
    pub(crate) unsafe fn start_note(
        &self,
        group: u32,
        note_id_out: *mut u32,
        offset: u32,
        pitch: f32,
        velocity: f32,
    ) -> OSStatus {
        if !self.initialized.load(Ordering::Acquire) {
            return kAudioUnitErr_Uninitialized;
        }
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let key = ((pitch + 0.5) as i32) & 0x7f;
        let note_id = (((COUNTER.fetch_add(1, Ordering::Relaxed) & 0x7fff) << 7) as i32) | key;
        if !note_id_out.is_null() {
            // SAFETY: the host's writable note ID (the caller's guarantee), checked
            // non-null above.
            unsafe { *note_id_out = note_id as u32 };
        }
        self.engine.pending.lock().push(HostEvent::StartNote {
            note_id,
            channel: (group & 0x0f) as i16,
            pitch,
            velocity,
            offset: offset & SAMPLE_OFFSET_MASK,
        });
        NO_ERR
    }

    /// `MusicDeviceStopNote`. `[queue lock]`
    pub(crate) fn stop_note(&self, group: u32, note_id: u32, offset: u32) -> OSStatus {
        if !self.initialized.load(Ordering::Acquire) {
            return kAudioUnitErr_Uninitialized;
        }
        self.engine.pending.lock().push(HostEvent::StopNote {
            note_id: note_id as i32,
            channel: (group & 0x0f) as i16,
            offset: offset & SAMPLE_OFFSET_MASK,
        });
        NO_ERR
    }
}
