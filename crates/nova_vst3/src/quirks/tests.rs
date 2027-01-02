//! The quirks' tests, with the hosts they stand in for.

use super::*;

#[test]
fn live_guards_a_load_against_the_values_it_knew_before() {
    assert!(guards_a_load_against_stale_values(HostFamily::AbletonLive));
    assert!(!guards_a_load_against_stale_values(
        HostFamily::SteinbergCubase
    ));
    let before = [(3, 1.0), (1, 0.5), (2, 0.25)];
    let after = [(1, 0.5), (2, 0.75), (3, 0.0), (4, 0.1)];
    let stale = StaleValues::between(&before, &after);
    assert!(!stale.is_stale(1, 0.5), "the load left it");
    assert!(stale.is_stale(2, 0.25));
    assert!(stale.is_stale(3, 1.0 - 1e-9), "within single precision");
    assert!(!stale.is_stale(3, 0.0), "the loaded value");
    assert!(!stale.is_stale(4, 0.1), "new with the load");
    assert!(StaleValues::between(&after, &after).is_empty());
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
fn only_cubases_engine_has_its_replayed_selector_adopted() {
    for cubase in [
        HostFamily::SteinbergCubase,
        HostFamily::SteinbergCubaseBridged,
        HostFamily::SteinbergNuendo,
        HostFamily::SteinbergDorico,
        HostFamily::SteinbergVstLive,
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

#[test]
fn the_channels_in_common_are_the_fewer() {
    assert_eq!(channels_in_common(1, 2), 1);
    assert_eq!(channels_in_common(2, 1), 1);
    assert_eq!(channels_in_common(2, 2), 2);
    assert_eq!(channels_in_common(0, 2), 0);
}

#[test]
fn only_a_host_silent_since_activation_has_processing_implied() {
    let requests = Requests::new();
    assert!(process_implies_set_processing(&requests));
    assert!(requests.processing.load(Ordering::Acquire));
    // A host that said anything is taken at its word.
    let requests = Requests::new();
    requests.processing_told.store(true, Ordering::Release);
    assert!(!process_implies_set_processing(&requests));
    assert!(!requests.processing.load(Ordering::Acquire));
}

#[test]
fn an_instruments_extra_outputs_start_active() {
    assert!(output_starts_active(true, false));
    assert!(output_starts_active(false, true));
    assert!(!output_starts_active(false, false));
}

#[test]
fn attribute_strings_have_room_for_a_unit_count() {
    assert_eq!(attribute_buffer_units(128), 256);
}

#[test]
fn a_partial_track_update_keeps_what_it_leaves_out() {
    let first = TrackInfo {
        name: Some("Bass".into()),
        color: Some([1, 2, 3, 255]),
        index: Some(4),
        ..TrackInfo::default()
    };
    let rename = TrackInfo {
        name: Some("Sub".into()),
        ..TrackInfo::default()
    };
    let merged = merge_track_info(Some(first), rename);
    assert_eq!(merged.name.as_deref(), Some("Sub"));
    assert_eq!(merged.color, Some([1, 2, 3, 255]));
    assert_eq!(merged.index, Some(4));
    assert_eq!(
        merge_track_info(None, TrackInfo::default()),
        TrackInfo::default()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_host_is_trusted_with_sockets_only() {
    let mut pair = [0; 2];
    // SAFETY: `pair` holds the two fds `socketpair` writes.
    let made = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) };
    assert_eq!(made, 0);
    // SAFETY: no memory preconditions.
    let event = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK) };
    assert!(host_watches_fd(true, pair[0]));
    assert!(!host_watches_fd(false, pair[0]), "no run loop took it");
    assert!(!host_watches_fd(true, event));
    // SAFETY: the fds opened above.
    unsafe {
        libc::close(pair[0]);
        libc::close(pair[1]);
        libc::close(event);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_signalled_fd_is_ready_to_read() {
    use nova_plugin_api::PosixFdFlags;
    // SAFETY: no memory preconditions.
    let event = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK) };
    assert!(ready_fds(&[(event, PosixFdFlags::READ)]).is_empty());
    let one = 1_u64;
    // SAFETY: an eventfd takes one 8-byte count.
    unsafe { libc::write(event, std::ptr::from_ref(&one).cast(), 8) };
    assert_eq!(
        ready_fds(&[(event, PosixFdFlags::READ)]),
        [(event, PosixFdFlags::READ)]
    );
    // SAFETY: the fd opened above.
    unsafe { libc::close(event) };
}
