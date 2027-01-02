//! Host behaviours the VST3 backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. Code that works around a host goes through an entry here rather than checking
//! for the host itself.

use std::sync::atomic::{AtomicBool, Ordering};

use nova_format_runtime::MAX_STATE_BYTES;
use nova_plugin_api::{GuiSize, HostFamily, TrackInfo};
use vst3::Steinberg::Vst::RestartFlags_::{
    kIoChanged, kLatencyChanged, kParamTitlesChanged, kParamValuesChanged,
};
use vst3::Steinberg::Vst::{IComponentHandler, IComponentHandlerTrait, IHostApplication};
use vst3::Steinberg::{FUnknown, IBStream, IBStreamTrait, int32, kResultFalse, kResultOk};
use vst3::{ComPtr, ComRef};

use crate::instance::{NO_PRESET_REQUEST, Requests};
use crate::params::Param;

/// **Ableton Live sends stale parameter values after a state load** (Live 11.3 to 12.3).
/// With the first block after `setState` Live sends the values it knew before the load back
/// into the plugin, undoing it, and a duplicated rack copies the stale ones. Ableton's
/// guidance for telling Live a load's values is `restartComponent(kParamValuesChanged)`
/// once the processor has them, and it warns that a `performEdit` per parameter makes Live
/// lag and its CPU spike. So after a load in Live the values restart goes again from the
/// next idle tick, outside `setState`; the first block after the load drops each change that
/// puts a parameter the load changed back to its old value ([`StaleValues`]); and only those
/// parameters are edited in the host (`beginEdit`, `performEdit`, `endEdit`) at the next
/// idle tick, so Live learns them. A Live that sends nothing stale gets no edits, so no lag,
/// undo steps or modified Set. Other hosts get the values restart only.
///
/// Sources: clap-wrapper #303 (<https://github.com/free-audio/clap-wrapper/issues/303>,
/// still open); Ableton, "Lag/CPU spikes when changing presets in VST3 plugins"
/// (<https://ableton.github.io/plugins/vst3-preset-recall-lag>). Not verified in Live.
/// Remove once Live keeps the values a plugin restores. Tests:
/// `quirks::tests::live_guards_a_load_against_the_values_it_knew_before`,
/// `tests::hosts::a_stale_value_after_a_load_is_dropped_and_edited_in_the_host`.
pub(crate) fn guards_a_load_against_stale_values(host: HostFamily) -> bool {
    host == HostFamily::AbletonLive
}

/// The values a state load changed, as they were before it, for the first block after the
/// load ([`guards_a_load_against_stale_values`]). Sorted by ID.
#[derive(Debug, Default)]
pub(crate) struct StaleValues(Vec<(u32, f64)>);

impl StaleValues {
    /// The parameters whose normalised value differs between `before` and `after`, with
    /// the value before.
    pub(crate) fn between(before: &[(u32, f64)], after: &[(u32, f64)]) -> Self {
        let mut stale: Vec<(u32, f64)> = before
            .iter()
            .filter(|(id, old)| {
                after
                    .iter()
                    .find(|(known, _)| known == id)
                    .is_some_and(|(_, new)| (old - new).abs() > STALE_TOLERANCE)
            })
            .copied()
            .collect();
        stale.sort_by_key(|&(id, _)| id);
        Self(stale)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `value` for `id` is the value the load replaced. `[realtime-safe]`
    pub(crate) fn is_stale(&self, id: u32, value: f64) -> bool {
        self.0
            .binary_search_by_key(&id, |&(id, _)| id)
            .is_ok_and(|at| (self.0[at].1 - value).abs() <= STALE_TOLERANCE)
    }
}

/// How far apart two normalised values may be and be one value: hosts may pass values
/// through single precision.
const STALE_TOLERANCE: f64 = 1e-6;

/// **Some hosts don't call `onSize` after the plugin's own `resizeView`** (Wavelab and
/// REAPER on macOS; Wavelab, Live and Bitwig on Windows): the host window grows but the
/// editor would stay at its old size. The view counts the host's `onSize` calls from the
/// moment it asks for a size; when `resizeView` succeeds and none arrived, the view
/// applies the size itself. The check is on the call, not the host's name: a host that did
/// call `onSize` already set the size.
///
/// Source: another VST3 implementation's `resizeHostWindow`, which matches host names
/// instead. Remove once those hosts follow `resizeView` with `onSize`, as the SDK's
/// `IPlugFrame` documentation describes.
/// Test: `quirks::tests::a_resize_the_host_did_not_size_is_applied_by_the_view`.
#[derive(Debug, Default)]
pub(crate) struct HostSizing {
    on_size_calls: u32,
}

impl HostSizing {
    /// The plugin is about to ask the host for a size.
    pub(crate) fn resize_begins(&mut self) {
        self.on_size_calls = 0;
    }

    /// The host called `onSize`.
    pub(crate) fn host_sized(&mut self) {
        self.on_size_calls = self.on_size_calls.saturating_add(1);
    }

    /// `resizeView` succeeded: whether the view must apply the size because the host
    /// did not.
    pub(crate) fn view_applies_the_size(&self) -> bool {
        self.on_size_calls == 0
    }
}

/// **Some hosts attach the view before asking its size.** The rectangle the view knows is
/// then empty, and adjusting an empty size would open the editor at its smallest allowed
/// one. An empty rectangle is replaced by the plugin's own size before the adjustment.
///
/// Source: Nova's patch to clap-wrapper's `WrappedView::attached`
/// (`vendor/clap_wrapper_builder`), whose behaviour this view keeps; which hosts attach
/// first was not recorded. Stays: the SDK does not order `getSize` before `attached`. Test:
/// `quirks::tests::a_view_attached_before_its_size_was_asked_opens_at_the_plugins_size`.
pub(crate) fn size_at_attach(known: GuiSize, plugins: impl FnOnce() -> Option<GuiSize>) -> GuiSize {
    if known.width == 0 || known.height == 0 {
        plugins().unwrap_or(known)
    } else {
        known
    }
}

/// **A host that passes no context to `initialize` must not take the plugin down.** The
/// context is mandatory, but hosts and test tools pass null, or an object that is not an
/// `IHostApplication`: the plugin then runs with no host name and no message factory.
///
/// Source: clap-wrapper commit a10964c
/// (<https://github.com/free-audio/clap-wrapper/commit/a10964c>). Stays: it costs nothing
/// for a conforming host. Test:
/// `quirks::tests::a_null_or_foreign_host_context_is_no_host_application`.
///
/// # Safety
///
/// `context` must be null or a live COM object for the call.
pub(crate) unsafe fn host_application(context: *mut FUnknown) -> Option<ComPtr<IHostApplication>> {
    // SAFETY: guaranteed by the caller; `from_raw` answers `None` for null.
    unsafe { ComRef::from_raw(context) }.and_then(|context| context.cast::<IHostApplication>())
}

/// **Hosts deadlock or drop the change when `restartComponent` is called from inside
/// `setActive`** (a latency that changed with the activation, a port rescan the plugin
/// asks for while it is being deactivated). Whatever the host must hear because of a
/// `setActive` call is recorded and sent from the next idle tick, after the call returned.
/// Only the announcement waits: a bus change is in the bus model before `setActive(false)`
/// returns.
///
/// Source: clap-wrapper #418 (<https://github.com/free-audio/clap-wrapper/issues/418>).
/// Stays: the idle tick is on the UI thread and outside every host call, which is right for
/// all hosts. Tests:
/// `tests::a_latency_change_at_activation_reaches_the_host_after_set_active_returned`,
/// `tests::a_bus_change_made_during_deactivation_is_in_place_when_set_active_returns`.
pub(crate) fn announce_after_set_active(request: &AtomicBool) {
    request.store(true, Ordering::Release);
}

/// **FL Studio and some offline bounces send blocks longer than `setupProcessing`
/// allowed.** The plugin's buffers are sized for the maximum it was told, so a longer
/// block is rendered as consecutive chunks of at most that size, each `(start, len)`.
///
/// Source: another VST3 implementation, which renders oversized blocks the same way.
/// Remove once hosts keep to `maxSamplesPerBlock`. Test:
/// `quirks::tests::an_oversized_block_is_cut_to_prepared_chunks`.
pub(crate) fn prepared_chunks(
    frames: usize,
    max_block: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let max_block = max_block.max(1);
    (0..frames)
        .step_by(max_block)
        .map(move |start| (start, (frames - start).min(max_block)))
}

/// **On Linux a plugin without an open editor has no run loop.** The host's `IRunLoop`
/// comes with the editor's `IPlugFrame`, so until a view exists nothing ticks: edits,
/// restarts and the plugin's main-thread callbacks would wait for the editor. The
/// controller runs the idle tick from the host's own `getParameterCount` calls, which
/// hosts make on the UI thread and often.
///
/// Source: clap-wrapper #528 (<https://github.com/free-audio/clap-wrapper/issues/528>:
/// requests must not wait for an editor). Remove once hosts offer `IRunLoop` from the host
/// context, so a timer can be registered without a view. Test:
/// `quirks::tests::host_calls_tick_only_on_linux_without_a_view`.
pub(crate) fn idle_rides_host_calls(has_view: bool) -> bool {
    cfg!(target_os = "linux") && !has_view
}

/// **Ableton Live ignores `kParamTitlesChanged` sent from inside `setState`**: a plugin
/// whose parameter names follow its state (a rack whose macros are named after the plugin
/// it hosts) keeps the names Live last read, after a project load. A title change asked for
/// during a state load is sent from the next idle tick, after `setState` has returned; the
/// values part goes at once. Every host gets this: the titles arrive one tick (about 30 ms)
/// later, which no host minds. Returns the flags to send now and those to send later.
///
/// Source: Steinberg forum, "restartComponent kParamTitlesChanged during session recall"
/// (<https://forums.steinberg.net/t/restartcomponent-kparamtitleschanged-during-session-recall/1001494>,
/// 2025). Not verified in Live. Remove once Live honours a title change from inside
/// `setState`. Test:
/// `quirks::tests::titles_asked_for_during_a_state_load_wait_for_it_to_return`.
pub(crate) fn titles_wait_for_the_state_load(flags: int32, restoring: bool) -> (int32, int32) {
    let titles = kParamTitlesChanged as int32;
    if restoring && flags & titles != 0 {
        (flags & !titles, titles | kParamValuesChanged as int32)
    } else {
        (flags, 0)
    }
}

/// **Ableton Live 10 crashed when `kLatencyChanged` came in one `restartComponent` call
/// with `kParamTitlesChanged`.** Latency (and I/O) changes are sent in a call of their own,
/// before the rest. Returns the calls to make, in order; zero flags mean no call.
///
/// Source: a developer forum thread, "setLatencySamples crashes Ableton Live 10 VST3".
/// Unverified here. Stays: one call per kind of change is valid for every host. Test:
/// `quirks::tests::a_latency_change_is_its_own_restart`.
pub(crate) fn latency_restarts_alone(flags: int32) -> [int32; 2] {
    let alone = (kLatencyChanged | kIoChanged) as int32;
    [flags & alone, flags & !alone]
}

/// **Studio One reads the latency while inactive** and renders offline without asking
/// again. `getLatencySamples` while inactive answers the last activation's latency, and a
/// host that asked then is told (`kLatencyChanged`) at the next activation, when the real
/// figure is known. The tail is remembered the same way.
///
/// Source: inherited notes, observed in Studio One 6 offline renders. Stays: the SDK allows
/// the call while inactive. Tests: `checkTailWhileInactive` (vst3_wrapper.cpp),
/// `quirks::tests::a_host_that_asked_the_latency_while_inactive_is_told_at_activation`.
#[derive(Debug, Default)]
pub(crate) struct ReportedLatency {
    last: u32,
    asked_while_inactive: bool,
}

impl ReportedLatency {
    /// The answer to a host asking while inactive.
    pub(crate) fn while_inactive(&mut self) -> u32 {
        self.asked_while_inactive = true;
        self.last
    }

    /// The answer to a host asking while active, given the plugin's figure.
    pub(crate) fn while_active(&mut self, latency: u32) -> u32 {
        self.asked_while_inactive = false;
        self.last = latency;
        latency
    }

    /// The plugin was activated with `latency`: whether the host must be told, because
    /// it asked while the plugin could not say.
    pub(crate) fn activated(&mut self, latency: u32) -> bool {
        self.last = latency;
        std::mem::take(&mut self.asked_while_inactive)
    }
}

/// **Cubase reads the controller's value while it handles `performEdit`**, and misbehaves
/// when the controller still answers the old one. Every edit the plugin makes sets the
/// controller's value first, then calls `performEdit`.
///
/// Source: another VST3 implementation's `paramChanged`, which sets the value first for
/// Cubase. Stays: answering the new value during the call is right for every host. Test:
/// `quirks::tests::the_host_reads_the_new_value_during_perform_edit`.
///
/// # Safety
///
/// `handler` must be the host's component handler, called on the UI thread.
pub(crate) unsafe fn perform_edit(
    handler: &ComPtr<IComponentHandler>,
    param: &Param,
    normalized: f64,
) {
    param.set_normalized(normalized);
    // SAFETY: guaranteed by the caller.
    unsafe { handler.performEdit(param.id, normalized) };
}

/// **Cubase sends the program-list parameter every block**, including the value of the
/// preset a project was saved with, right after `setState` and before the plugin can
/// `performEdit` the selector to the state it restored: taken as a program change it would
/// load the factory preset over the project's state. In Cubase and the hosts built on its
/// engine (its bridge, Nuendo, Dorico, VST Live), a state load leaves
/// [`ADOPT_REPLAYED_SELECTOR`] as the pending preset request, and the next selector value
/// names the preset the state came from: adopted, not loaded. Other hosts send the selector
/// only when the user picks a program, so there the next one loads.
///
/// Source: clap-wrapper's `setState` comment (Cubase 12 and 13,
/// `vendor/clap_wrapper_builder/clap-wrapper/src/wrapasvst3.cpp`); Dorico and VST Live
/// share Cubase's engine, not verified there. Stays while Cubase replays the selector.
/// Test: `checkPresetLoadReachesHost` (vst3_wrapper.cpp),
/// `quirks::tests::only_cubases_engine_has_its_replayed_selector_adopted` and
/// `instance::presets::tests::a_program_change_after_a_load_loads_in_other_hosts`.
pub(crate) fn preset_request_after_a_load(host: HostFamily) -> i64 {
    match host {
        HostFamily::SteinbergCubase
        | HostFamily::SteinbergCubaseBridged
        | HostFamily::SteinbergNuendo
        | HostFamily::SteinbergDorico
        | HostFamily::SteinbergVstLive => ADOPT_REPLAYED_SELECTOR,
        _ => NO_PRESET_REQUEST,
    }
}

/// Whether the pending preset request is the one a load leaves in Cubase
/// ([`preset_request_after_a_load`]).
pub(crate) fn adopts_selector_after_a_load(request: i64) -> bool {
    request == ADOPT_REPLAYED_SELECTOR
}

/// The pending preset request a state load leaves in Cubase
/// ([`preset_request_after_a_load`]); requests for presets are their indices, so never
/// negative.
const ADOPT_REPLAYED_SELECTOR: i64 = -2;

/// **Live lists a VST3's parameters in index order.** Live's device panel shows every
/// parameter of a plugin with up to 64 (and an empty panel, for the user to configure,
/// above that), in the order the plugin lists them, and controllers that bank the panel
/// eight at a time (Push) follow it. So the parameters of the plugin's remote-control pages
/// are listed first, in page order, and the rest after them in the plugin's order. IDs
/// don't change, only indices, so automation and saved sessions are unaffected.
///
/// Source: the Live 12 manual, "Using Plug-Ins"
/// (<https://www.ableton.com/en/live-manual/12/using-plug-ins/>). Stays: index order is the
/// only order VST3 gives a host. Tests: `quirks::tests::paged_parameters_come_first`,
/// `params::tests::remote_pages_come_first_without_changing_ids_or_units`.
pub(crate) fn list_pages_first<T>(params: &mut [T], page_order: &[u32], id: impl Fn(&T) -> u32) {
    let rank = |param: &T| {
        let id = id(param);
        page_order
            .iter()
            .position(|&paged| paged == id)
            .unwrap_or(usize::MAX)
    };
    // Stable: unpaged parameters keep the plugin's order.
    params.sort_by_key(rank);
}

/// **Hosts hand state streams over in their own shapes.** Bitwig prepends its own header and
/// hands the stream positioned after it; Wavelab answers the last short read with
/// `kResultFalse` and the bytes; some hosts fail `tell` and `seek`. State is read from wherever
/// the stream is until it gives no more, without seeking, keeping what arrived before an
/// error. A stream that gives more than [`MAX_STATE_BYTES`] is refused, as in every
/// backend: nothing says how long a stream is, so a corrupt or endless one would otherwise
/// be read until memory ran out.
///
/// Source: another framework's notes on Bitwig's preset header, and another VST3
/// implementation's `readFromMemoryStream` (Wavelab). Stays: the SDK allows each. Tests:
/// `quirks::tests::a_short_last_read_with_kresultfalse_keeps_its_bytes`,
/// `quirks::tests::a_stream_past_the_state_limit_is_refused`.
///
/// # Safety
///
/// `stream` must be null or a valid `IBStream` for the call.
pub(crate) unsafe fn read_state_stream(stream: *mut IBStream) -> Option<Vec<u8>> {
    // SAFETY: guaranteed by the caller.
    let stream = unsafe { ComRef::from_raw(stream) }?;
    let mut bytes = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        let mut read: int32 = 0;
        // SAFETY: `chunk` is writable for its length.
        let result =
            unsafe { stream.read(chunk.as_mut_ptr().cast(), chunk.len() as int32, &mut read) };
        let read = read.clamp(0, chunk.len() as int32) as usize;
        if bytes.len() + read > MAX_STATE_BYTES {
            log::warn!(
                "vst3 state: the host stream holds more than {MAX_STATE_BYTES} bytes; refused"
            );
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if result != kResultOk && result != kResultFalse {
            if bytes.is_empty() {
                return None;
            }
            log::warn!(
                "vst3 state: the host stream failed after {} bytes; using them",
                bytes.len()
            );
            break;
        }
        if read == 0 || result == kResultFalse {
            break;
        }
    }
    Some(bytes)
}

/// **Studio One and Cubase process with channel counts the plugin didn't agree to.**
/// Studio One (5.5, 6) keeps a stereo plugin on a mono track at one channel per bus after
/// the plugin refused that arrangement, and never asks `getBusArrangements` again; Cubase
/// keeps a side-chain at its default width whatever the track. A bus of another width
/// would otherwise fall silent. The channels the host's bus and the plugin's port have in
/// common are bound; the port's others read silence (inputs) or go to scratch (outputs);
/// the host's other output channels are cleared. Logged once per direction.
///
/// Source: developer forum threads, "No audio on Studio One with VST3" and "Sidechain fixed
/// to default channel set in Cubase"; another VST3 implementation processes whenever each
/// plugin channel has a host channel. Stays: hosts may call `process` with any channel
/// count. Tests: `quirks::tests::the_channels_in_common_are_the_fewer`,
/// `tests::hosts::a_bus_of_another_width_plays_on_the_channels_in_common`.
pub(crate) fn channels_in_common(host: usize, port: usize) -> usize {
    host.min(port)
}

/// **Hosts that never call `setProcessing(true)` would get silence.** The SDK asks hosts to
/// call it after `setActive(true)`, but nothing checks that they do, and the failure is
/// silence with no error. A `process` call after an activation the host followed with no
/// `setProcessing` at all stands for `setProcessing(true)`, logged once; an explicit
/// `setProcessing(false)` still stops processing. Answers whether this call implied it.
///
/// Source: other VST3 implementations process without it. Stays: it costs nothing for a
/// host that calls it. Tests: `quirks::tests::only_a_host_silent_since_activation_has_processing_implied`,
/// `tests::hosts::a_host_that_never_calls_set_processing_is_processed`.
pub(crate) fn process_implies_set_processing(requests: &Requests) -> bool {
    if requests.processing_told.load(Ordering::Acquire) {
        return false;
    }
    if !requests.processing.swap(true, Ordering::AcqRel) {
        nova_log::rtwarn!("vst3: process arrived with no setProcessing(true); processing");
    }
    true
}

/// **FL Studio maps only the output buses that start active.** A multi-out instrument's
/// extra outputs offered off (outside the plugin's default bus set) leave FL with one
/// stereo pair. An instrument's extra outputs start active unless the plugin turned them
/// off itself (`[[bus]] default_active = false`).
///
/// Source: developer forum threads on FL Studio multi-out VST3 instruments (KVR, Image-Line,
/// 2023-2025). Stays: an active output costs little, and VST3 has no bus sets to offer
/// instead. Test: `quirks::tests::an_instruments_extra_outputs_start_active`.
pub(crate) fn output_starts_active(is_instrument: bool, in_default_set: bool) -> bool {
    is_instrument || in_default_set
}

/// **Live 10.1.13 takes `IAttributeList::getString`'s size as UTF-16 units**, not bytes,
/// and writes its terminator past a buffer of the size it was told. Strings are read into
/// a buffer of twice the units the size states.
///
/// Source: another VST3 implementation's controller (the Live 10.1.13 track-name crash).
/// Stays: it costs a few bytes. Test: `quirks::tests::attribute_strings_have_room_for_a_unit_count`.
pub(crate) const fn attribute_buffer_units(units: usize) -> usize {
    units * 2
}

/// **Studio One asks a view's size after `IPlugView::removed`.** It calls
/// `checkSizeConstraint` (and the other size queries) on a view it removed; creating the
/// editor to answer would leave one behind until the host releases the view. After
/// `removed`, size queries answer from the plugin's defaults without creating it, and the
/// next `attached` creates it.
///
/// Source: a developer forum thread, "No audio on Studio One with VST3" (its editor
/// asserts). Stays: a removed view has no editor to ask. Test:
/// `view::tests::size_queries_after_removed_create_no_editor`.
pub(crate) fn size_query_creates_editor(removed: bool) -> bool {
    !removed
}

/// **Live sends partial `setChannelContextInfos` updates**: after a rename the list may
/// carry the name alone, and a fresh record would forget the colour and index. Each update
/// is merged into what the host said before, field by field.
///
/// Source: another VST3 implementation merges successive calls for Live. Stays: a host
/// that sends every field loses nothing. Test:
/// `quirks::tests::a_partial_track_update_keeps_what_it_leaves_out`.
pub(crate) fn merge_track_info(previous: Option<TrackInfo>, update: TrackInfo) -> TrackInfo {
    let mut info = previous.unwrap_or_default();
    info.name = update.name.or(info.name);
    info.color = update.color.or(info.color);
    info.uid = update.uid.or(info.uid);
    info.index = update.index.or(info.index);
    info.location = update.location.or(info.location);
    info
}

/// **Ardour's run loop services only socket fds.** It takes the plugin's fds through
/// `IRunLoop` but watches only sockets, so a plugin that waits on an eventfd or a pipe would
/// stall until something else ran it (Nova's own run loop wakes through a socket for this).
/// The idle tick polls every fd the host doesn't watch: those that aren't sockets, and all
/// of them while no host run loop took them (no editor open).
///
/// Source: another VST3 implementation's notes ("Ardour doesn't respond to fds that aren't
/// sockets"), which hand the host a socket pair instead. Stays: a poll of a few fds per tick
/// costs nothing, and a host that does watch them fires them first. Tests:
/// `quirks::tests::the_host_is_trusted_with_sockets_only` and
/// `quirks::tests::a_signalled_fd_is_ready_to_read` (Linux).
#[cfg(target_os = "linux")]
pub(crate) fn host_watches_fd(registered: bool, fd: i32) -> bool {
    registered && is_socket(fd)
}

#[cfg(target_os = "linux")]
fn is_socket(fd: i32) -> bool {
    // SAFETY: `fstat` writes only into `stat`, and fails cleanly on a closed fd.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    (unsafe { libc::fstat(fd, &mut stat) } == 0) && stat.st_mode & libc::S_IFMT == libc::S_IFSOCK
}

/// The fds of `fds` that are ready now, each with what it is ready for
/// ([`host_watches_fd`]).
#[cfg(target_os = "linux")]
pub(crate) fn ready_fds(
    fds: &[(i32, nova_plugin_api::PosixFdFlags)],
) -> Vec<(i32, nova_plugin_api::PosixFdFlags)> {
    use nova_plugin_api::PosixFdFlags;
    let mut polled: Vec<libc::pollfd> = fds
        .iter()
        .map(|&(fd, flags)| libc::pollfd {
            fd,
            events: (if flags.contains(PosixFdFlags::READ) {
                libc::POLLIN
            } else {
                0
            }) | (if flags.contains(PosixFdFlags::WRITE) {
                libc::POLLOUT
            } else {
                0
            }),
            revents: 0,
        })
        .collect();
    // SAFETY: `polled` holds `len` entries; a zero timeout never blocks.
    if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 0) } <= 0 {
        return Vec::new();
    }
    polled
        .iter()
        .filter(|entry| entry.revents != 0)
        .map(|entry| {
            let mut ready = PosixFdFlags::empty();
            for (bits, flag) in [
                (libc::POLLIN, PosixFdFlags::READ),
                (libc::POLLOUT, PosixFdFlags::WRITE),
                (
                    libc::POLLERR | libc::POLLHUP | libc::POLLNVAL,
                    PosixFdFlags::ERROR,
                ),
            ] {
                if entry.revents & bits != 0 {
                    ready = ready.union(flag);
                }
            }
            (entry.fd, ready)
        })
        .collect()
}

#[cfg(test)]
mod tests;
