//! The rack editor's commands (`@freqlab/nova-host-kit` calls them).
//!
//! | Command | Arguments | Returns |
//! | --- | --- | --- |
//! | `rack.hello` | | `{ name, kind, audio, macros, badge, inputs, outputs }`: `kind` is `effect`, `instrument` or `note-effect`, `audio` false for a rack without buses; `inputs` and `outputs` are the buses as `{ name, channels, kind, positions }` (see `buses`) |
//! | `rack.status` | | the selected slot's `state` (`empty`, `live`, `reloading`, `standby`, `placeholder`), `standby` (why), `offer`, `bound`, the hosted plugin, placeholder, crash, error, watch, pinned, autoFollow, `isolationChoice` (whether the user may change it: a product's [`HostingPolicy`](crate::HostingPolicy) may decide), loading state (`loading`: `name`, `seconds`, `background`, or `null`) and `adapted` (the hosted plugin's buses differ from the rack's, so the routing converts); the rack's bypass, latency, `editorWindowChoice`, editor, scan and `notes` (notes went through since the last status); the chain as `topology` (steps, each `{ slot }` or `{ split: [[slot, ...], ...] }`), `selected`, `chainError` (why the last added slot's plugin didn't load), and `slots`: each slot's fields as the selected slot's above, with `id`, `role` (`source` or `processor`), `placed` (false while its first plugin loads), `bypass` and `solo` (the user's), `mix`, `bypassed` (as bypass and solo make it) and `muted` (its lane is left out) |
//! | `rack.catalog.query` | `query?` (a `CatalogQuery`; everything without one) | `{ entries, vendors, failures, progress, sources }`: every source's matching entries |
//! | `rack.catalog.rescan` | `full?`, `retry?` (paths) | `{ ok }` |
//! | `rack.catalog.stop` | | `{ ok }`: stops the running scan, keeping what it found |
//! | `rack.catalog.skip` | `path` | `{ ok }`: skips a file in the running scan, blocking it until retried |
//! | `rack.catalog.favourite` | `identifier`, `favourite` | `{ ok }` |
//! | `rack.load` | `identifier`, `source?` | `{ ok }` once it is loading, or an error known at once: out of process it loads in the background, in process once the editor has drawn that it loads; the status's `loading` says so meanwhile, and a later failure lands in its `error` |
//! | `rack.load.cancel` | | `{ cancelled }`: gives up the plugin loading; the current one stays |
//! | `rack.presets` | | `{ plugin, user, current, canSave, canSaveToPlugin }`: the hosted plugin's presets (its own, then its preset files; each `{ name, category, creator, factory, preset }`), the user's preset names, the one loaded last, whether user presets can be kept, and whether the plugin keeps presets saved through it |
//! | `rack.presets.load` | `preset` (a `preset` from `rack.presets`) | `{ ok }`: only a preset the list gave |
//! | `rack.presets.loadUser` | `name` | `{ ok }`: the user's preset into the hosted plugin |
//! | `rack.presets.save` | `name` | `{ ok }`: the hosted plugin's state as the user's preset `name` |
//! | `rack.presets.delete` | `name` | `{ ok }` |
//! | `rack.presets.saveToPlugin` | `name` | `{ ok }`: the hosted plugin's state as its own preset `name`, where it keeps them (`canSaveToPlugin`) |
//! | `rack.presets.deleteFromPlugin` | `preset` (a user's `preset` from `rack.presets`) | `{ ok }`: only one the list gave that isn't the plugin's factory preset |
//! | `rack.reload` / `rack.unload` | | `{ ok }` |
//! | `rack.rollback` | | `{ ok }`: loads the last build that worked again, with its state and mapping |
//! | `rack.changes` | | what the last new build changed ([`ChangeSummary`](crate::changes::ChangeSummary)), or `null` |
//! | `rack.placeholder.loadPath` | | `{ ok }`: loads a missing plugin from its saved path, only inside the standard plugin folders or a bundle approved here |
//! | `rack.watch` | `on` | `{ ok }`: reload when the bundle changes |
//! | `rack.watch.bundle` | `path` | loads a bundle (a `nova build` output) and watches it |
//! | `rack.devBuilds` | `project` | `{ bundles }`: `nova build` outputs of that project folder |
//! | `rack.pin` | `on` | `{ ok }`: sources may not switch the plugin |
//! | `rack.autoFollow` | `on` | `{ ok }`: follow a source to another identity without asking |
//! | `rack.follow` | | `{ ok }`: follow the source to what it offers (standby or an offer) |
//! | `rack.stay` | | `{ ok }`: stay with the current build (leaves standby, declines the offer) |
//! | `rack.bypass` | `on` | `{ ok }`: the rack's bypass parameter, as the host would set it |
//! | `rack.isolation` | `mode` (`in-process`, `out-of-process`) | `{ ok }`: reloads in that mode |
//! | `rack.editorWindow` | `mode` (`attached`, `separate`) | `{ ok }`: where the hosted editor shows: in the rack's window (kept over it, moving with it, when it can't embed), or in a window of its own, in process too |
//! | `rack.latency` | `mode` (`{ mode: "exact" }`, `{ mode: "exact-when-stopped" }` or `{ mode: "fixed", samples }`) | `{ ok }` |
//! | `rack.macros` | | `{ macros: [{ index, name, value, slot, paramId, paramName, present, flag }], params, paramMenu }`; `flag` is `null`, `{ kind: "ambiguous", why, candidates: [{ paramId, name }] }` or `{ kind: "clamped", from, to }`; `paramMenu` is the rack's items for a parameter, as in a plugin's context menu |
//! | `rack.params.action` | `paramId`, `action` | `{ ok }`: does one of `paramMenu`'s items for the parameter, as picking it in the plugin's own menu would |
//! | `rack.macros.map` | `index`, `paramId` (`null` unmaps) | `{ ok }` |
//! | `rack.macros.accept` | `index` | `{ ok }`: settles a flagged macro as suggested (its first candidate, or the clamped value) |
//! | `rack.macros.auto` | | `{ ok }` |
//! | `rack.matrix` | | `{ input, output, inputCustom, outputCustom, rackInputs, rackOutputs, pluginInputs, pluginOutputs }`; `inputCustom` and `outputCustom` say the user set that matrix; the buses as in `rack.hello` |
//! | `rack.matrix.set` | `input` (bool), `matrix` (`null` resets) | `{ ok }` |
//! | `rack.diagnostics` | | the [`Diagnostics`](crate::diagnostics::Diagnostics) |
//! | `rack.editor.focus` | | `{ ok }`: brings a floating editor to the front |
//! | `rack.editor.open` | | `{ ok }`: opens the hosted editor again (after the user closed it) |
//! | `rack.ui.drawer` | `open` (bool) | `{ ok }`: a drawer covers the hosted editor |
//! | `rack.controls` | `bypass` (`[x, y, width, height]` in CSS px from the editor's top-left, or `null`) | `{ ok }`: where the bypass button is, for VST3 `IParameterFinder` |
//! | `rack.kill` | | `{ ok }`: ends an out-of-process plugin's helper (to try crash handling) |
//! | `rack.chain.add` | `at`, `identifier`, `source?` | `{ slot }`: a new slot loading the plugin as `rack.load` does; it joins the chain at `at` and is selected once loaded, and goes if the load fails |
//! | `rack.chain.remove` | `slot` | `{ ok }`: its macros are unmapped and the slot beside it selected; the only slot is emptied instead |
//! | `rack.chain.move` | `slot`, `to` | `{ ok }`: `to` is a place as the chain is without the slot |
//! | `rack.slot.select` | `slot` | `{ ok }`: the editor shows this slot |
//! | `rack.slot.bypass` / `rack.slot.solo` | `slot`, `on` | `{ ok }`: solo bypasses every other slot that isn't an instrument and leaves the lanes beside it out |
//! | `rack.slot.mix` | `slot`, `mix` (0 to 1) | `{ ok }`: the plugin's share of the slot's output |
//! | `rack.menu.choose` | `choice` (`{ Host: action }`, `{ Plugin: action }` or `"Dismissed"`) | `{ ok }`: what the user did with the menu a plugin asked for (status `menu`) |
//! | `rack.learn` | `index` | `{ ok }`: the next MIDI controller that moves drives macro `index` (status `learning`) |
//! | `rack.learn.cancel` | | `{ ok }`: stops learning |
//! | `rack.learn.forget` | `index` | `{ ok }`: the controllers bound to macro `index` no longer drive it |
//!
//! A place in the chain (`at`, `to`) is `{ step }` (a step of its own at that index),
//! `{ lane: { split, lane, index } }` (into a split's lane; a lane one past the last is a
//! new lane), `{ parallelTo: slot }` (in a lane of its own just after that slot's) or
//! `{ parallelBefore: slot }` (just before it). In an
//! instrument rack the instruments start the chain: a place that would put one further
//! along is refused.
//!
//! The commands about one slot's plugin (`rack.load`, `rack.load.cancel`, `rack.presets*`,
//! `rack.reload`, `rack.unload`, `rack.rollback`, `rack.changes`,
//! `rack.placeholder.loadPath`, `rack.watch*`, `rack.pin`, `rack.autoFollow`,
//! `rack.follow`, `rack.stay`, `rack.isolation`, `rack.macros`, `rack.macros.map`,
//! `rack.macros.auto`, `rack.params.action`, `rack.matrix*`, `rack.diagnostics`, `rack.kill`) take a `slot?`,
//! the selected slot when left out. `rack.macros` lists that slot's parameters and each
//! macro's `slot`.
//!
//! An argument of the wrong type is an error, whether or not the command needs it
//! (`?` marks the ones it can do without).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use nova_plugin_host::{PortLayout, PortShape};

use super::layout::RackLayout;
use super::shared::{Main, NO_SLOT, RackSlot, Shared, Wanted};
use crate::catalog::{CatalogQuery, query, vendors};
use crate::matrix::ChannelMatrix;
use crate::plugin::{EditorWindow, Isolation};
use crate::slot::{LatencyMode, Slot};
use crate::slot_graph::SlotId;
use crate::source::PluginSource;

mod chain;
mod status;

/// Every command, for registering them with the WebView.
pub const COMMANDS: &[&str] = &[
    "rack.hello",
    "rack.status",
    "rack.catalog.query",
    "rack.catalog.rescan",
    "rack.catalog.stop",
    "rack.catalog.skip",
    "rack.catalog.favourite",
    "rack.load",
    "rack.load.cancel",
    "rack.presets",
    "rack.presets.load",
    "rack.presets.loadUser",
    "rack.presets.save",
    "rack.presets.delete",
    "rack.presets.saveToPlugin",
    "rack.presets.deleteFromPlugin",
    "rack.reload",
    "rack.unload",
    "rack.rollback",
    "rack.changes",
    "rack.placeholder.loadPath",
    "rack.watch",
    "rack.watch.bundle",
    "rack.devBuilds",
    "rack.pin",
    "rack.autoFollow",
    "rack.follow",
    "rack.stay",
    "rack.bypass",
    "rack.isolation",
    "rack.editorWindow",
    "rack.latency",
    "rack.macros",
    "rack.macros.map",
    "rack.macros.accept",
    "rack.macros.auto",
    "rack.params.action",
    "rack.matrix",
    "rack.matrix.set",
    "rack.diagnostics",
    "rack.editor.focus",
    "rack.editor.open",
    "rack.ui.drawer",
    "rack.controls",
    "rack.kill",
    "rack.chain.add",
    "rack.chain.remove",
    "rack.chain.move",
    "rack.slot.select",
    "rack.slot.bypass",
    "rack.slot.solo",
    "rack.slot.mix",
    "rack.menu.choose",
    "rack.learn",
    "rack.learn.cancel",
    "rack.learn.forget",
];

fn arg<T: serde::de::DeserializeOwned>(args: &Value, key: &str) -> Result<T, String> {
    serde_json::from_value(args.get(key).cloned().unwrap_or(Value::Null))
        .map_err(|error| format!("argument `{key}`: {error}"))
}

/// An argument the command can do without: `None` when absent or `null`.
fn optional<T: serde::de::DeserializeOwned>(args: &Value, key: &str) -> Result<Option<T>, String> {
    arg(args, key)
}

/// Buses for the editor: `{ channels, kind, positions }`, `kind` one of `mono`, `stereo`,
/// `surround`, `ambisonic` or `channels` (a count alone), `positions` each channel's CLAP
/// speaker position for a surround bus, else `null`.
fn buses(shapes: &[PortShape]) -> Value {
    named_buses(shapes, &[])
}

/// [`buses`] with each bus's name, `name`, from `names` (the rack's own buses).
fn named_buses(shapes: &[PortShape], names: &[&str]) -> Value {
    shapes
        .iter()
        .enumerate()
        .map(|(index, shape)| {
            let kind = match shape.layout {
                PortLayout::Mono => "mono",
                PortLayout::Stereo => "stereo",
                PortLayout::Surround(_) => "surround",
                PortLayout::Ambisonic { .. } => "ambisonic",
                PortLayout::Channels => "channels",
            };
            let positions = match &shape.layout {
                PortLayout::Surround(positions) => json!(positions),
                _ => Value::Null,
            };
            let mut bus =
                json!({ "channels": shape.channels, "kind": kind, "positions": positions });
            if let Some(name) = names.get(index) {
                bus["name"] = json!(name);
            }
            bus
        })
        .collect()
}

/// The rack's bus names, inputs then outputs.
fn rack_bus_names(shared: &Shared) -> (Vec<&'static str>, Vec<&'static str>) {
    let spec = shared.spec;
    (
        RackLayout::names(spec.kind, &spec.audio, true),
        RackLayout::names(spec.kind, &spec.audio, false),
    )
}

fn ok() -> Value {
    json!({ "ok": true })
}

/// The slot a command is for: its `slot` argument, else the selected slot.
fn slot_arg(main: &Main, args: &Value) -> Result<SlotId, String> {
    main.slot_or_selected(optional(args, "slot")?)
}

/// What the rack keeps for the slot a command is for ([`slot_arg`]).
fn slot_mut<'a>(main: &'a mut Main, args: &Value) -> Result<&'a mut RackSlot, String> {
    let id = slot_arg(main, args)?;
    main.slots.get_mut(&id).ok_or_else(|| NO_SLOT.to_owned())
}

/// The commands that change what the rack saves in the host's project. The host is told
/// its project changed after each one that succeeds, here and nowhere else in the
/// commands, so an edit made in the rack's editor is never lost on close.
const CHANGES_SAVED_STATE: &[&str] = &[
    "rack.load",
    "rack.presets.load",
    "rack.presets.loadUser",
    "rack.reload",
    "rack.unload",
    "rack.rollback",
    "rack.placeholder.loadPath",
    "rack.watch",
    "rack.watch.bundle",
    "rack.pin",
    "rack.autoFollow",
    "rack.follow",
    "rack.bypass",
    "rack.isolation",
    "rack.editorWindow",
    "rack.latency",
    "rack.macros.map",
    "rack.macros.accept",
    "rack.macros.auto",
    "rack.params.action",
    "rack.matrix.set",
    "rack.chain.add",
    "rack.chain.remove",
    "rack.chain.move",
    "rack.slot.bypass",
    "rack.slot.solo",
    "rack.slot.mix",
    "rack.learn.forget",
];

/// The commands that decide what code runs on this machine and how far it is trusted
/// (loading a bundle by path, which approves it; in-process hosting; ending the helper
/// process), and those that replace or delete the user's presets. They stand for a click by the local user, which only holds while the
/// editor's script can't be steered from outside ([`RackSpec::network`](super::RackSpec)).
const LOCAL_USER_ONLY: &[&str] = &[
    "rack.watch.bundle",
    "rack.isolation",
    "rack.kill",
    // They replace or delete what the user saved.
    "rack.presets.save",
    "rack.presets.delete",
    "rack.presets.saveToPlugin",
    "rack.presets.deleteFromPlugin",
];

fn allowed(network: &super::RackNetwork, name: &str) -> Result<(), String> {
    if network.lets_script_connect() && LOCAL_USER_ONLY.contains(&name) {
        return Err(format!(
            "{name} isn't available in an editor with network access"
        ));
    }
    Ok(())
}

/// Runs one command on the main thread.
pub(crate) fn run(
    main: &mut Main,
    shared: &Shared,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    allowed(&shared.spec.network, name)?;
    let result = dispatch(main, shared, name, args);
    if result.is_ok() && CHANGES_SAVED_STATE.contains(&name) {
        shared.host_state.mark_dirty();
    }
    result
}

fn dispatch(main: &mut Main, shared: &Shared, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "rack.hello" => {
            let (inputs, outputs) = shared.layout().shapes();
            let (input_names, output_names) = rack_bus_names(shared);
            Ok(json!({
                "name": shared.spec.name,
                "kind": match shared.spec.kind {
                    super::RackKind::Effect => "effect",
                    super::RackKind::Instrument => "instrument",
                    super::RackKind::NoteEffect => "note-effect",
                },
                "audio": !inputs.is_empty() || !outputs.is_empty(),
                "macros": shared.macros.len(),
                "badge": main.badge,
                "inputs": named_buses(&inputs, &input_names),
                "outputs": named_buses(&outputs, &output_names),
            }))
        }
        "rack.status" => Ok(status::status(main, shared)),
        "rack.catalog.query" => {
            let wanted: CatalogQuery = optional(args, "query")?.unwrap_or_default();
            let installed: Vec<_> = main.installed.entries();
            let all: Vec<_> = installed
                .into_iter()
                .chain(
                    main.slots
                        .values()
                        .filter_map(|slot| slot.dev.as_ref())
                        .flat_map(|dev| dev.entries()),
                )
                .chain(main.extra.iter().flat_map(|source| source.entries()))
                .collect();
            let plain: Vec<_> = all.iter().map(|entry| entry.entry.clone()).collect();
            // Where two sources list the same file, the first is shown.
            let mut listed = HashMap::with_capacity(all.len());
            for entry in &all {
                listed
                    .entry((&entry.entry.identifier, &entry.entry.path))
                    .or_insert(entry);
            }
            let entries: Vec<_> = query(&plain, &wanted)
                .into_iter()
                .filter_map(|found| listed.get(&(&found.identifier, &found.path)).copied())
                .collect();
            let mut sources = vec![main.installed.name().to_owned()];
            for dev in main.slots.values().filter_map(|slot| slot.dev.as_ref()) {
                let name = dev.name().to_owned();
                if !sources.contains(&name) {
                    sources.push(name);
                }
            }
            sources.extend(main.extra.iter().map(|s| s.name().to_owned()));
            Ok(json!({
                "entries": entries,
                "vendors": vendors(&plain),
                "failures": main.installed.catalog().failures(),
                "progress": main.installed.catalog().progress(),
                "sources": sources,
            }))
        }
        "rack.catalog.rescan" => {
            let full: bool = optional(args, "full")?.unwrap_or(false);
            let retry: Vec<PathBuf> = optional(args, "retry")?.unwrap_or_default();
            main.installed.catalog_mut().rescan(full, &retry);
            Ok(ok())
        }
        "rack.catalog.stop" => {
            main.installed.catalog_mut().stop_scan();
            Ok(ok())
        }
        "rack.catalog.skip" => {
            let path: PathBuf = arg(args, "path")?;
            main.installed.catalog().skip(&path);
            Ok(ok())
        }
        "rack.catalog.favourite" => {
            let identifier: String = arg(args, "identifier")?;
            let favourite: bool = arg(args, "favourite")?;
            main.installed
                .catalog_mut()
                .set_favourite(&identifier, favourite);
            Ok(ok())
        }
        "rack.load" => {
            let identifier: String = arg(args, "identifier")?;
            let source: Option<String> = optional(args, "source")?;
            let id = slot_arg(main, args)?;
            main.pick(shared, id, Wanted::plugin(&identifier, source.as_deref()))?;
            Ok(ok())
        }
        "rack.load.cancel" => {
            let id = slot_arg(main, args)?;
            Ok(json!({ "cancelled": main.cancel_load(shared, id) }))
        }
        "rack.presets" => main.preset_list(slot_arg(main, args)?),
        "rack.presets.load" => {
            let preset: nova_plugin_host::PresetRef = arg(args, "preset")?;
            let id = slot_arg(main, args)?;
            main.load_plugin_preset(id, &preset).map(|()| ok())
        }
        "rack.presets.loadUser" => {
            let name: String = arg(args, "name")?;
            let id = slot_arg(main, args)?;
            main.load_user_preset(id, &name).map(|()| ok())
        }
        "rack.presets.save" => {
            let name: String = arg(args, "name")?;
            let id = slot_arg(main, args)?;
            main.save_user_preset(id, &name).map(|()| ok())
        }
        "rack.presets.delete" => {
            let name: String = arg(args, "name")?;
            let id = slot_arg(main, args)?;
            main.delete_user_preset(id, &name).map(|()| ok())
        }
        "rack.presets.saveToPlugin" => {
            let name: String = arg(args, "name")?;
            let id = slot_arg(main, args)?;
            main.save_plugin_preset(id, &name).map(|()| ok())
        }
        "rack.presets.deleteFromPlugin" => {
            let preset: nova_plugin_host::PresetRef = arg(args, "preset")?;
            let id = slot_arg(main, args)?;
            main.delete_plugin_preset(id, &preset).map(|()| ok())
        }
        "rack.reload" => main.reload(shared, slot_arg(main, args)?).map(|()| ok()),
        "rack.rollback" => main.roll_back(shared, slot_arg(main, args)?).map(|()| ok()),
        "rack.changes" => {
            let changes = main
                .slots
                .get(&slot_arg(main, args)?)
                .and_then(|slot| slot.changes.as_ref());
            serde_json::to_value(changes).map_err(|e| e.to_string())
        }
        "rack.placeholder.loadPath" => {
            let id = slot_arg(main, args)?;
            main.load_placeholder_path(shared, id).map(|()| ok())
        }
        "rack.unload" => {
            let id = slot_arg(main, args)?;
            main.unload(shared, id);
            Ok(ok())
        }
        "rack.watch" => {
            let on: bool = arg(args, "on")?;
            let id = slot_arg(main, args)?;
            main.set_watch(id, on);
            Ok(ok())
        }
        "rack.watch.bundle" => {
            let path: PathBuf = arg(args, "path")?;
            let id = slot_arg(main, args)?;
            main.watch_bundle(shared, id, path).map(|()| ok())
        }
        "rack.devBuilds" => {
            let project: PathBuf = arg(args, "project")?;
            Ok(json!({ "bundles": crate::watch::nova_build_outputs(&project) }))
        }
        "rack.pin" => {
            let on: bool = arg(args, "on")?;
            let slot = slot_mut(main, args)?;
            slot.settings.pinned = on;
            slot.binding.pinned = on;
            Ok(ok())
        }
        "rack.autoFollow" => {
            let on: bool = arg(args, "on")?;
            let slot = slot_mut(main, args)?;
            slot.settings.auto_follow = on;
            slot.binding.auto_follow = on;
            Ok(ok())
        }
        "rack.follow" => main
            .follow_source(shared, slot_arg(main, args)?)
            .map(|()| ok()),
        "rack.stay" => {
            let id = slot_arg(main, args)?;
            main.stay(id);
            Ok(ok())
        }
        "rack.bypass" => {
            let on: bool = arg(args, "on")?;
            shared.bypass.store(on, Ordering::Release);
            main.sync_bypass(shared);
            shared
                .host_params
                .rescan(nova_plugin_api::ParamRescanFlags::VALUES);
            Ok(ok())
        }
        "rack.isolation" => {
            let mode: Isolation = arg(args, "mode")?;
            let id = slot_arg(main, args)?;
            main.set_isolation(shared, id, mode).map(|()| ok())
        }
        "rack.editorWindow" => {
            let mode: EditorWindow = arg(args, "mode")?;
            main.set_editor_window(shared, mode).map(|()| ok())
        }
        "rack.latency" => {
            let mode: LatencyMode = arg(args, "mode")?;
            if let LatencyMode::Fixed { samples } = mode
                && samples > crate::snapshot::MAX_LATENCY_BUDGET
            {
                return Err(format!(
                    "a latency budget of at most {} samples",
                    crate::snapshot::MAX_LATENCY_BUDGET
                ));
            }
            main.settings.latency = mode;
            main.graph.set_latency_mode(mode);
            main.request_latency_restart(shared);
            Ok(ok())
        }
        "rack.macros" => {
            let values: Vec<f64> = shared.macros.iter().map(|cell| cell.value.get()).collect();
            let labels = main.slot_labels();
            let macros: Vec<Value> = main
                .macros
                .slots()
                .iter()
                .enumerate()
                .map(|(index, slot)| {
                    let target = slot.target.as_ref();
                    json!({
                        "index": index,
                        "name": main.macros.name_with(index, |slot| labels.get(&slot).cloned()),
                        "value": values.get(index).copied().unwrap_or(slot.value),
                        "slot": target.map(|t| t.slot),
                        "paramId": target.map(|t| t.param_id()),
                        "paramName": target.map(|t| t.name()),
                        "present": target.is_some_and(|t| t.present),
                        "flag": target.and_then(|t| t.flag.as_ref()),
                    })
                })
                .collect();
            let id = slot_arg(main, args)?;
            let params: Vec<Value> = main
                .graph
                .slot(id)
                .and_then(Slot::plugin)
                .map(|plugin| plugin.params())
                .unwrap_or_default()
                .into_iter()
                .filter(crate::macros::is_mappable)
                .map(|p| json!({ "id": p.id, "name": p.name, "module": p.module }))
                .collect();
            Ok(json!({
                "macros": macros,
                "params": params,
                "paramMenu": super::shared::param_menu(main.macros.len()),
            }))
        }
        "rack.params.action" => {
            let id = slot_arg(main, args)?;
            let param: u32 = arg(args, "paramId")?;
            let action: u32 = arg(args, "action")?;
            match main.param_action(shared, id, param, action)? {
                true => Ok(ok()),
                false => Err(format!("the rack has no action {action}")),
            }
        }
        "rack.macros.map" => {
            let index: usize = arg(args, "index")?;
            let param: Option<u32> = arg(args, "paramId")?;
            if index >= main.macros.len() {
                return Err(format!("no macro {index}"));
            }
            match param {
                None => main.macros.unmap(index),
                Some(param) => {
                    let id = slot_arg(main, args)?;
                    let plugin = main
                        .graph
                        .slot(id)
                        .and_then(Slot::plugin)
                        .ok_or("no plugin loaded")?;
                    let info = plugin
                        .params()
                        .into_iter()
                        .find(|p| p.id == param)
                        .ok_or_else(|| format!("the plugin has no parameter {param}"))?;
                    let current = plugin.param_value(param);
                    main.macros.map(index, id, &info, current);
                }
            }
            main.sync_macros(shared);
            Ok(ok())
        }
        "rack.macros.accept" => {
            let index: usize = arg(args, "index")?;
            // The parameters of the plugin the macro is mapped to.
            let params = main
                .macros
                .slot(index)
                .and_then(|slot| slot.target.as_ref())
                .and_then(|target| main.graph.slot(target.slot))
                .and_then(Slot::plugin)
                .map(|plugin| plugin.params())
                .unwrap_or_default();
            main.macros
                .accept(index, &params)
                .map_err(|e| e.to_string())?;
            main.sync_macros(shared);
            Ok(ok())
        }
        "rack.macros.auto" => {
            let id = slot_arg(main, args)?;
            if let Some(plugin) = main.graph.slot(id).and_then(Slot::plugin) {
                let params = plugin.params();
                main.macros
                    .auto_map(id, &params, |param| plugin.param_value(param));
            }
            main.sync_macros(shared);
            Ok(ok())
        }
        "rack.matrix" => {
            let slot = main.graph.slot(slot_arg(main, args)?).ok_or(NO_SLOT)?;
            let (input, output) = slot.matrices();
            let (plugin_inputs, plugin_outputs) = slot
                .plugin_buses()
                .map(|(i, o)| (buses(i), buses(o)))
                .unwrap_or_else(|| (json!([]), json!([])));
            // The slot's buses: the matrices' size, until the next activation takes a layout
            // the host chose since.
            let config = slot.config();
            let (input_names, output_names) = rack_bus_names(shared);
            let rack_inputs = named_buses(&config.inputs, &input_names);
            let rack_outputs = named_buses(&config.outputs, &output_names);
            let (user_input, user_output) = slot.user_matrices();
            Ok(json!({
                "input": input,
                "output": output,
                "inputCustom": user_input.is_some(),
                "outputCustom": user_output.is_some(),
                "rackInputs": rack_inputs,
                "rackOutputs": rack_outputs,
                "pluginInputs": plugin_inputs,
                "pluginOutputs": plugin_outputs,
            }))
        }
        "rack.matrix.set" => {
            let input: bool = arg(args, "input")?;
            let matrix: Option<ChannelMatrix> = arg(args, "matrix")?;
            let matrix = matrix
                .map(ChannelMatrix::validated)
                .transpose()
                .map_err(|e| e.to_string())?;
            let id = slot_arg(main, args)?;
            main.graph
                .slot_mut(id)
                .ok_or(NO_SLOT)?
                .set_matrix(input, matrix)
                .map_err(|e| e.to_string())?;
            Ok(ok())
        }
        "rack.diagnostics" => {
            let id = slot_arg(main, args)?;
            let mut diagnostics = main
                .graph
                .slot_mut(id)
                .map(Slot::diagnostics)
                .unwrap_or_default();
            // What the host hears is the graph's, padded to a fixed budget.
            diagnostics.reported_latency = main.graph.reported_latency();
            serde_json::to_value(diagnostics).map_err(|e| e.to_string())
        }
        "rack.editor.focus" => {
            if let Some((editor, slot)) = main.editor_and_slot() {
                editor.focus_floating(slot);
            }
            Ok(ok())
        }
        "rack.editor.open" => {
            if let Some((editor, slot)) = main.editor_and_slot() {
                editor.plugin_changed(slot, shared);
            }
            Ok(ok())
        }
        "rack.ui.drawer" => {
            let open: bool = arg(args, "open")?;
            if let Some(editor) = main.editor.as_mut() {
                editor.set_drawer(open);
            }
            Ok(ok())
        }
        "rack.controls" => {
            main.bypass_box = arg(args, "bypass")?;
            Ok(ok())
        }
        "rack.kill" => {
            let id = slot_arg(main, args)?;
            if let Some(plugin) = main.graph.slot_mut(id).and_then(Slot::plugin_mut) {
                plugin.kill();
            }
            Ok(ok())
        }
        "rack.menu.choose" => {
            let choice: nova_plugin_host::MenuChoice = arg(args, "choice")?;
            main.choose_menu(choice).map(|()| ok())
        }
        "rack.learn" => {
            let index: usize = arg(args, "index")?;
            if index >= main.macros.len() {
                return Err(format!("no macro {index}"));
            }
            shared.midi_learn.learn(index);
            Ok(ok())
        }
        "rack.learn.cancel" => {
            shared.midi_learn.cancel();
            Ok(ok())
        }
        "rack.learn.forget" => {
            let index: usize = arg(args, "index")?;
            shared.midi_learn.unbind(index);
            Ok(ok())
        }
        other => chain::dispatch(main, shared, other, args),
    }
}

#[cfg(test)]
mod chain_tests;
#[cfg(test)]
mod tests;
