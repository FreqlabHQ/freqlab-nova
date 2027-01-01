//! The chain's commands: adding, removing and moving slots, selecting one, and each
//! slot's bypass, solo and mix.

use serde_json::{Value, json};

use super::{Main, Shared, arg, ok, optional};
use crate::slot_graph::{Position, SlotId};

/// The slot a chain command names (its `slot` argument), if the rack has it.
fn named_slot(main: &Main, args: &Value) -> Result<SlotId, String> {
    let id: SlotId = arg(args, "slot")?;
    main.slot_or_selected(Some(id))
}

/// Runs a chain command; any other name is no command.
pub(super) fn dispatch(
    main: &mut Main,
    shared: &Shared,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    match name {
        "rack.chain.add" => {
            let at: Position = arg(args, "at")?;
            let identifier: String = arg(args, "identifier")?;
            let source: Option<String> = optional(args, "source")?;
            let slot = main.add_slot(shared, at, &identifier, source.as_deref())?;
            Ok(json!({ "slot": slot }))
        }
        "rack.chain.remove" => {
            let id = named_slot(main, args)?;
            main.remove_slot(shared, id).map(|()| ok())
        }
        "rack.chain.move" => {
            let id = named_slot(main, args)?;
            let to: Position = arg(args, "to")?;
            main.move_slot(shared, id, to).map(|()| ok())
        }
        "rack.slot.select" => {
            let id = named_slot(main, args)?;
            main.select(shared, id).map(|()| ok())
        }
        "rack.slot.bypass" => {
            let id = named_slot(main, args)?;
            let on: bool = arg(args, "on")?;
            main.set_slot_bypass(id, on).map(|()| ok())
        }
        "rack.slot.solo" => {
            let id = named_slot(main, args)?;
            let on: bool = arg(args, "on")?;
            main.set_solo(id, on).map(|()| ok())
        }
        "rack.slot.mix" => {
            let id = named_slot(main, args)?;
            let mix: f32 = arg(args, "mix")?;
            main.set_mix(id, mix).map(|()| ok())
        }
        other => Err(format!("no command {other}")),
    }
}
