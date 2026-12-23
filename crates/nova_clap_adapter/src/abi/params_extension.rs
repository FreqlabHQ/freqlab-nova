use std::ffi::{CStr, c_char};
use std::ptr;

use super::events::ClapEventLists;
use clap_sys::events::{clap_input_events, clap_output_events};
use clap_sys::ext::params::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_AUTOMATABLE_PER_CHANNEL,
    CLAP_PARAM_IS_AUTOMATABLE_PER_KEY, CLAP_PARAM_IS_AUTOMATABLE_PER_NOTE_ID,
    CLAP_PARAM_IS_AUTOMATABLE_PER_PORT, CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_ENUM,
    CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_MODULATABLE, CLAP_PARAM_IS_MODULATABLE_PER_CHANNEL,
    CLAP_PARAM_IS_MODULATABLE_PER_KEY, CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID,
    CLAP_PARAM_IS_MODULATABLE_PER_PORT, CLAP_PARAM_IS_PERIODIC, CLAP_PARAM_IS_READONLY,
    CLAP_PARAM_IS_STEPPED, CLAP_PARAM_REQUIRES_PROCESS, clap_param_info, clap_plugin_params,
};
use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_bool, ffi_u32, ffi_unit, fill_c_char_array, write_c_str_buffer};
use super::{CallbackGuard, PluginInstanceState, Via};
use crate::convert::flag_bits;
use crate::quirks;
use nova_plugin_api::ParamFlags;

pub(super) static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_get_info),
    get_value: Some(params_get_value),
    value_to_text: Some(params_value_to_text),
    text_to_value: Some(params_text_to_value),
    flush: Some(params_flush),
};

// Parameter queries read the capability frozen at `plugin.init` and take no lock
// (`quirks`: wrappers call them from other threads than CLAP's `[main-thread]`). `count`
// and `get_value` are the ones seen on render paths, so they log through the real-time
// logger; the queries that format text log on the main thread's.
unsafe extern "C" fn params_count(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) =
            (unsafe { PluginInstanceState::initialized(plugin, "params.count", Via::Realtime) })
        else {
            return 0;
        };
        let count = runtime.parameters.count();
        nova_log::rtdebug!("params.count: count={count}");
        count
    })
}

unsafe extern "C" fn params_get_info(
    plugin: *const clap_plugin,
    param_index: u32,
    param_info: *mut clap_param_info,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_param_info` to fill, writable for the call, or null.
        let Some(param_info) = (unsafe { param_info.as_mut() }) else {
            log::warn!("params.get_info: null output pointer index={param_index}");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "params.get_info", Via::MainThread)
        }) else {
            return false;
        };
        let Some(info) = runtime.parameters.get_info(param_index) else {
            log::warn!("params.get_info: invalid index={param_index}");
            return false;
        };
        // Refused at discovery, so a bad mapping never reaches the host's automation lanes.
        let format = instance.loaded_format();
        if !quirks::param_id_is_exposable(info.id, format) {
            log::error!(
                "params.get_info: rejecting unsupported parameter id index={param_index} id={} format={format:?}",
                info.id,
            );
            return false;
        }
        let flags = parameter_flags(info.flags);
        log::debug!(
            "params.get_info: index={param_index} id={} name={} flags={flags}",
            info.id,
            info.name,
        );

        param_info.id = info.id;
        param_info.flags = flags;
        param_info.cookie = ptr::null_mut();
        fill_c_char_array(&mut param_info.name, &info.name);
        fill_c_char_array(&mut param_info.module, &info.module);
        param_info.min_value = info.min_value;
        param_info.max_value = info.max_value;
        param_info.default_value = info.default_value;
        true
    })
}

unsafe extern "C" fn params_get_value(
    plugin: *const clap_plugin,
    param_id: u32,
    out_value: *mut f64,
) -> bool {
    ffi_bool(|| {
        if out_value.is_null() {
            nova_log::rtwarn!("params.get_value: null output pointer param_id={param_id}");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "params.get_value", Via::Realtime)
        }) else {
            return false;
        };
        let Ok(value) = runtime.parameters.get_value(param_id) else {
            nova_log::rtwarn!("params.get_value: invalid param_id={param_id}");
            return false;
        };
        nova_log::rtdebug!("params.get_value: param_id={param_id} value={value}");
        // SAFETY: checked non-null above; the host's `double` to fill.
        unsafe {
            *out_value = value;
        }
        true
    })
}

unsafe extern "C" fn params_value_to_text(
    plugin: *const clap_plugin,
    param_id: u32,
    value: f64,
    out_buffer: *mut c_char,
    out_buffer_capacity: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "params.value_to_text", Via::MainThread)
        }) else {
            return false;
        };
        let Ok(text) = runtime.parameters.value_to_text(param_id, value) else {
            log::warn!("params.value_to_text: invalid param_id={param_id} value={value}");
            return false;
        };
        log::debug!("params.value_to_text: param_id={param_id} value={value} text={text}");
        // SAFETY: CLAP gives `out_buffer` room for `out_buffer_capacity` bytes.
        unsafe { write_c_str_buffer(out_buffer, out_buffer_capacity, &text) }
    })
}

unsafe extern "C" fn params_text_to_value(
    plugin: *const clap_plugin,
    param_id: u32,
    param_value_text: *const c_char,
    out_value: *mut f64,
) -> bool {
    ffi_bool(|| {
        if param_value_text.is_null() || out_value.is_null() {
            log::warn!("params.text_to_value: null pointer param_id={param_id}");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "params.text_to_value", Via::MainThread)
        }) else {
            return false;
        };
        // SAFETY: checked non-null; CLAP passes a NUL-terminated string.
        let Ok(text) = unsafe { CStr::from_ptr(param_value_text) }.to_str() else {
            log::warn!("params.text_to_value: invalid utf8 param_id={param_id}");
            return false;
        };
        let Ok(value) = runtime.parameters.text_to_value(param_id, text) else {
            log::warn!("params.text_to_value: invalid param_id={param_id} text={text}");
            return false;
        };
        log::debug!("params.text_to_value: param_id={param_id} text={text} value={value}");
        // SAFETY: checked non-null above; the host's `double` to fill.
        unsafe {
            *out_value = value;
        }
        true
    })
}

unsafe extern "C" fn params_flush(
    plugin: *const clap_plugin,
    in_events: *const clap_input_events,
    out_events: *const clap_output_events,
) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rtwarn!("params.flush: missing plugin instance");
            return;
        };
        let _flush_depth_guard = CallbackGuard::enter(&instance.rt_flush_depth);
        let result = if instance.is_processor_active() {
            flush_active_processor(instance, in_events, out_events)
        } else {
            let Some(lifecycle_guard) = instance.try_enter_lifecycle() else {
                nova_log::rtwarn!("params.flush: lifecycle is busy");
                return;
            };
            if instance.is_processor_active() {
                drop(lifecycle_guard);
                flush_active_processor(instance, in_events, out_events)
            } else {
                let result = instance.with_inactive_processor_mut(|inactive| {
                    let Some(inactive) = inactive else {
                        nova_log::rtwarn!(
                            "params.flush: no active or inactive processor is available"
                        );
                        return Ok(());
                    };
                    // SAFETY: the host's event lists for this `flush`, the output list
                    // written only by this callback while it runs.
                    unsafe {
                        flush_through_latch(instance, in_events, out_events, |context| {
                            inactive.flush_params(context)
                        })
                    }
                });
                if result.is_none() {
                    nova_log::rtwarn!("params.flush: inactive processor is busy");
                }
                result
            }
        };
        let Some(result) = result else {
            return;
        };
        if let Err(error) = result {
            nova_log::rtwarn!("params.flush: processor failed: {error}");
        }
    });
}

/// Flushes through the active processor; `None` (logged) when it is busy.
fn flush_active_processor(
    instance: &PluginInstanceState,
    in_events: *const clap_input_events,
    out_events: *const clap_output_events,
) -> Option<nova_plugin_api::PluginResult<()>> {
    let result = instance.with_processor_mut(|active| {
        let Some(active) = active else {
            nova_log::rtwarn!("params.flush: active processor state is inconsistent");
            return Ok(());
        };
        // SAFETY: the host's event lists for the running `flush`, as in `params_flush`.
        unsafe {
            flush_through_latch(instance, in_events, out_events, |context| {
                active.flush_params(context)
            })
        }
    });
    if result.is_none() {
        nova_log::rtwarn!(
            "params.flush: active processor is busy (process depth {}, flush depth {})",
            instance.rt_process_depth.depth(),
            instance.rt_flush_depth.depth()
        );
    }
    result
}

/// Runs a processor's `flush` on the host's lists through the fault latch. A flush has no
/// output to silence, so one that panicked (already logged by the latch) or was withheld
/// after an earlier panic reads as done: the host's events for it are dropped with the
/// faulted processor.
///
/// # Safety
///
/// `in_events` and `out_events` must be the host's lists for the running `flush`, the
/// output list written only by this callback while it runs.
unsafe fn flush_through_latch(
    instance: &PluginInstanceState,
    in_events: *const clap_input_events,
    out_events: *const clap_output_events,
    flush: impl FnOnce(nova_plugin_api::ParamFlushContext<'_>) -> nova_plugin_api::PluginResult<()>,
) -> nova_plugin_api::PluginResult<()> {
    // SAFETY: guaranteed by the caller.
    let mut lists = unsafe { ClapEventLists::for_flush(in_events, out_events) };
    let context = param_flush_context(&mut lists, in_events, out_events);
    instance
        .processor_fault
        .run("params.flush", || flush(context))
        .ran()
        .unwrap_or(Ok(()))
}

#[cfg_attr(
    not(feature = "raw-forwarding"),
    expect(
        unused_variables,
        reason = "the host's lists are only passed on by raw forwarding"
    )
)]
fn param_flush_context<'a>(
    lists: &'a mut ClapEventLists,
    in_events: *const clap_input_events,
    out_events: *const clap_output_events,
) -> nova_plugin_api::ParamFlushContext<'a> {
    let context = nova_plugin_api::ParamFlushContext::new(lists.lists());
    #[cfg(feature = "raw-forwarding")]
    // SAFETY: the host's own lists for the running `flush`, valid as long as the context,
    // which does not outlive the callback.
    let context = context.with_raw(unsafe {
        nova_plugin_api::RawParamFlushContext::new(in_events.cast(), out_events.cast())
    });
    context
}

fn parameter_flags(flags: ParamFlags) -> u32 {
    flag_bits(&[
        (flags.is_stepped, CLAP_PARAM_IS_STEPPED),
        (flags.is_periodic, CLAP_PARAM_IS_PERIODIC),
        (flags.is_hidden, CLAP_PARAM_IS_HIDDEN),
        (flags.is_readonly, CLAP_PARAM_IS_READONLY),
        (flags.is_bypass, CLAP_PARAM_IS_BYPASS),
        (flags.is_automatable, CLAP_PARAM_IS_AUTOMATABLE),
        (
            flags.is_automatable_per_note_id,
            CLAP_PARAM_IS_AUTOMATABLE_PER_NOTE_ID,
        ),
        (
            flags.is_automatable_per_key,
            CLAP_PARAM_IS_AUTOMATABLE_PER_KEY,
        ),
        (
            flags.is_automatable_per_channel,
            CLAP_PARAM_IS_AUTOMATABLE_PER_CHANNEL,
        ),
        (
            flags.is_automatable_per_port,
            CLAP_PARAM_IS_AUTOMATABLE_PER_PORT,
        ),
        (flags.is_modulatable, CLAP_PARAM_IS_MODULATABLE),
        (
            flags.is_modulatable_per_note_id,
            CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID,
        ),
        (
            flags.is_modulatable_per_key,
            CLAP_PARAM_IS_MODULATABLE_PER_KEY,
        ),
        (
            flags.is_modulatable_per_channel,
            CLAP_PARAM_IS_MODULATABLE_PER_CHANNEL,
        ),
        (
            flags.is_modulatable_per_port,
            CLAP_PARAM_IS_MODULATABLE_PER_PORT,
        ),
        (flags.requires_process, CLAP_PARAM_REQUIRES_PROCESS),
        (flags.is_enum, CLAP_PARAM_IS_ENUM),
    ])
}
