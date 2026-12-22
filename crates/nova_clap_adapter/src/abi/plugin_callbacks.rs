use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::Ordering;

use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_CONTINUE_IF_NOT_QUIET, CLAP_PROCESS_ERROR,
    CLAP_PROCESS_SLEEP, CLAP_PROCESS_TAIL, clap_process, clap_process_status,
};
use nova_format_runtime::Outcome;

use super::audio_buffers::audio_buffers;
use super::ffi::{ffi_bool, ffi_ptr, ffi_status, ffi_unit};
use super::{CallbackGuard, PluginInstanceState, PluginRuntime, plugin_extensions};
use crate::clap_wrapper_h::{CLAP_WRAPPER_HOST_INFORMATION, WrapperHostInformation};
use crate::host_proxy::query_extension;
use nova_plugin_api::{
    ActivateContext, LoadedFormat, PluginInstance, PluginInstanceContext, ProcessContext,
    ProcessStatus,
};

/// clap-wrapper's flavor string (`CLAP_WRAPPER_HOST_FLAVOR_*`) from its host-information
/// extension, `None` for hosts without it.
///
/// # Safety
///
/// `host` must be null or the plugin's valid `clap_host`, called no earlier than
/// `plugin.init`.
unsafe fn wrapper_flavor(host: *const clap_host) -> Option<String> {
    // SAFETY: the caller guarantees the host and the init-or-later timing `query_extension`
    // needs. clap-wrapper publishes this ID as a `WrapperHostInformation`, and the flavor
    // is a NUL-terminated string, copied before returning.
    unsafe {
        let extension =
            query_extension(host, CLAP_WRAPPER_HOST_INFORMATION)?.cast::<WrapperHostInformation>();
        let flavor = ((*extension).get_wrapper_flavor?)(host);
        (!flavor.is_null()).then(|| CStr::from_ptr(flavor).to_string_lossy().into_owned())
    }
}

/// The format the plugin is loaded as: clap-wrapper's flavor (`"vst3"`, `"auv2"`, `"auv3"`,
/// `"aax"`, `"standalone"`) when the host gives one, else what the host name's
/// `(CLAP-as-…)` suffix says, else CLAP.
fn loaded_format(flavor: Option<&str>, from_host_name: LoadedFormat) -> LoadedFormat {
    let from_flavor = |flavor: &str| match flavor {
        "vst3" => Some(LoadedFormat::Vst3),
        "auv2" => Some(LoadedFormat::Auv2),
        "auv3" => Some(LoadedFormat::Auv3),
        "aax" => Some(LoadedFormat::Aax),
        "standalone" => Some(LoadedFormat::Standalone),
        _ => None,
    };
    flavor.and_then(from_flavor).unwrap_or(from_host_name)
}

/// What the product is constructed with: the instance's host proxies, inert until the end
/// of `plugin.init`, and a host context that names the same `format`.
pub(super) fn instance_context(
    instance: &PluginInstanceState,
    format: LoadedFormat,
) -> PluginInstanceContext {
    let mut host_context = instance.host_context.clone();
    host_context.plugin_format = format;
    PluginInstanceContext {
        host_params: instance.host_params.clone(),
        host_state: instance.host_state.clone(),
        host_audio_ports: instance.host_audio_ports.clone(),
        host_note_ports: instance.host_note_ports.clone(),
        host_lifecycle: instance.host_lifecycle.clone(),
        host_gui: instance.host_gui.clone(),
        host_run_loop: instance.host_run_loop.clone(),
        host_context,
        format,
        processor_fault: instance.processor_fault.fault(),
    }
}

pub(super) unsafe extern "C" fn plugin_init(plugin: *const clap_plugin) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("plugin.init: missing plugin instance");
            return false;
        };
        let Some(_guard) = instance.try_enter_lifecycle() else {
            log::warn!("plugin.init: lifecycle is busy");
            return false;
        };
        if instance.runtime.get().is_some() || instance.core.lock().is_some() {
            log::warn!("plugin.init: plugin instance is already initialized");
            return false;
        }
        // SAFETY: the instance's own host pointer, and this is `plugin.init`, from which
        // CLAP allows host extension queries.
        let flavor = unsafe { wrapper_flavor(instance.host_raw()) };
        let format = loaded_format(flavor.as_deref(), instance.host_context.plugin_format);
        let context = instance_context(instance, format);
        let Some(mut core) = instance
            .registration
            .entry()
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(instance.plugin_id, context))
        else {
            log::warn!("plugin.init: product factory returned no plugin core");
            return false;
        };
        // Instance creation starts plugin logging before CLAP init. Emit immediately
        // after product construction so wrapper/host routing is visible before
        // capability queries or GUI attachment.
        let host = instance.host_context.host();
        log::info!(
            "plugin.init: host_context host=\"{}\" process=\"{}\" format={:?} clap_host_name=\"{}\"",
            host.display_name,
            host.process_name,
            format,
            instance.clap_host_name.as_deref().unwrap_or("")
        );

        // Capabilities freeze during CLAP init, where host extension queries become legal;
        // later get_extension callbacks answer without taking the core lock.
        let (runtime, inactive_processor) = match PluginRuntime::freeze(core.as_mut()) {
            Ok(frozen) => frozen,
            Err(error) => {
                log::warn!("plugin.init: inactive processor creation failed: {error}");
                return false;
            }
        };
        debug_assert!(
            runtime.latency.is_some(),
            "plugins should provide a latency extension because wrapper builds, especially AAX, expect it during activation; return zero latency when no delay is required"
        );
        if cfg!(not(debug_assertions)) && runtime.latency.is_none() {
            log::warn!(
                "plugin.init: plugin has no latency extension; exposing zero-latency wrapper fallback"
            );
        }
        if instance.runtime.set(runtime).is_err() {
            log::warn!("plugin.init: runtime was already initialized");
            return false;
        }
        // Set with the runtime, which is what lets the format-dependent callbacks answer.
        // A failed init leaves it unset, so a retry resolves it again.
        let _ = instance.loaded_format.set(format);
        instance.put_inactive_processor_blocking(inactive_processor);
        *instance.core.lock() = Some(core);
        // Product-held host extension proxies become live only after plugin capabilities are
        // frozen. This keeps legal init-time `get_extension` re-entry from observing a
        // partially initialized runtime.
        instance.host_gate.open();
        instance.host_lifecycle.ready();
        if let Some(core) = instance.call_core().as_mut() {
            core.host_extensions_ready();
        }
        instance.request_missed_main_thread_callback();
        true
    })
}

pub(super) unsafe extern "C" fn plugin_destroy(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("plugin.destroy: missing plugin instance");
            return;
        };
        let detach_in_adapter = instance.attached_main_thread;
        let registration = instance.registration;
        let Some(guard) = instance.enter_lifecycle_for_teardown() else {
            // The call this one was made from still uses the instance when it returns.
            log::error!(
                "plugin.destroy: refused from inside a call into the plugin on the same \
                 thread; the instance is not freed"
            );
            return;
        };
        // A background thread may be calling the host right now: this waits it out.
        instance.host_gate.close();

        if let Some(gui) = instance
            .runtime
            .get()
            .and_then(|runtime| runtime.gui.clone())
        {
            if let Some(_gui_callback) = instance.gui_callback_busy.try_lock() {
                if instance.enter_gui_lifecycle_thread("destroy") {
                    gui.main_thread().destroy();
                    instance.clear_gui_lifecycle_thread();
                }
            } else {
                log::error!(
                    "skipping GUI destroy during plugin destruction because another GUI callback is active"
                );
            }
        }

        if let Some(processor) = instance.take_processor_blocking() {
            let mut core = instance.call_core();
            if let Some(core) = core.as_mut() {
                match core.deactivate(processor) {
                    Ok(inactive) => drop(inactive),
                    Err(error) => log::warn!("plugin.destroy: plugin deactivate failed: {error}"),
                }
            } else {
                log::warn!("plugin.destroy: plugin core is not initialized");
                drop(processor);
            }
        } else {
            let inactive = if instance.runtime.get().is_some() {
                instance.take_inactive_processor_blocking()
            } else {
                instance.try_take_inactive_processor().flatten()
            };
            drop(inactive);
        }

        if let Some(core) = instance.call_core().as_mut() {
            core.destroy();
        }
        // After the product's own teardown, which may unregister them itself.
        instance.host_run_loop.close();

        drop(guard);
        // SAFETY: `from_plugin` found the instance, so `plugin` is the pointer
        // `into_host` returned. CLAP calls `destroy` once, after which the host makes no
        // further call on the plugin, and `guard` and every other use of `instance` ended
        // above.
        drop(unsafe { PluginInstanceState::reclaim(plugin) });
        if detach_in_adapter {
            registration.entry().detach_main_thread();
        }
        registration.runtime().release_instance();
    });
}

pub(super) unsafe extern "C" fn plugin_activate(
    plugin: *const clap_plugin,
    sample_rate: f64,
    min_frames_count: u32,
    max_frames_count: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("plugin.activate: missing plugin instance");
            return false;
        };
        let activated = activate(instance, sample_rate, min_frames_count, max_frames_count);
        instance.request_missed_main_thread_callback();
        activated
    })
}

fn activate(
    instance: &PluginInstanceState,
    sample_rate: f64,
    min_frames_count: u32,
    max_frames_count: u32,
) -> bool {
    let Some(_guard) = instance.try_enter_lifecycle() else {
        log::warn!("plugin.activate: lifecycle is busy");
        return false;
    };
    if instance.is_processor_active() {
        log::warn!("plugin.activate: plugin is already active");
        return false;
    }
    let Some(runtime) = instance.runtime.get() else {
        log::warn!("plugin.activate: plugin instance is not initialized");
        return false;
    };

    // Tried, not awaited: the core is locked while it is being called, so a host
    // that activates from inside one of the core's own requests would wait forever.
    let Some(mut core) = instance.try_call_core() else {
        log::warn!("plugin.activate: refused while the plugin core is being called");
        return false;
    };
    let Some(core) = core.as_mut() else {
        log::warn!("plugin.activate: plugin core is not initialized");
        return false;
    };
    let Some(inactive_processor) = instance.take_inactive_processor_blocking() else {
        log::warn!("plugin.activate: inactive processor is unavailable");
        return false;
    };

    let processor = match core.activate(
        ActivateContext {
            sample_rate,
            min_frames_count,
            max_frames_count,
            // CLAP reports the render mode through the render extension and the sample
            // type with each block.
            process_mode: None,
            sample_format: None,
            host_tail: runtime
                .tail
                .is_some()
                .then(|| instance.host_tail.create_handle())
                .flatten(),
        },
        inactive_processor,
    ) {
        Ok(result) => {
            if result.notifications.latency_changed {
                if runtime.latency.is_some() {
                    instance.host_latency.changed();
                } else {
                    log::warn!(
                        "plugin.activate: latency_changed requested without latency extension"
                    );
                }
            }
            result.processor
        }
        Err(error) => {
            log::warn!("plugin.activate: plugin activate failed: {error}");
            replace_lost_processor(instance, core.as_mut(), "plugin.activate");
            return false;
        }
    };

    // A fresh processor: clear any panic latch from the previous activation.
    instance.processor_fault.rearm();
    // A fresh processor: a reset or stop meant for the old one is moot.
    instance.reset_pending.store(false, Ordering::Release);
    instance.stop_pending.store(false, Ordering::Release);
    instance.put_processor_blocking(processor);
    true
}

/// A failed `activate` or `deactivate` consumed the processor it was given, leaving the
/// instance with neither an active nor an inactive one. Asks the core for a fresh inactive
/// processor so that the next `plugin.activate` has one to start from.
fn replace_lost_processor(
    instance: &PluginInstanceState,
    core: &mut dyn PluginInstance,
    callback: &str,
) {
    match core.initialize_processor() {
        Ok(inactive) => instance.put_inactive_processor_blocking(inactive),
        Err(error) => log::warn!(
            "{callback}: the plugin made no new processor after the failure, so it can't be \
             activated again: {error}"
        ),
    }
}

pub(super) unsafe extern "C" fn plugin_deactivate(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("plugin.deactivate: missing plugin instance");
            return;
        };
        deactivate(instance);
        instance.request_missed_main_thread_callback();
    });
}

/// Reclaims the active processor through the core. It must be back before the host hears
/// the deactivation is done, so a lifecycle call running on another thread is waited for.
/// From inside a call on this thread the wait would never end: the deactivation is put
/// off until that call returns ([`PluginInstanceState::run_missed_deactivate`]).
pub(super) fn deactivate(instance: &PluginInstanceState) {
    let Some(_guard) = instance.enter_lifecycle_for_teardown() else {
        log::warn!(
            "plugin.deactivate: called from inside a call into the plugin on the same \
             thread; put off until that call returns"
        );
        instance.defer_deactivate();
        return;
    };
    let Some(mut processor) = instance.take_processor_blocking() else {
        return;
    };
    // A stop the processor was too busy to take is made before it goes.
    if instance.stop_pending.swap(false, Ordering::AcqRel) {
        let _ = instance
            .processor_fault
            .run("plugin.stop_processing", || processor.stop_processing());
    }
    let mut core = instance.call_core();
    let Some(core) = core.as_mut() else {
        log::warn!("plugin.deactivate: plugin core is not initialized");
        return;
    };
    match core.deactivate(processor) {
        Ok(inactive) => instance.put_inactive_processor_blocking(inactive),
        Err(error) => {
            log::warn!("plugin.deactivate: plugin deactivate failed: {error}");
            replace_lost_processor(instance, core.as_mut(), "plugin.deactivate");
        }
    }
}

pub(super) unsafe extern "C" fn plugin_start_processing(plugin: *const clap_plugin) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rtwarn!("plugin.start_processing: missing plugin instance");
            return false;
        };
        // No processing flag is kept (`quirks`: wrappers don't pair start and stop with
        // activation): an active processor is what makes processing possible.
        let can_process = instance.is_processor_active();
        if !can_process {
            nova_log::rtwarn!("plugin.start_processing: no processor is available");
        }
        can_process
    })
}

pub(super) unsafe extern "C" fn plugin_stop_processing(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rtwarn!("plugin.stop_processing: missing plugin instance");
            return;
        };
        let ran = instance.with_processor_mut(|processor| {
            if let Some(processor) = processor {
                // Not made after a panic, and a panic here silences `process` from then
                // on, as one in `process` does.
                let _ = instance
                    .processor_fault
                    .run("plugin.stop_processing", || processor.stop_processing());
            }
        });
        if ran.is_none() {
            // Busy (`process` or a flush running on another thread, which a host must not
            // do while stopping): blocking the caller, possibly the audio thread, is no
            // option, so the next `process` or the deactivation makes it instead.
            instance.stop_pending.store(true, Ordering::Release);
            nova_log::rtdebug!(
                "plugin.stop_processing: processor busy; deferred to the next process"
            );
        }
    })
}

pub(super) unsafe extern "C" fn plugin_reset(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rtwarn!("plugin.reset: missing plugin instance");
            return;
        };
        let ran = instance.with_processor_mut(|processor| {
            if let Some(processor) = processor {
                // A panic here leaves the DSP half reset: the latch silences `process`
                // from then on, as a panic in `process` does.
                let _ = instance
                    .processor_fault
                    .run("plugin.reset", || processor.reset());
            } else {
                nova_log::rtdebug!("plugin.reset: no processor is available");
            }
        });
        if ran.is_none() {
            // Busy (process or flush running on another thread): run it at
            // the start of the next process call instead of dropping it.
            instance.reset_pending.store(true, Ordering::Release);
            nova_log::rtdebug!("plugin.reset: processor busy; deferred to the next process");
        }
    });
}

pub(super) unsafe extern "C" fn plugin_process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    ffi_status(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rterror!("plugin.process: missing plugin instance");
            return CLAP_PROCESS_ERROR;
        };

        // SAFETY: the host's process data, valid and unshared for the call, or null.
        let Some(process) = (unsafe { process.as_ref() }) else {
            nova_log::rtwarn!("plugin.process: null process pointer");
            return CLAP_PROCESS_SLEEP;
        };
        let _process_depth_guard = CallbackGuard::enter(&instance.rt_process_depth);
        // A block larger than the activation's max_frames_count is passed on:
        // the product splits it rather than failing the whole block (which loses its
        // events). Buffers are still validated against frames_count below.
        //
        // SAFETY: the host's event lists for this call, the output list written only by
        // this callback while it runs.
        let mut events = unsafe {
            super::events::ClapEventLists::for_block(
                process.in_events,
                process.out_events,
                process.frames_count,
            )
        };
        // SAFETY: `process` is the host's block: port arrays of the stated counts whose
        // channels hold `frames_count` samples for the call.
        let mut audio = match unsafe { audio_buffers(process) } {
            Ok(audio) => audio,
            Err(error) => {
                // Aliased buffers: zero the outputs so the host doesn't play
                // stale samples. A host that does this does it every block, so the log
                // backs off (the 1st, 2nd, 4th, 8th... refusal).
                //
                // SAFETY: as `audio_buffers` above.
                unsafe { super::audio_buffers::silence_refused_outputs(process, error) };
                let refused = instance.refused_blocks.fetch_add(1, Ordering::Relaxed) + 1;
                if refused.is_power_of_two() {
                    nova_log::rterror!(
                        "plugin.process: invalid audio buffers ({refused} blocks so far): {error}"
                    );
                }
                return CLAP_PROCESS_ERROR;
            }
        };

        // The audio callback never takes the `PluginInstance` lock. Processing is possible
        // while an `ActiveProcessor` exists; there is no separate flag. A wrapper that breaks
        // lifecycle ordering gets sleep or an error here, never a wait.
        instance
            .with_processor_mut(|processor| {
                let Some(processor) = processor else {
                    nova_log::rtdebug!("plugin.process: no processor is available");
                    // The host plays whatever is in its buffers: make that silence.
                    silence_outputs(&mut audio);
                    return CLAP_PROCESS_SLEEP;
                };

                let processed = instance.processor_fault.run("plugin.process", || {
                    // Loads first: a swap's read-modify-write only when a call waits.
                    if instance.stop_pending.load(Ordering::Relaxed)
                        && instance.stop_pending.swap(false, Ordering::AcqRel)
                    {
                        processor.stop_processing();
                    }
                    if instance.reset_pending.load(Ordering::Relaxed)
                        && instance.reset_pending.swap(false, Ordering::AcqRel)
                    {
                        processor.reset();
                    }
                    // SAFETY: the host's transport for the call, or null.
                    let transport = unsafe { process.transport.as_ref() }.map(|raw| {
                        let mut transport = super::events::transport_event(raw);
                        // -1 when the host has no steady clock.
                        transport.steady_time =
                            (process.steady_time >= 0).then_some(process.steady_time);
                        transport
                    });
                    let context =
                        ProcessContext::new(process.frames_count, audio, events.lists(), transport);
                    #[cfg(feature = "raw-forwarding")]
                    // SAFETY: `process` is the host's `clap_process`, valid for the call,
                    // which is as long as the context lives.
                    let context = context.with_raw(unsafe {
                        nova_plugin_api::RawProcessContext::new(
                            (process as *const clap_process).cast(),
                        )
                    });
                    processor.process(context)
                });
                let answered = match processed {
                    Outcome::Ran(answer) => instance
                        .processor_fault
                        .block_result("plugin.process", answer)
                        .ok_or(CLAP_PROCESS_ERROR),
                    Outcome::Panicked => Err(CLAP_PROCESS_ERROR),
                    Outcome::Latched => Err(CLAP_PROCESS_SLEEP),
                };
                match answered {
                    Ok(ProcessStatus::Continue) => CLAP_PROCESS_CONTINUE,
                    Ok(ProcessStatus::ContinueIfNotQuiet) => CLAP_PROCESS_CONTINUE_IF_NOT_QUIET,
                    Ok(ProcessStatus::Tail) => CLAP_PROCESS_TAIL,
                    Ok(ProcessStatus::Sleep) => CLAP_PROCESS_SLEEP,
                    Err(status) => {
                        // The buffers moved into the call, which is over or was never
                        // made: view them again to silence them.
                        //
                        // SAFETY: the host's block; no view of it is alive.
                        unsafe { silence_host_outputs(process) };
                        status
                    }
                }
            })
            .unwrap_or_else(|| {
                nova_log::rtwarn!(
                    "plugin.process: processor is busy (flush depth {})",
                    instance.rt_flush_depth.depth()
                );
                // The buffers moved into the closure that didn't run; view them again to
                // silence them, so the host doesn't play stale or uninitialised memory.
                //
                // SAFETY: the host's block; the closure and the view it owned are gone.
                unsafe { silence_host_outputs(process) };
                // Not SLEEP, which lets the host stop calling until the next event or
                // input: the processor is only held for a moment, and an instrument's
                // voices would hang until the next note.
                CLAP_PROCESS_CONTINUE
            })
    })
}

/// Silences a block whose buffers were already validated by `audio_buffers` and then given
/// away (to a processor that panicked, or to a call that never ran).
///
/// # Safety
///
/// As [`audio_buffers`]: `process` is the host's block for the running `process` call, and
/// no view made from it earlier in the call is still alive.
unsafe fn silence_host_outputs(process: &clap_process) {
    // SAFETY: guaranteed by the caller.
    if let Ok(mut audio) = unsafe { audio_buffers(process) } {
        silence_outputs(&mut audio);
    }
}

fn silence_outputs(audio: &mut nova_plugin_api::AudioProcessBuffer<'_>) {
    use nova_plugin_api::AudioPortChannels;
    for mut port in audio.port_pairs() {
        match port.channels() {
            Ok(AudioPortChannels::F32(mut channels)) => {
                for mut pair in channels.iter_mut() {
                    if let Some(output) = pair.output_mut() {
                        output.fill(0.0);
                    }
                }
            }
            Ok(AudioPortChannels::F64(mut channels)) => {
                for mut pair in channels.iter_mut() {
                    if let Some(output) = pair.output_mut() {
                        output.fill(0.0);
                    }
                }
            }
            Err(_) => {}
        }
    }
}

pub(super) unsafe extern "C" fn plugin_get_extension(
    plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    ffi_ptr(|| {
        if id.is_null() {
            nova_log::rtwarn!("plugin.get_extension: null extension id");
            return ptr::null();
        }
        // SAFETY: checked non-null; CLAP extension IDs are NUL-terminated strings.
        let id = unsafe { CStr::from_ptr(id) };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            nova_log::rtwarn!("plugin.get_extension: missing plugin instance");
            return ptr::null();
        };
        let runtime = instance.runtime.get();
        let extension = plugin_extensions::find(id, runtime);
        if runtime.is_none() && extension.is_none() {
            // `quirks`: wrappers ask while they build their native object. Null keeps those
            // calls non-blocking and never exposes half-frozen capabilities.
            nova_log::rtwarn!("plugin.get_extension: plugin instance is not initialized");
        }
        extension.unwrap_or(ptr::null())
    })
}

pub(super) unsafe extern "C" fn plugin_on_main_thread(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(instance) = (unsafe { PluginInstanceState::from_plugin(plugin) }) else {
            log::warn!("plugin.on_main_thread: missing plugin instance");
            return;
        };
        // Tried, not awaited: a host that answers `request_callback` synchronously, from
        // inside a call into the core, arrives here with the core already locked. The
        // callback is remembered and asked for again once that call has returned.
        let Some(mut core) = instance.try_call_core() else {
            log::debug!("plugin.on_main_thread: the plugin core is being called; deferred");
            instance
                .main_thread_callback_missed
                .store(true, Ordering::Release);
            return;
        };
        match core.as_mut() {
            Some(core) => core.on_main_thread(),
            None => log::warn!("plugin.on_main_thread: plugin core is not initialized"),
        }
        drop(core);
        instance.run_missed_deactivate();
        instance.request_missed_main_thread_callback();
    });
}

#[cfg(test)]
mod tests {
    use super::{LoadedFormat, loaded_format};

    #[test]
    fn the_wrapper_flavor_wins_over_the_host_name_suffix() {
        assert_eq!(
            loaded_format(Some("auv2"), LoadedFormat::Vst3),
            LoadedFormat::Auv2
        );
        assert_eq!(
            loaded_format(Some("standalone"), LoadedFormat::Clap),
            LoadedFormat::Standalone
        );
        assert_eq!(
            loaded_format(Some("auv3"), LoadedFormat::Auv2),
            LoadedFormat::Auv3
        );
        // Unknown flavor or none: the host name's suffix, then native CLAP.
        assert_eq!(
            loaded_format(Some("lv2"), LoadedFormat::Aax),
            LoadedFormat::Aax
        );
        assert_eq!(loaded_format(None, LoadedFormat::Vst3), LoadedFormat::Vst3);
        assert_eq!(loaded_format(None, LoadedFormat::Clap), LoadedFormat::Clap);
    }
}
