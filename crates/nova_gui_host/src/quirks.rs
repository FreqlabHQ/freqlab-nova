//! Host behaviours the editor controller works around, one named entry each.
//!
//! Every entry says which hosts behave so, what they do, how the controller answers, where
//! the behaviour is documented or was seen, what would let the entry go, and which test holds
//! it in place. Code that works around a host goes through an entry here rather than
//! checking for the host itself. They apply to every editor the controller runs, web or
//! native.
//!
//! Entries marked "inherited" came with the code this controller started from. None has
//! been checked again on a current version of the host; each names the host version that
//! was recorded, or says none was.
//!
//! Two accommodations are the controller's structure rather than a decision, so they have
//! no function here:
//!
//! - **Hosts that never call `show`.** Some format wrappers treat attaching the editor to
//!   its parent as showing it and never call `show()`. A session is visible from
//!   `create()` until an explicit `hide()`, so the first attach shows the editor. Source:
//!   inherited (no wrapper or version named). Stays: a host that does call `show()` loses
//!   nothing. Test: `controller::tests::a_new_session_is_visible_until_the_host_hides_it`.
//! - **Hosts that destroy or re-create the editor from inside a GUI call.** The editor is
//!   never made inside the host's call: creation is posted to the run loop, one at a time,
//!   and a runtime made for a session that has gone is torn down (`controller::creation`).
//!   Stays: it is the controller's concurrency model. Tests: `controller::creation::tests`.

#[cfg(unix)]
pub(crate) mod helper_environment;
pub(crate) mod parent_window_scale;

use std::time::Duration;

use nova_host_context::{HostContext, HostFamily, LoadedFormat};
use nova_plugin_api::{GuiSize, PluginResult};

/// **Cubase reports integer VST3 scale factors on fractional-DPI monitors** (Cubase 10 on
/// Windows): a 150 % display arrives as `setContentScaleFactor(1)` or `(2)`. The controller
/// takes the scale from the parent window's DPI instead ([`parent_window_scale::of`]: the
/// window's, then its monitor's), once the parent is known.
///
/// Source: inherited (Cubase 10 on Windows). Remove once Cubase reports the monitor's own
/// factor. Tests: `quirks::tests::only_cubase_vst3_has_its_scale_corrected` for which
/// hosts. The correction itself reads a real window's DPI on Windows, and no test here has
/// one.
pub(crate) fn scale_from_parent_window(host: &HostContext) -> bool {
    is_cubase_vst3(host.host().family, host.plugin_format)
}

/// **Cubase resizes the editor's window after `set_size` returns** (Cubase 10 on macOS),
/// leaving the embedded view one geometry step behind. The controller posts the accepted
/// size to the editor again after each `set_size`, so it lands after Cubase's own
/// adjustment.
///
/// Source: inherited (Cubase 10 on macOS). Remove once Cubase finishes its window geometry
/// before returning. Test:
/// `controller::tests::cubase_vst3_has_each_size_applied_again_after_its_call_returns`.
pub(crate) fn resync_bounds_after_set_size(host: &HostContext) -> bool {
    is_cubase_vst3(host.host().family, host.plugin_format)
}

fn is_cubase_vst3(family: HostFamily, format: LoadedFormat) -> bool {
    family == HostFamily::SteinbergCubase && format == LoadedFormat::Vst3
}

/// **Some hosts reopen the editor while the last one is still being torn down** (seen
/// on Windows, notably in Ableton Live), and a child WebView must not be made before the
/// previous one's teardown has finished. A factory names a quiet period
/// (`GuiFactory::recreate_quiet_period`; the WebView's is 500 ms, native views need none),
/// and a new editor waits out what is left of it since the last teardown, on the run loop.
/// Every host gets this: an editor reopened by hand is never that fast. Returns how long
/// to wait, `None` for not at all.
///
/// Source: inherited (Ableton Live on Windows; no version named). Remove once no factory
/// names a quiet period. Tests:
/// `quirks::tests::a_reopen_waits_out_the_rest_of_the_quiet_period` for the arithmetic,
/// `controller::tests::an_editor_reopened_at_once_waits_out_the_factorys_quiet_period` for
/// the controller.
pub(crate) fn reopen_delay(
    since_last_teardown: Option<Duration>,
    quiet_period: Duration,
) -> Option<Duration> {
    quiet_period
        .checked_sub(since_last_teardown?)
        .filter(|wait| !wait.is_zero())
}

/// **Some hosts send the same size again and again until their window settles.** Applying
/// identical bounds to the editor's view each time is allowed but makes a resize drag
/// lag, so a size equal to the one already accepted is not applied again. It is still
/// recorded as accepted, which [`resize_answer`] relies on.
///
/// Source: inherited, no host named. Stays: skipping a no-op is right for every host. Test:
/// `controller::tests::a_host_repeating_a_size_does_not_have_it_applied_again`.
pub(crate) fn applies_size(accepted: GuiSize, size: GuiSize) -> bool {
    accepted != size
}

/// What to do after asking the host for a new editor size.
#[derive(Debug)]
pub(crate) enum ResizeAnswer {
    /// The host called `set_size` during the request: that size stands.
    HostSizedIt,
    /// The host accepted and left the editor as it was: resize the view ourselves.
    ApplyOurselves,
    /// The host refused, and nothing was resized.
    Refused(nova_plugin_api::PluginError),
}

/// Reads a host's answer to a resize request, covering two behaviours:
///
/// - **Logic's AU v2 hosting applies the view's frame inside the request, calls
///   `set_size` re-entrantly, and then answers false.** The re-entrant `set_size` is the
///   truth: the request counts as granted at the size the host set. Resizing the view
///   ourselves as well would race the host's geometry and jitter during a grip drag.
/// - **Some hosts accept a request and never call `set_size`**: the view is resized by
///   the controller instead of waiting for a call that won't come.
///
/// `set_size_was_called` is whether the host called `set_size` between the request and
/// its return; the check is on the call, not on the host's name.
///
/// Source: inherited, twice: once for Logic Pro (no version named) and once with no
/// host named. Remove the first once Logic answers true for a resize it performed;
/// the second stays, as a host may rightly leave the resize to the plugin. Tests:
/// `controller::tests::a_host_that_sizes_the_editor_and_then_refuses_is_believed`,
/// `controller::tests::a_host_that_accepts_without_sizing_has_the_view_resized_for_it`,
/// `controller::tests::a_refused_resize_keeps_the_last_accepted_size`.
pub(crate) fn resize_answer(set_size_was_called: bool, answer: PluginResult<()>) -> ResizeAnswer {
    match (set_size_was_called, answer) {
        (true, _) => ResizeAnswer::HostSizedIt,
        (false, Ok(())) => ResizeAnswer::ApplyOurselves,
        (false, Err(error)) => ResizeAnswer::Refused(error),
    }
}

#[cfg(test)]
mod tests {
    use nova_host_context::SystemContext;

    use super::*;

    fn context(family: HostFamily, format: LoadedFormat) -> HostContext {
        let mut host = nova_host_context::detect_host_from_path("/some/unknown-host");
        host.family = family;
        HostContext::new(host, format, SystemContext::detect()).0
    }

    fn cases() -> [(HostFamily, LoadedFormat, bool); 4] {
        [
            (HostFamily::SteinbergCubase, LoadedFormat::Vst3, true),
            (HostFamily::SteinbergCubase, LoadedFormat::Clap, false),
            (HostFamily::AbletonLive, LoadedFormat::Vst3, false),
            (HostFamily::Unknown, LoadedFormat::Auv2, false),
        ]
    }

    #[test]
    fn a_reopen_waits_out_the_rest_of_the_quiet_period() {
        let quiet = Duration::from_millis(500);
        assert_eq!(reopen_delay(None, quiet), None, "nothing was torn down");
        assert_eq!(
            reopen_delay(Some(Duration::from_millis(120)), quiet),
            Some(Duration::from_millis(380))
        );
        assert_eq!(reopen_delay(Some(quiet), quiet), None);
        assert_eq!(reopen_delay(Some(Duration::from_secs(9)), quiet), None);
        assert_eq!(
            reopen_delay(Some(Duration::ZERO), Duration::ZERO),
            None,
            "a factory with no quiet period never waits"
        );
    }

    #[test]
    fn only_cubase_vst3_has_its_scale_corrected() {
        for (family, format, expected) in cases() {
            assert_eq!(
                scale_from_parent_window(&context(family, format)),
                expected,
                "{family:?} {format:?}"
            );
        }
    }
}
