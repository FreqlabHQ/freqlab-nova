//! MIDI-CI answered by the runtime ([`Dsp::MIDI_CI`](crate::Dsp::MIDI_CI)).
//!
//! The audio thread copies MIDI-CI SysEx from the host into `incoming`; the background
//! worker runs the [`Responder`] (which may allocate on its NAK and property paths) and
//! queues its replies in `outgoing`, profile changes in `profiles` and MIDI message report
//! requests in `reports`. The audio thread sends the replies at the start of its next
//! block and builds each report there from the [`MidiState`] it keeps, with a second
//! responder whose buffers were reserved up front, so nothing on the audio thread
//! allocates or locks.
//!
//! A property set changes the plugin data, which the main thread owns: the worker leaves
//! it in `pending_set` and reads no further until the main thread has applied and
//! answered it, so replies keep the order of their requests.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use nova_midi::ci::{self, Muid, Profile, ReportOut, ReportRequest, Responder};
use nova_midi::state::{MidiState, Protocol, Reported};
use nova_sync::SpscRing;
use parking_lot::Mutex;

use crate::midi::{MidiCi, PropertyHooks, PropertyStatus};
use crate::shared::sysex_queue::{MAX_EDITOR_SYSEX, SysExQueue};

/// Who takes a SysEx message from the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Not MIDI-CI, or MIDI-CI for another device: the DSP (a MIDI effect passes it on).
    Dsp,
    /// MIDI-CI addressed to this plugin: the runtime alone.
    Runtime,
    /// Broadcast MIDI-CI: the runtime answers, and the DSP sees it too.
    Both,
}

/// Where a host SysEx message goes, from its MIDI-CI header (universal non-real-time,
/// sub-ID 0x0D; the destination MUID is bytes 10..14 after the F0).
pub(crate) fn route(data: &[u8], muid: Muid) -> Route {
    if data.len() < 15 || data[0] != 0xf0 || data[1] != 0x7e || data[3] != 0x0d {
        return Route::Dsp;
    }
    let destination = data[10..14]
        .iter()
        .rev()
        .fold(0_u32, |value, byte| (value << 7) | u32::from(byte & 0x7f));
    if destination == Muid::BROADCAST.value() {
        Route::Both
    } else if destination == muid.value() {
        Route::Runtime
    } else {
        Route::Dsp
    }
}

fn responder(config: &MidiCi, muid: Muid, protocol: Protocol) -> Responder {
    let mut responder = Responder::new(muid, config.device, config.profiles)
        .with_product_instance_id(config.product_instance_id);
    if !config.properties.is_empty() {
        responder = responder
            .with_properties(&config.properties[..config.properties.len().min(MAX_CI_PROPERTIES)]);
    }
    if config.process_inquiry {
        responder.with_process_inquiry(protocol)
    } else {
        responder
    }
}

/// What property exchange reads and writes: the plugin's data and values.
pub(crate) trait CiState {
    fn params(&self) -> Vec<f32>;
    fn data(&self) -> crate::DataMap;
    /// `[main-thread]` Replaces the plugin data (saved, prepared for the DSP, shown to
    /// the editor) and marks the session changed.
    fn set_data(&self, data: crate::DataMap);
}

/// JSON with everything outside 7-bit ASCII escaped as `\uXXXX` (MIDI-CI property data
/// is 7-bit). Non-ASCII can only appear inside JSON strings, where the escape is valid.
fn ascii_json(json: &[u8]) -> Vec<u8> {
    if json.is_ascii() {
        return json.to_vec();
    }
    let text = String::from_utf8_lossy(json);
    let mut out = Vec::with_capacity(json.len() + 16);
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c as u8);
        } else {
            let mut units = [0_u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.extend_from_slice(format!("\\u{unit:04x}").as_bytes());
            }
        }
    }
    out
}

/// What a message leaves for the plugin's side once the responder has handled it.
enum Action {
    Nothing,
    Profile(Profile, bool),
    Report(ReportRequest),
    Details(ci::ProfileDetailsRequest, Profile, u8),
    /// A property read; `None` for a resource the plugin doesn't declare.
    Get(ci::PropertyRequest, Option<&'static str>),
    Set(ci::PropertyRequest, Option<&'static str>, Vec<u8>),
}

/// A property write on its way to the main thread.
struct PropertySet {
    request: ci::PropertyRequest,
    resource: &'static str,
    value: Vec<u8>,
}

/// How many properties a plugin can serve: one bit each in [`CiShared::notify`].
pub(crate) const MAX_CI_PROPERTIES: usize = u64::BITS as usize;

/// What the worker, the main thread and the audio thread share.
pub(crate) struct CiShared {
    config: MidiCi,
    hooks: PropertyHooks,
    /// Properties the DSP said changed (`Block::notify_midi_ci_property`), one bit each.
    pub(crate) notify: std::sync::atomic::AtomicU64,
    muid: Muid,
    protocol: Protocol,
    /// The worker's responder. The main thread reads profile states from it at
    /// activation and answers property sets with it.
    responder: Mutex<Responder>,
    pub(crate) incoming: SysExQueue,
    /// Replies for the audio thread. Pushed only with `responder` locked, which makes
    /// the worker and the main thread one producer.
    pub(crate) outgoing: SysExQueue,
    pub(crate) reports: SpscRing<ReportRequest>,
    /// Profile changes for the DSP. Pushed only with `responder` locked, like `outgoing`.
    pub(crate) profiles: SpscRing<(Profile, bool)>,
    /// Profile changes `profiles` had no room for. The DSP must hear each one (the
    /// responder has already switched it and said so, or a new DSP is told what is on):
    /// they wait here for the worker's next pass.
    profile_backlog: Mutex<VecDeque<(Profile, bool)>>,
    /// The property set the main thread has yet to apply.
    pending_set: Mutex<Option<PropertySet>>,
}

impl CiShared {
    /// `[main-thread]` A responder with a random MUID; reports in `protocol` (MIDI 2.0
    /// when the host takes it from the plugin).
    pub(crate) fn new(config: MidiCi, protocol: Protocol, hooks: PropertyHooks) -> Self {
        use std::hash::{BuildHasher, Hasher};
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let muid = Muid::from_random(random);
        Self {
            responder: Mutex::new(responder(&config, muid, protocol)),
            config,
            hooks,
            notify: std::sync::atomic::AtomicU64::new(0),
            muid,
            protocol,
            incoming: SysExQueue::new(true),
            outgoing: SysExQueue::new(true),
            reports: SpscRing::new(16),
            profiles: SpscRing::new(64),
            profile_backlog: Mutex::default(),
            pending_set: Mutex::default(),
        }
    }

    pub(crate) fn muid(&self) -> Muid {
        self.muid
    }

    /// `[main-thread]` Tells a new DSP about every profile that is on. What `profiles` has
    /// no room for waits in the backlog for the worker's next pass.
    pub(crate) fn announce_profiles(&self) {
        // Locked while queueing, so the worker and the main thread are one producer.
        let responder = self.responder.lock();
        self.profile_backlog.lock().extend(
            self.config
                .profiles
                .iter()
                .filter(|&&profile| responder.is_enabled(profile))
                .map(|&profile| (profile, true)),
        );
        self.deliver_profiles();
    }

    /// Whether a property set is waiting for [`apply_set`](Self::apply_set) on the main
    /// thread.
    pub(crate) fn set_waiting(&self) -> bool {
        self.pending_set.lock().is_some()
    }

    /// `[background-thread]` Answers what the audio thread received, up to a property set
    /// (the rest waits until the main thread has applied it). Returns true when something
    /// was queued for the audio thread (the host should wake a sleeping plugin).
    pub(crate) fn respond(&self, state: &dyn CiState) -> bool {
        let mut responder = self.responder.lock();
        let mut input = Vec::with_capacity(MAX_EDITOR_SYSEX);
        let mut out = Vec::new();
        let mut refused = 0;
        let mut queued = self.deliver_profiles();
        while !self.set_waiting()
            && let Some(length) = self.incoming.pop_into(&mut input)
        {
            if length > 0 {
                out.clear();
                let action = self.action_for(&mut responder, &input, &mut out);
                queued |= self.perform(action, &mut responder, state, &mut out, &mut refused);
                queued |= self.queue_replies(&out, &mut refused);
            }
            input.clear();
        }
        queued |= self.notify_changed(&mut responder, state, &mut out, &mut refused);
        warn_refused(refused);
        queued
    }

    /// `[main-thread]` Applies the waiting property set to the plugin data through the
    /// plugin's hook, answers it and tells the resource's subscribers. Returns true when
    /// there was one (the worker can read on, and the audio thread has a reply to send).
    pub(crate) fn apply_set(&self, state: &dyn CiState) -> bool {
        // Locked before the set is taken, so the worker can't answer a later message
        // between the two.
        let mut responder = self.responder.lock();
        let Some(set) = self.pending_set.lock().take() else {
            return false;
        };
        let mut out = Vec::new();
        let before = state.data();
        let mut data = before.clone();
        match (self.hooks.set)(set.resource, &set.value, &mut data) {
            Ok(()) => {
                if data != before {
                    state.set_data(data);
                }
                responder.reply_set(set.request, PropertyStatus::OK, &mut out);
                if responder.subscribers(set.resource) > 0
                    && let Ok(value) = self.get(set.resource, state)
                {
                    responder.notify(set.resource, &value, &mut out);
                }
            }
            Err(status) => responder.reply_set(set.request, status, &mut out),
        }
        let mut refused = 0;
        self.queue_replies(&out, &mut refused);
        warn_refused(refused);
        true
    }

    /// `[main-thread or background-thread]` Queues the profile changes still waiting,
    /// oldest first, as far as there is room. True when one was queued. Called with
    /// `responder` locked.
    fn deliver_profiles(&self) -> bool {
        let mut backlog = self.profile_backlog.lock();
        let mut delivered = false;
        while let Some(&change) = backlog.front() {
            if !self.profiles.push(change) {
                break;
            }
            backlog.pop_front();
            delivered = true;
        }
        delivered
    }

    /// `[background-thread]` Lets the responder answer `message` into `out` as far as it
    /// can alone, and returns what is left for the plugin's side. Owned, so the borrow of
    /// `message` ends before a hook's reply is written.
    fn action_for(&self, responder: &mut Responder, message: &[u8], out: &mut Vec<u8>) -> Action {
        let properties = self.config.properties;
        let resource_of = |name: &str| properties.iter().copied().find(|known| *known == name);
        match responder.handle(message, out) {
            Some(ci::ResponderEvent::ProfileChanged { profile, enabled }) => {
                Action::Profile(profile, enabled)
            }
            Some(ci::ResponderEvent::MidiReport(request)) => Action::Report(request),
            Some(ci::ResponderEvent::ProfileDetails {
                request,
                profile,
                target,
            }) => Action::Details(request, profile, target),
            Some(ci::ResponderEvent::PropertyGet { request, resource }) => {
                Action::Get(request, resource_of(resource))
            }
            Some(ci::ResponderEvent::PropertySet {
                request,
                resource,
                data,
            }) => Action::Set(request, resource_of(resource), data.to_vec()),
            _ => Action::Nothing,
        }
    }

    /// `[background-thread]` Carries out `action`: queues profile changes and report
    /// requests for the audio thread, leaves a property set for the main thread, and writes
    /// the replies that need a hook into `out`. True when something was queued; a report
    /// request the queue has no room for adds to `refused`.
    fn perform(
        &self,
        action: Action,
        responder: &mut Responder,
        state: &dyn CiState,
        out: &mut Vec<u8>,
        refused: &mut u32,
    ) -> bool {
        match action {
            Action::Nothing => false,
            Action::Profile(profile, enabled) => {
                self.profile_backlog.lock().push_back((profile, enabled));
                self.deliver_profiles()
            }
            Action::Report(request) => {
                let queued = self.reports.push(request);
                *refused += u32::from(!queued);
                queued
            }
            Action::Details(request, profile, target) => {
                let details = (self.hooks.details)(profile, target);
                responder.reply_profile_details(request, &details, out);
                false
            }
            Action::Get(request, resource) => {
                match resource
                    .ok_or(PropertyStatus::NOT_FOUND)
                    .and_then(|resource| self.get(resource, state))
                {
                    Ok(value) => responder.reply_get(request, PropertyStatus::OK, &value, out),
                    Err(status) => responder.reply_get(request, status, &[], out),
                }
                false
            }
            Action::Set(request, None, _) => {
                responder.reply_set(request, PropertyStatus::NOT_FOUND, out);
                false
            }
            Action::Set(request, Some(resource), value) => {
                *self.pending_set.lock() = Some(PropertySet {
                    request,
                    resource,
                    value,
                });
                false
            }
        }
    }

    /// `[background-thread]` Properties the DSP said changed: their new value to each
    /// subscriber. True when a message was queued.
    fn notify_changed(
        &self,
        responder: &mut Responder,
        state: &dyn CiState,
        out: &mut Vec<u8>,
        refused: &mut u32,
    ) -> bool {
        let changed = self.notify.swap(0, Ordering::AcqRel);
        if changed == 0 {
            return false;
        }
        out.clear();
        let properties = self.config.properties.iter();
        for (index, resource) in properties.enumerate().take(MAX_CI_PROPERTIES) {
            if changed & (1 << index) != 0
                && responder.subscribers(resource) > 0
                && let Ok(value) = self.get(resource, state)
            {
                responder.notify(resource, &value, out);
            }
        }
        self.queue_replies(out, refused)
    }

    /// Queues each message in `replies` for the audio thread, with the responder locked;
    /// true when one was queued. Those the queue has no room for add to `refused`.
    fn queue_replies(&self, replies: &[u8], refused: &mut u32) -> bool {
        let mut queued = false;
        for message in ci::split(replies) {
            let pushed = self.outgoing.push(message);
            *refused += u32::from(!pushed);
            queued |= pushed;
        }
        queued
    }

    /// A property's value from the DSP's hook, 7-bit.
    fn get(&self, resource: &str, state: &dyn CiState) -> Result<Vec<u8>, PropertyStatus> {
        let data = state.data();
        let params = state.params();
        let context = crate::midi::PropertyContext {
            data: &data,
            params: &params,
        };
        (self.hooks.get)(resource, &context).map(|value| ascii_json(&value))
    }
}

/// Says that replies were dropped, at most once a pass. The audio thread counts its own
/// backlog's drops.
fn warn_refused(refused: u32) {
    if refused > 0 {
        log::warn!(
            "MIDI-CI: {refused} replies were dropped; the queue to the audio thread is full"
        );
    }
}

/// Report and reply messages one processor can hold waiting to go out.
const PENDING: usize = 8192;
/// Bytes of replies waiting to go out.
const PENDING_BYTES: usize = 64 * 1024;
/// Slots of `PENDING` that report MIDI leaves free for SysEx.
const SYSEX_RESERVE: usize = 64;

/// The audio thread's side, one per processor. What the worker queued goes out through
/// `pending`, a few blocks' worth at a time if the host's output can't take it at once,
/// in order; nothing new starts until all of it is out, so a report's MIDI is never
/// interleaved with another reply.
pub(crate) struct CiProcessor {
    pub(crate) state: MidiState,
    reporter: Responder,
    pending: Vec<Pending>,
    pool: Vec<u8>,
    sent: usize,
    scratch: Vec<u8>,
    /// Messages the backlog had no room for, since the processor last looked.
    pub(crate) dropped: u32,
}

#[derive(Clone, Copy)]
enum Pending {
    SysEx { start: u32, len: u32 },
    Midi(Reported),
}

impl CiProcessor {
    /// `[main-thread]` Allocates everything the audio thread will need.
    pub(crate) fn new(shared: &CiShared) -> Self {
        Self {
            state: MidiState::new(0),
            reporter: responder(&shared.config, shared.muid, shared.protocol),
            pending: Vec::with_capacity(PENDING),
            pool: Vec::with_capacity(PENDING_BYTES),
            sent: 0,
            scratch: Vec::with_capacity(MAX_EDITOR_SYSEX),
            dropped: 0,
        }
    }

    /// False when the backlog is full (the message is lost; the caller counts it).
    fn queue_sysex(pending: &mut Vec<Pending>, pool: &mut Vec<u8>, bytes: &[u8]) -> bool {
        if pending.len() >= PENDING || pool.len() + bytes.len() > PENDING_BYTES {
            return false;
        }
        pending.push(Pending::SysEx {
            start: pool.len() as u32,
            len: bytes.len() as u32,
        });
        pool.extend_from_slice(bytes);
        true
    }

    /// `[audio-thread]` Profile changes to `profile`; then what is waiting, in order, to
    /// `emit` until it returns false (the block's output is full: the rest goes out in the
    /// next blocks). Replies come first, then reports (the reply, the report's MIDI, the
    /// end). Never allocates.
    pub(crate) fn drain(
        &mut self,
        shared: &CiShared,
        mut emit: impl FnMut(CiOut<'_>) -> bool,
        mut profile: impl FnMut(Profile, bool),
    ) {
        while let Some((changed, enabled)) = shared.profiles.pop() {
            profile(changed, enabled);
        }
        if self.sent == self.pending.len() {
            self.pending.clear();
            self.pool.clear();
            self.sent = 0;
            let (pending, pool, dropped) = (&mut self.pending, &mut self.pool, &mut self.dropped);
            while let Some(length) = shared.outgoing.pop_into(&mut self.scratch) {
                // A zero length is a reply too long for the scratch: lost as well.
                if length == 0 || !Self::queue_sysex(pending, pool, &self.scratch) {
                    *dropped += 1;
                }
                self.scratch.clear();
            }
            while let Some(request) = shared.reports.pop() {
                self.reporter.midi_report(request, &self.state, |out| {
                    let queued = match out {
                        ReportOut::SysEx(bytes) => Self::queue_sysex(pending, pool, bytes),
                        // MIDI leaves the last slots to SysEx: a report's end must
                        // follow its MIDI.
                        ReportOut::Midi(message) => {
                            let room = pending.len() < PENDING - SYSEX_RESERVE;
                            if room {
                                pending.push(Pending::Midi(message));
                            }
                            room
                        }
                    };
                    *dropped += u32::from(!queued);
                });
            }
        }
        while let Some(&item) = self.pending.get(self.sent) {
            let out = match item {
                Pending::SysEx { start, len } => {
                    CiOut::SysEx(&self.pool[start as usize..(start + len) as usize])
                }
                Pending::Midi(message) => CiOut::Midi(message),
            };
            if !emit(out) {
                break;
            }
            self.sent += 1;
        }
    }
}

/// One thing to send to the host, in order.
pub(crate) enum CiOut<'a> {
    SysEx(&'a [u8]),
    Midi(Reported),
}

#[cfg(test)]
pub(crate) mod tests;
