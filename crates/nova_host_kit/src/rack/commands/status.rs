//! `rack.status`: the rack, its chain, and every slot; the selected slot's fields again at
//! the top level, for an editor that shows one slot.

use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};

use super::{Main, Shared};
use crate::binding::SlotState;
use crate::plugin::EditorState;
use crate::slot::Slot;
use crate::slot_graph::{Bypassing, SlotId};

/// The rack's status (see the commands' table).
pub(super) fn status(main: &Main, shared: &Shared) -> Value {
    let Bypassing { bypassed, muted } = main.bypassing();
    let placed: Vec<SlotId> = main.topology.slots().collect();
    let unplaced = main.slots.keys().filter(|id| !placed.contains(id));
    let slots: Vec<Value> = placed
        .iter()
        .chain(unplaced)
        .filter_map(|&id| {
            let rack_slot = main.slots.get(&id)?;
            let mut fields = slot_fields(main, Some(id));
            fields.extend([
                ("id".to_owned(), json!(id)),
                ("role".to_owned(), json!(rack_slot.role)),
                ("placed".to_owned(), json!(rack_slot.is_placed())),
                ("bypass".to_owned(), json!(rack_slot.settings.bypass)),
                ("solo".to_owned(), json!(rack_slot.settings.solo)),
                (
                    "mix".to_owned(),
                    json!(main.graph.slot(id).map_or(1.0, Slot::mix)),
                ),
                ("bypassed".to_owned(), json!(bypassed.contains(&id))),
                ("muted".to_owned(), json!(muted.contains(&id))),
            ]);
            Some(Value::Object(fields))
        })
        .collect();
    let mut status = slot_fields(main, main.selected);
    status.extend([
        ("topology".to_owned(), json!(main.topology)),
        ("selected".to_owned(), json!(main.selected)),
        ("slots".to_owned(), Value::Array(slots)),
        ("chainError".to_owned(), json!(main.chain_error)),
        (
            "menu".to_owned(),
            main.menu.as_ref().map_or(Value::Null, |menu| menu.status()),
        ),
        ("learning".to_owned(), json!(shared.midi_learn.learning())),
        ("midi".to_owned(), json!(shared.midi_learn.bindings())),
        (
            "editorWindow".to_owned(),
            json!(main.settings.editor_window),
        ),
        (
            "editorWindowChoice".to_owned(),
            json!(main.editor_window_is_a_choice()),
        ),
        ("latencyMode".to_owned(), json!(main.settings.latency)),
        (
            "bypass".to_owned(),
            json!(shared.bypass.load(Ordering::Acquire)),
        ),
        (
            "latency".to_owned(),
            json!(shared.latency.load(Ordering::Acquire)),
        ),
        (
            "pendingLatency".to_owned(),
            json!(main.graph.reported_latency()),
        ),
        ("badge".to_owned(), json!(main.badge)),
        (
            "notes".to_owned(),
            json!(shared.note_activity.swap(false, Ordering::AcqRel)),
        ),
        (
            "scan".to_owned(),
            json!(main.installed.catalog().progress()),
        ),
        (
            "editor".to_owned(),
            json!(main.editor.as_ref().map(|editor| editor.status())),
        ),
    ]);
    Value::Object(status)
}

/// One slot's status; with no slot, an empty one's.
fn slot_fields(main: &Main, id: Option<SlotId>) -> Map<String, Value> {
    let slot = id.and_then(|id| main.graph.slot(id));
    let rack_slot = id.and_then(|id| main.slots.get(&id));
    let plugin = slot.and_then(Slot::plugin).map(|plugin| {
        let description = plugin.description();
        json!({
            "identifier": description.identifier(),
            "name": plugin.name(),
            "vendor": description.vendor,
            "format": description.format.name(),
            "path": description.path,
            "version": slot.and_then(Slot::version),
            "source": slot.and_then(Slot::source),
            "isolation": plugin.isolation(),
            "hasEditor": plugin.has_editor(),
            "editor": match plugin.editor_state() {
                EditorState::Closed => "closed",
                EditorState::Embedded => "embedded",
                EditorState::Floating => "floating",
                EditorState::OwnWindow => "own",
            },
        })
    });
    let placeholder = slot.and_then(Slot::placeholder).map(|p| {
        json!({
            "identifier": p.description.identifier(),
            "name": p.description.name,
            "vendor": p.description.vendor,
            "format": p.description.format.name(),
            "path": p.description.path,
            "reason": p.reason,
        })
    });
    let binding = rack_slot.map(|slot| &slot.binding);
    let settings = rack_slot.map(|slot| &slot.settings);
    let dev = rack_slot.and_then(|slot| slot.dev.as_ref());
    let fields = json!({
        "state": id.map_or(SlotState::Empty, |id| main.slot_state(id)),
        "standby": binding.and_then(|binding| binding.standby()),
        "offer": binding.and_then(|binding| binding.offer()),
        "bound": binding.and_then(|binding| binding.bound()),
        "autoFollow": settings.is_some_and(|settings| settings.auto_follow),
        "lastGood": slot.and_then(Slot::last_good).map(|good| json!({
            "version": good.resolved.version,
        })),
        "stateOutcome": slot.map(Slot::state_outcome),
        "changed": rack_slot
            .and_then(|slot| slot.changes.as_ref())
            .map(|changes| &changes.to),
        "plugin": plugin,
        "placeholder": placeholder,
        "crash": slot.and_then(Slot::crash).map(|crash| crash.to_string()),
        "error": rack_slot.and_then(|slot| slot.error.as_ref()),
        "watch": settings.is_some_and(|settings| settings.watch),
        "watching": dev.map(|dev| dev.path().to_path_buf()),
        "build": dev.map(|dev| dev.build()),
        "pinned": settings.is_some_and(|settings| settings.pinned),
        "isolation": settings.map_or(main.settings.isolation, |settings| settings.isolation),
        "isolationChoice": id.is_none_or(|id| main.isolation_is_a_choice(id)),
        "adapted": slot.is_some_and(Slot::adapted),
        "loading": id.map_or(Value::Null, |id| main.loading_status(id)),
        "preset": rack_slot.and_then(|slot| slot.presets.current()),
    });
    match fields {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}
