//! Host behaviours the VST3 backend works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the backend answers, where the
//! behaviour is documented or was seen, what would let the entry go, and which test holds it
//! in place. Code that works around a host goes through an entry here rather than checking
//! for the host itself.

use std::sync::atomic::{AtomicBool, Ordering};

use nova_format_runtime::MAX_STATE_BYTES;
use nova_plugin_api::{GuiSize, HostFamily};
use vst3::Steinberg::Vst::RestartFlags_::{
    kIoChanged, kLatencyChanged, kParamTitlesChanged, kParamValuesChanged,
};
use vst3::Steinberg::Vst::{IComponentHandler, IComponentHandlerTrait, IHostApplication};
use vst3::Steinberg::{FUnknown, IBStream, IBStreamTrait, int32, kResultFalse, kResultOk};
use vst3::{ComPtr, ComRef};

use crate::instance::NO_PRESET_REQUEST;
use crate::params::Param;

/// **Ableton Live sends stale parameter values after a state load** (Live 11.3 to 12.3).
/// After `setState` Live sends the values it last knew back into the plugin with the first
/// blocks, undoing the load, and a duplicated rack copies the stale ones. Live learns a
/// value when the plugin edits it, so after a load in Live the backend edits every
/// parameter the load changed (`beginEdit`, `performEdit`, `endEdit` on the UI thread) to
/// the restored value; other hosts get `restartComponent(kParamValuesChanged)` only.
///
/// Source: clap-wrapper #303 (<https://github.com/free-audio/clap-wrapper/issues/303>,
/// still open). Not verified in Live. Remove once Live keeps the values a plugin restores.
/// Test: `quirks::tests::live_hears_every_value_a_load_changed`.
pub(crate) fn replays_values_after_a_load(host: HostFamily) -> bool {
    host == HostFamily::AbletonLive
}

/// The edits that tell Live a load's values: each parameter whose normalised value the
/// load changed, as `(id, value)` in `after`'s order.
pub(crate) fn values_to_replay(before: &[(u32, f64)], after: &[(u32, f64)]) -> Vec<(u32, f64)> {
    after
        .iter()
        .filter(|(id, value)| {
            before
                .iter()
                .find(|(known, _)| known == id)
                .is_none_or(|(_, old)| (old - value).abs() > f64::EPSILON)
        })
        .copied()
        .collect()
}

/// **Some hosts don't call `onSize` after the plugin's own `resizeView`** (Wavelab and
/// REAPER on macOS; Wavelab, Live and Bitwig on Windows): the host window grows but the
/// editor would stay at its old size. The view counts the host's `onSize` calls from the
/// moment it asks for a size; when `resizeView` succeeds and none arrived, the view
/// applies the size itself. The check is on the call, not the host's name: a host that did
/// call `onSize` already set the size.
///
/// Source: another VST3 implementation's `resizeHostWindow`
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp#L2423>),
/// which matches host names instead. Remove once those hosts
/// follow `resizeView` with `onSize`, as the SDK's `IPlugFrame` documentation describes.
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
/// Source: another VST3 implementation, which renders oversized blocks the same way
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp>).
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
/// Source: forum thread "setLatencySamples crashes Ableton Live 10 VST3"
/// (<https://forum.juce.com/t/bug-setlatencysamples-crashes-ableton-live-10-vst3-fixed/40216>).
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
/// Cubase
/// (<https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp#L1470>).
/// Stays: answering the new value during the call is right for every host. Test:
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
/// load the factory preset over the project's state. In Cubase and the hosts built on it
/// (its bridge, Nuendo), a state load leaves [`ADOPT_REPLAYED_SELECTOR`] as the pending
/// preset request, and the next selector value names the preset the state came from:
/// adopted, not loaded. Other hosts send the selector only when the user picks a program,
/// so there the next one loads.
///
/// Source: clap-wrapper's `setState` comment (Cubase 12 and 13,
/// `vendor/clap_wrapper_builder/clap-wrapper/src/wrapasvst3.cpp`). Stays while Cubase
/// replays the selector. Test: `checkPresetLoadReachesHost` (vst3_wrapper.cpp),
/// `quirks::tests::only_cubase_has_its_replayed_selector_adopted` and
/// `instance::presets::tests::a_program_change_after_a_load_loads_in_other_hosts`.
pub(crate) fn preset_request_after_a_load(host: HostFamily) -> i64 {
    match host {
        HostFamily::SteinbergCubase
        | HostFamily::SteinbergCubaseBridged
        | HostFamily::SteinbergNuendo => ADOPT_REPLAYED_SELECTOR,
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
/// Source: another framework's notes on Bitwig's preset header
/// (<https://github.com/robbert-vdh/nih-plug/blob/de42101/src/wrapper/vst3/wrapper.rs#L418>)
/// and another VST3 implementation's `readFromMemoryStream` (Wavelab,
/// <https://github.com/juce-framework/JUCE/blob/d60b7a7/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp#L2903>).
/// Stays: the SDK allows each. Tests:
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_hears_every_value_a_load_changed() {
        assert!(replays_values_after_a_load(HostFamily::AbletonLive));
        assert!(!replays_values_after_a_load(HostFamily::SteinbergCubase));
        let before = [(1, 0.5), (2, 0.25), (3, 1.0)];
        let after = [(1, 0.5), (2, 0.75), (3, 0.0), (4, 0.1)];
        assert_eq!(
            values_to_replay(&before, &after),
            [(2, 0.75), (3, 0.0), (4, 0.1)]
        );
    }

    #[test]
    fn titles_asked_for_during_a_state_load_wait_for_it_to_return() {
        let titles = (kParamTitlesChanged | kParamValuesChanged) as int32;
        let values = kParamValuesChanged as int32;
        assert_eq!(
            titles_wait_for_the_state_load(titles, true),
            (values, titles)
        );
        assert_eq!(titles_wait_for_the_state_load(titles, false), (titles, 0));
        assert_eq!(titles_wait_for_the_state_load(values, true), (values, 0));
    }

    #[test]
    fn a_latency_change_is_its_own_restart() {
        let latency = kLatencyChanged as int32;
        let titles = kParamTitlesChanged as int32;
        assert_eq!(latency_restarts_alone(latency | titles), [latency, titles]);
        assert_eq!(latency_restarts_alone(titles), [0, titles]);
        let io = (kIoChanged | kLatencyChanged) as int32;
        assert_eq!(latency_restarts_alone(io), [io, 0]);
    }

    #[test]
    fn a_host_that_asked_the_latency_while_inactive_is_told_at_activation() {
        let mut reported = ReportedLatency::default();
        assert_eq!(reported.while_active(128), 128);
        assert_eq!(
            reported.while_inactive(),
            128,
            "inactive: the last activation's figure"
        );
        assert!(reported.activated(256), "it asked while inactive");
        assert_eq!(reported.while_active(256), 256);
        assert!(!reported.activated(256), "nobody asked in between");
    }

    #[test]
    fn a_view_attached_before_its_size_was_asked_opens_at_the_plugins_size() {
        let size = |width, height| GuiSize { width, height };
        assert_eq!(
            size_at_attach(size(0, 0), || Some(size(640, 480))),
            size(640, 480)
        );
        assert_eq!(
            size_at_attach(size(800, 600), || panic!("a known size is kept unasked")),
            size(800, 600)
        );
        assert_eq!(size_at_attach(size(0, 300), || None), size(0, 300));
    }

    #[test]
    fn a_null_or_foreign_host_context_is_no_host_application() {
        // SAFETY: null is allowed.
        assert!(unsafe { host_application(std::ptr::null_mut()) }.is_none());
        let stream = vst3::ComWrapper::new(WavelabStream {
            data: Vec::new(),
            at: std::cell::Cell::new(0),
        })
        .to_com_ptr::<FUnknown>()
        .unwrap();
        // SAFETY: a live COM object that is not a host application.
        assert!(unsafe { host_application(stream.as_ptr()) }.is_none());
    }

    #[test]
    fn an_oversized_block_is_cut_to_prepared_chunks() {
        let chunks: Vec<_> = prepared_chunks(1000, 256).collect();
        assert_eq!(chunks, [(0, 256), (256, 256), (512, 256), (768, 232)]);
        assert_eq!(prepared_chunks(256, 256).collect::<Vec<_>>(), [(0, 256)]);
        assert_eq!(prepared_chunks(0, 256).count(), 0);
    }

    #[test]
    fn host_calls_tick_only_on_linux_without_a_view() {
        assert_eq!(idle_rides_host_calls(false), cfg!(target_os = "linux"));
        assert!(!idle_rides_host_calls(true));
    }

    #[test]
    fn only_cubase_has_its_replayed_selector_adopted() {
        for cubase in [
            HostFamily::SteinbergCubase,
            HostFamily::SteinbergCubaseBridged,
            HostFamily::SteinbergNuendo,
        ] {
            assert!(adopts_selector_after_a_load(preset_request_after_a_load(
                cubase
            )));
        }
        for other in [
            HostFamily::Reaper,
            HostFamily::AbletonLive,
            HostFamily::SteinbergWavelab,
            HostFamily::Unknown,
        ] {
            assert_eq!(preset_request_after_a_load(other), NO_PRESET_REQUEST);
        }
        assert!(!adopts_selector_after_a_load(3));
        assert!(!adopts_selector_after_a_load(NO_PRESET_REQUEST));
    }

    /// A host that reads the controller's value back inside `performEdit`, as Cubase does.
    struct ReadingHost {
        param: std::sync::Arc<Param>,
        seen: std::cell::Cell<Option<(f64, f64)>>,
    }

    impl vst3::Class for ReadingHost {
        type Interfaces = (IComponentHandler,);
    }

    impl IComponentHandlerTrait for ReadingHost {
        unsafe fn beginEdit(&self, _: u32) -> vst3::Steinberg::tresult {
            kResultOk
        }
        unsafe fn performEdit(&self, _: u32, value: f64) -> vst3::Steinberg::tresult {
            self.seen.set(Some((value, self.param.normalized())));
            kResultOk
        }
        unsafe fn endEdit(&self, _: u32) -> vst3::Steinberg::tresult {
            kResultOk
        }
        unsafe fn restartComponent(&self, _: int32) -> vst3::Steinberg::tresult {
            kResultOk
        }
    }

    #[test]
    fn the_host_reads_the_new_value_during_perform_edit() {
        let param = std::sync::Arc::new(Param::for_test(7));
        let host = vst3::ComWrapper::new(ReadingHost {
            param: param.clone(),
            seen: std::cell::Cell::new(None),
        });
        let handler = host.to_com_ptr::<IComponentHandler>().unwrap();
        // SAFETY: a live handler; tests stand in for the UI thread.
        unsafe { perform_edit(&handler, &param, 0.75) };
        assert_eq!(host.seen.get(), Some((0.75, 0.75)));
    }

    #[test]
    fn a_resize_the_host_did_not_size_is_applied_by_the_view() {
        let mut sizing = HostSizing::default();
        // A host that follows `resizeView` with `onSize` sizes the editor itself.
        sizing.resize_begins();
        sizing.host_sized();
        assert!(!sizing.view_applies_the_size());
        // One that doesn't: an `onSize` from before the request doesn't count.
        sizing.host_sized();
        sizing.resize_begins();
        assert!(sizing.view_applies_the_size());
    }

    #[test]
    fn paged_parameters_come_first() {
        let mut ids = [1, 2, 3, 4, 5];
        list_pages_first(&mut ids, &[4, 2], |&id| id);
        assert_eq!(ids, [4, 2, 1, 3, 5]);
        list_pages_first(&mut ids, &[], |&id| id);
        assert_eq!(ids, [4, 2, 1, 3, 5], "no pages: the order stays");
    }

    /// Wavelab's stream: the last short read answers `kResultFalse` with its bytes, and
    /// `tell` and `seek` fail.
    struct WavelabStream {
        data: Vec<u8>,
        at: std::cell::Cell<usize>,
    }

    impl vst3::Class for WavelabStream {
        type Interfaces = (vst3::Steinberg::IBStream,);
    }

    impl vst3::Steinberg::IBStreamTrait for WavelabStream {
        unsafe fn read(
            &self,
            buffer: *mut std::ffi::c_void,
            bytes: vst3::Steinberg::int32,
            read: *mut vst3::Steinberg::int32,
        ) -> vst3::Steinberg::tresult {
            let at = self.at.get();
            let count = (bytes.max(0) as usize).min(self.data.len() - at);
            // SAFETY: the reader's buffer holds `bytes`; `count` is within both.
            unsafe {
                std::ptr::copy_nonoverlapping(self.data[at..].as_ptr(), buffer.cast(), count);
                *read = count as vst3::Steinberg::int32;
            }
            self.at.set(at + count);
            if count < bytes as usize {
                vst3::Steinberg::kResultFalse
            } else {
                vst3::Steinberg::kResultOk
            }
        }
        unsafe fn write(
            &self,
            _: *mut std::ffi::c_void,
            _: vst3::Steinberg::int32,
            _: *mut vst3::Steinberg::int32,
        ) -> vst3::Steinberg::tresult {
            vst3::Steinberg::kResultFalse
        }
        unsafe fn seek(
            &self,
            _: vst3::Steinberg::int64,
            _: vst3::Steinberg::int32,
            _: *mut vst3::Steinberg::int64,
        ) -> vst3::Steinberg::tresult {
            vst3::Steinberg::kResultFalse
        }
        unsafe fn tell(&self, _: *mut vst3::Steinberg::int64) -> vst3::Steinberg::tresult {
            vst3::Steinberg::kResultFalse
        }
    }

    /// A stream that never ends: every read fills the buffer.
    struct EndlessStream;

    impl vst3::Class for EndlessStream {
        type Interfaces = (vst3::Steinberg::IBStream,);
    }

    impl vst3::Steinberg::IBStreamTrait for EndlessStream {
        unsafe fn read(
            &self,
            buffer: *mut std::ffi::c_void,
            bytes: vst3::Steinberg::int32,
            read: *mut vst3::Steinberg::int32,
        ) -> vst3::Steinberg::tresult {
            // SAFETY: the reader's buffer holds `bytes` and `read` is its out-parameter.
            unsafe {
                std::ptr::write_bytes(buffer.cast::<u8>(), 0x5a, bytes.max(0) as usize);
                *read = bytes;
            }
            kResultOk
        }
        unsafe fn write(
            &self,
            _: *mut std::ffi::c_void,
            _: vst3::Steinberg::int32,
            _: *mut vst3::Steinberg::int32,
        ) -> vst3::Steinberg::tresult {
            kResultFalse
        }
        unsafe fn seek(
            &self,
            _: vst3::Steinberg::int64,
            _: vst3::Steinberg::int32,
            _: *mut vst3::Steinberg::int64,
        ) -> vst3::Steinberg::tresult {
            kResultFalse
        }
        unsafe fn tell(&self, _: *mut vst3::Steinberg::int64) -> vst3::Steinberg::tresult {
            kResultFalse
        }
    }

    #[test]
    fn a_stream_past_the_state_limit_is_refused() {
        let stream = vst3::ComWrapper::new(EndlessStream)
            .to_com_ptr::<vst3::Steinberg::IBStream>()
            .unwrap();
        // SAFETY: a live stream for the call.
        assert_eq!(unsafe { read_state_stream(stream.as_ptr()) }, None);
    }

    #[test]
    fn a_short_last_read_with_kresultfalse_keeps_its_bytes() {
        let data: Vec<u8> = (0..100_000u32).map(|n| n as u8).collect();
        let stream = vst3::ComWrapper::new(WavelabStream {
            data: data.clone(),
            at: std::cell::Cell::new(0),
        })
        .to_com_ptr::<vst3::Steinberg::IBStream>()
        .unwrap();
        // SAFETY: a live stream for the call.
        let read = unsafe { read_state_stream(stream.as_ptr()) };
        assert_eq!(read.as_deref(), Some(data.as_slice()));
    }
}
