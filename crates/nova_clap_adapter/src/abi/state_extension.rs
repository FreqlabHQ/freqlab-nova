//! CLAP state and state-context: the plugin's state, and what the host is loading it for.

use clap_sys::ext::state::clap_plugin_state;
use clap_sys::ext::state_context::{
    CLAP_STATE_CONTEXT_FOR_DUPLICATE, CLAP_STATE_CONTEXT_FOR_PRESET,
    CLAP_STATE_CONTEXT_FOR_PROJECT, clap_plugin_state_context, clap_plugin_state_context_type,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::stream::{clap_istream, clap_ostream};

use nova_format_runtime::MAX_STATE_BYTES;
use nova_plugin_api::{StateContext, StateKind};

use super::ffi::{ffi_bool, read_stream_to_end, write_stream};
use super::{PluginInstanceState, Via};

pub(super) static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};

/// Offered with `clap.state`: a preset the host loads keeps the plugin's bypass and editor
/// state. Saving writes the same bytes whatever the context.
pub(super) static STATE_CONTEXT: clap_plugin_state_context = clap_plugin_state_context {
    save: Some(state_context_save),
    load: Some(state_context_load),
};

/// What the host said it loads a state for. A duplicated instance takes everything, as a
/// project does; an unknown context is a project's too (the spec's fallback is
/// `clap.state`, which loads as one).
fn state_context(context_type: clap_plugin_state_context_type) -> StateContext {
    let kind = match context_type {
        CLAP_STATE_CONTEXT_FOR_PRESET => StateKind::Preset,
        CLAP_STATE_CONTEXT_FOR_DUPLICATE | CLAP_STATE_CONTEXT_FOR_PROJECT => StateKind::Project,
        other => {
            log::warn!("state_context.load: unknown context type {other}; loaded as a project");
            StateKind::Project
        }
    };
    StateContext {
        kind: Some(kind),
        ..StateContext::default()
    }
}

unsafe extern "C" fn state_context_save(
    plugin: *const clap_plugin,
    stream: *const clap_ostream,
    _context_type: clap_plugin_state_context_type,
) -> bool {
    // SAFETY: the callback's own arguments.
    unsafe { state_save(plugin, stream) }
}

unsafe extern "C" fn state_context_load(
    plugin: *const clap_plugin,
    stream: *const clap_istream,
    context_type: clap_plugin_state_context_type,
) -> bool {
    ffi_bool(|| {
        let context = state_context(context_type);
        // SAFETY: the callback's own arguments.
        unsafe { load(plugin, stream, "state_context.load", Some(&context)) }
    })
}

// State callbacks may arrive while the plugin is active, depending on the host format.
// Waiting for or giving up on the core lock could drop a project save, so only the
// thread-safe state capability frozen at plugin init is called.
//
// Both are refused from inside `process` or `params.flush`: saving and restoring allocate,
// and a host that calls them there re-entered the plugin from its own audio callback.
unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    ffi_bool(|| {
        if stream.is_null() {
            log::warn!("state.save: null stream");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, state_support)) = (unsafe {
            PluginInstanceState::extension(plugin, "state.save", Via::MainThread, |runtime| {
                runtime.state.as_ref()
            })
        }) else {
            return false;
        };
        if instance.is_current_thread_in_realtime_callback() {
            nova_log::rtwarn!("state.save: rejected from realtime callback");
            return false;
        }
        let _log = instance.forward_log();
        let prepared = match state_support.save_state() {
            Ok(prepared) => prepared,
            Err(error) => {
                log::warn!("state.save: plugin save_state failed: {error}");
                return false;
            }
        };
        // SAFETY: checked non-null; the host's stream for the call.
        let ok = unsafe { write_stream(stream, &prepared.state.bytes) };
        if !ok {
            log::warn!(
                "state.save: writing state stream failed byte_len={}",
                prepared.state.bytes.len()
            );
        } else {
            log::debug!("state.save: wrote byte_len={}", prepared.state.bytes.len());
        }
        complete_state_save(prepared.completion, ok);
        ok
    })
}

fn complete_state_save(
    completion: Option<Box<dyn nova_plugin_api::StateSaveCompletion>>,
    write_succeeded: bool,
) {
    if let Some(completion) = completion {
        completion.complete(if write_succeeded {
            nova_plugin_api::StateSaveOutcome::Written
        } else {
            nova_plugin_api::StateSaveOutcome::StreamWriteFailed
        });
    }
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    // SAFETY: the callback's own arguments.
    ffi_bool(|| unsafe { load(plugin, stream, "state.load", None) })
}

/// Restores the state in `stream`, in `context` when the host gave one; `callback` names
/// the host's call in the log.
///
/// # Safety
///
/// `plugin` as [`PluginInstanceState::from_plugin`]; `stream` null or the host's stream for
/// the call.
unsafe fn load(
    plugin: *const clap_plugin,
    stream: *const clap_istream,
    callback: &str,
    context: Option<&StateContext>,
) -> bool {
    if stream.is_null() {
        log::warn!("{callback}: null stream");
        return false;
    }
    // SAFETY: guaranteed by the caller.
    let Some((instance, state_support)) = (unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.state.as_ref()
        })
    }) else {
        return false;
    };
    if instance.is_current_thread_in_realtime_callback() {
        nova_log::rtwarn!("{callback}: rejected from realtime callback");
        return false;
    }
    let _log = instance.forward_log();
    // SAFETY: checked non-null; the host's stream for the call.
    let Some(bytes) = (unsafe { read_stream_to_end(stream, MAX_STATE_BYTES) }) else {
        log::warn!("{callback}: failed to read state stream");
        return false;
    };

    let byte_len = bytes.len();
    let Some(guard) = instance.enter_lifecycle_blocking_or_reject_reentry() else {
        log::warn!("{callback}: rejected lifecycle re-entry");
        return false;
    };
    let state = nova_plugin_api::State { bytes };
    let restored = match context {
        Some(context) => state_support.restore_state_in_context(state, context),
        None => state_support.restore_state(state),
    };
    // Released before the host hears of the new values: a host may answer `rescan`
    // from inside it with a lifecycle call of its own, which the guard would refuse.
    drop(guard);
    if let Err(error) = restored {
        log::warn!("{callback}: plugin restore_state failed: {error}");
        return false;
    }
    instance.host_params.rescan_values();
    log::debug!("{callback}: restored byte_len={byte_len}");
    true
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use nova_plugin_api::{StateSaveCompletion, StateSaveOutcome};

    use super::{complete_state_save, state_context};

    struct RecordingCompletion(Arc<Mutex<Vec<StateSaveOutcome>>>);

    impl StateSaveCompletion for RecordingCompletion {
        fn complete(self: Box<Self>, outcome: StateSaveOutcome) {
            self.0.lock().unwrap().push(outcome);
        }
    }

    #[test]
    fn each_clap_context_becomes_a_state_kind() {
        use clap_sys::ext::state_context::{
            CLAP_STATE_CONTEXT_FOR_DUPLICATE, CLAP_STATE_CONTEXT_FOR_PRESET,
            CLAP_STATE_CONTEXT_FOR_PROJECT,
        };
        use nova_plugin_api::StateKind;

        let kind = |context_type| state_context(context_type).kind;
        assert_eq!(kind(CLAP_STATE_CONTEXT_FOR_PRESET), Some(StateKind::Preset));
        assert_eq!(
            kind(CLAP_STATE_CONTEXT_FOR_PROJECT),
            Some(StateKind::Project)
        );
        assert_eq!(
            kind(CLAP_STATE_CONTEXT_FOR_DUPLICATE),
            Some(StateKind::Project)
        );
        assert_eq!(kind(99), Some(StateKind::Project));
    }

    #[test]
    fn completion_receives_the_matching_stream_write_outcome() {
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        complete_state_save(
            Some(Box::new(RecordingCompletion(Arc::clone(&outcomes)))),
            true,
        );
        complete_state_save(
            Some(Box::new(RecordingCompletion(Arc::clone(&outcomes)))),
            false,
        );

        assert_eq!(
            *outcomes.lock().unwrap(),
            vec![
                StateSaveOutcome::Written,
                StateSaveOutcome::StreamWriteFailed
            ]
        );
    }
}
