//! The `AUParameterTree`: one `AUParameter` per plugin parameter (address = the plugin's ID,
//! as the AU v2 build's parameter IDs, so automation moves between the builds), in groups
//! from the parameters' module paths, in the parameter table's order (the plugin's release
//! order, retired parameters' placeholders included), with the AU v2 build's units, ranges
//! and value strings.
//!
//! The tree's implementor blocks connect it to the plugin: a host's `setValue:` reaches the
//! DSP through the event queue the render takes (or a flush while it doesn't render), values
//! are read from the parameter table the render keeps current, and text goes through the
//! plugin's own formatting. The plugin's edits go back through `setValue:` with an
//! automation event type, so hosts record touch, value and release; that call reaches the
//! value observer again, which ignores it.
//!
//! A v3 parameter's name is an `NSString` the tree owns, so the AU v2 name flags are left
//! out (`quirks::v3_flags`).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use block2::RcBlock;
use nova_au_common::params::{Param, ParamTable};
use nova_au_common::pending::HostEvent;
use objc2::rc::Retained;
use objc2_audio_toolbox::{
    AUParameter, AUParameterAutomationEventType, AUParameterNode, AUParameterTree, AUValue,
};
use objc2_foundation::{NSArray, NSString};

use nova_au_common::engine::Edit;
use nova_au_common::guard;

use crate::unit::Unit;

thread_local! {
    /// This thread is handing the plugin's own edits to the tree.
    static NOTIFYING: Cell<bool> = const { Cell::new(false) };
}

/// The identifier of the parameter with `id` (unique in the tree, no dots). It must never
/// change: AudioToolbox's v2 bridge derives the parameter IDs v2-API hosts see (and store in
/// their automation) from the key path, not from the address, so it is made from the
/// plugin's permanent ID.
fn identifier(id: u32) -> Retained<NSString> {
    NSString::from_str(&format!("p{id}"))
}

fn group_identifier(name: &str) -> String {
    let id: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("g_{id}")
}

/// The texts of an indexed parameter's steps.
fn value_strings(unit: &Unit, param: &Param) -> Option<Retained<NSArray<NSString>>> {
    if !param.is_indexed() {
        return None;
    }
    let (min, max) = (param.info.min_value, param.info.max_value);
    if !(max - min).is_finite() || max - min > 1024.0 {
        return None;
    }
    let texts: Vec<Retained<NSString>> = (min.round() as i64..=max.round() as i64)
        .map(|step| {
            let text = unit
                .engine
                .caps
                .params
                .value_to_text(param.id, step as f64)
                .unwrap_or_else(|_| step.to_string());
            NSString::from_str(&text)
        })
        .collect();
    Some(NSArray::from_retained_slice(&texts))
}

/// A node of a group, in the order the parameter table lists them.
enum Child {
    Param(Retained<AUParameter>),
    /// The subgroup of this name, where its first parameter comes.
    Group(String),
}

/// Groups by module path ("Filter/Envelope" nests a group in a group). Each group's
/// children keep the table's order (parameters and subgroups interleaved), so the tree
/// read depth first follows it wherever a group's parameters are listed together.
#[derive(Default)]
struct Group {
    children: Vec<Child>,
    groups: BTreeMap<String, Group>,
}

impl Group {
    fn insert(&mut self, path: &[&str], param: Retained<AUParameter>) {
        match path.split_first() {
            None => self.children.push(Child::Param(param)),
            Some((name, rest)) => {
                if !self.groups.contains_key(*name) {
                    self.children.push(Child::Group((*name).to_owned()));
                }
                self.groups
                    .entry((*name).to_owned())
                    .or_default()
                    .insert(rest, param);
            }
        }
    }

    fn children(mut self) -> Retained<NSArray<AUParameterNode>> {
        let mut nodes: Vec<Retained<AUParameterNode>> = Vec::new();
        for child in std::mem::take(&mut self.children) {
            let name = match child {
                Child::Param(param) => {
                    nodes.push(Retained::into_super(param));
                    continue;
                }
                Child::Group(name) => name,
            };
            let Some(group) = self.groups.remove(&name) else {
                continue;
            };
            let children = group.children();
            // SAFETY: a group of the tree's own nodes.
            let group = unsafe {
                AUParameterTree::createGroupWithIdentifier_name_children(
                    &NSString::from_str(&group_identifier(&name)),
                    &NSString::from_str(&name),
                    &children,
                )
            };
            nodes.push(Retained::into_super(group));
        }
        NSArray::from_retained_slice(&nodes)
    }
}

/// The tree for the unit's parameter table, connected to the unit.
pub(crate) fn build(unit: &Arc<Unit>, table: &ParamTable) -> Retained<AUParameterTree> {
    let mut root = Group::default();
    for param in table.iter() {
        let unit_name = (!param.info.unit.is_empty()).then(|| NSString::from_str(&param.info.unit));
        let strings = value_strings(unit, param);
        // SAFETY: plain values and strings the call copies.
        let node = unsafe {
            AUParameterTree::createParameterWithIdentifier_name_address_min_max_unit_unitName_flags_valueStrings_dependentParameters(
                &identifier(param.id),
                &NSString::from_str(&param.name.to_string()),
                u64::from(param.id),
                param.info.min_value as AUValue,
                param.info.max_value as AUValue,
                param.unit,
                unit_name.as_deref(),
                crate::quirks::v3_flags(param.flags),
                strings.as_deref(),
                None,
            )
        };
        // SAFETY: a parameter not yet in a tree.
        unsafe { node.setValue(param.value()) };
        let path: Vec<&str> = param
            .info
            .module
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        root.insert(&path, node);
    }
    // SAFETY: the tree of the nodes just made.
    let tree = unsafe { AUParameterTree::createTreeWithChildren(&root.children()) };
    connect(&tree, Arc::downgrade(unit));
    tree
}

/// Sets the tree's implementor blocks; the tree copies them. Each runs plugin code (its
/// values and text) on a host thread, so each is guarded.
fn connect(tree: &AUParameterTree, unit: Weak<Unit>) {
    // AudioToolbox calls an implementor block with a live parameter of this tree for the
    // length of the call: that is what makes these two reads sound in each block below.
    let address = |param: NonNull<AUParameter>| {
        // SAFETY: a live parameter (see above); `address` is a property getter.
        unsafe { param.as_ref().address() as u32 }
    };
    let current = |param: NonNull<AUParameter>| {
        // SAFETY: as above, for `value`.
        unsafe { param.as_ref().value() }
    };
    let observed = unit.clone();
    let observer = RcBlock::new(move |param: NonNull<AUParameter>, value: AUValue| {
        guard("auv3 parameter observer", (), || {
            if NOTIFYING.get() {
                return;
            }
            if let Some(unit) = observed.upgrade() {
                unit.host_set_param(address(param), value);
            }
        });
    });
    let provided = unit.clone();
    let provider = RcBlock::new(move |param: NonNull<AUParameter>| -> AUValue {
        guard("auv3 parameter value provider", 0.0, || {
            provided
                .upgrade()
                .and_then(|unit| {
                    let table = unit.engine.params();
                    table.get(address(param)).map(Param::value)
                })
                .unwrap_or_else(|| current(param))
        })
    });
    let to_text = unit.clone();
    let string_from_value = RcBlock::new(
        move |param: NonNull<AUParameter>, value: *const AUValue| -> NonNull<NSString> {
            let text = guard("auv3 parameter text", String::new(), || {
                // SAFETY: `value` is null (meaning the current value) or the host's value
                // for the call.
                let value = unsafe { value.as_ref() }
                    .copied()
                    .unwrap_or_else(|| current(param));
                to_text
                    .upgrade()
                    .and_then(|unit| {
                        unit.engine
                            .caps
                            .params
                            .value_to_text(address(param), f64::from(value))
                            .ok()
                    })
                    .unwrap_or_else(|| format!("{value:.2}"))
            });
            autoreleased(NSString::from_str(&text))
        },
    );
    let from_text = unit.clone();
    let value_from_string = RcBlock::new(
        move |param: NonNull<AUParameter>, text: NonNull<NSString>| -> AUValue {
            guard("auv3 parameter value from text", 0.0, || {
                // SAFETY: the host's string, live for the call.
                let text = unsafe { text.as_ref() }.to_string();
                from_text
                    .upgrade()
                    .and_then(|unit| {
                        unit.engine
                            .caps
                            .params
                            .text_to_value(address(param), &text)
                            .ok()
                    })
                    .map_or_else(|| current(param), |value| value as AUValue)
            })
        },
    );
    let short = unit;
    let display_name = RcBlock::new(
        move |node: NonNull<AUParameterNode>, length: isize| -> NonNull<NSString> {
            // SAFETY: AudioToolbox calls with a live node of this tree.
            let node = unsafe { node.as_ref() };
            // The plugin's short name when the host wants fewer characters, as the AU v2
            // build answers `ParameterIDName`.
            let shorter = guard("auv3 parameter display name", None, || {
                let param = node.downcast_ref::<AUParameter>()?;
                // SAFETY: the node is a live parameter of this tree.
                let address = unsafe { param.address() } as u32;
                short
                    .upgrade()?
                    .engine
                    .caps
                    .params
                    .short_name(address, length.max(0) as usize)
            });
            autoreleased(match shorter {
                Some(name) => NSString::from_str(&name),
                // SAFETY: as above; the node's own name.
                None => unsafe { node.displayName() },
            })
        },
    );
    // SAFETY: each block has its implementor property's signature, and the tree copies
    // (retains) the block it is given.
    unsafe {
        tree.setImplementorValueObserver(RcBlock::as_ptr(&observer));
        tree.setImplementorValueProvider(RcBlock::as_ptr(&provider));
        tree.setImplementorStringFromValueCallback(RcBlock::as_ptr(&string_from_value));
        tree.setImplementorValueFromStringCallback(RcBlock::as_ptr(&value_from_string));
        tree.setImplementorDisplayNameWithLengthCallback(RcBlock::as_ptr(&display_name));
    }
}

/// A string as a block returns it: autoreleased.
fn autoreleased(text: Retained<NSString>) -> NonNull<NSString> {
    // SAFETY: `autorelease_ptr` hands back the pointer of the object it was given, which
    // a `Retained` never holds null.
    unsafe { NonNull::new_unchecked(Retained::autorelease_ptr(text)) }
}

impl Unit {
    /// A host set a parameter through the tree (its UI, a control surface, automation
    /// played outside the render), on a thread of its choosing: the value is only queued
    /// here, and the plugin gets it in a render or in the tick's flush, which holds the
    /// host lock. `[non-realtime]`
    pub(crate) fn host_set_param(&self, id: u32, value: AUValue) {
        let table = self.engine.table();
        let Some(param) = table.get(id) else {
            return;
        };
        if !value.is_finite() || param.is_retired() {
            return;
        }
        // As the plugin will hold it, so the host reads back that value.
        let value = param.quantize(value);
        param.set_value(value);
        if table.bypass == Some(id) {
            self.engine
                .note_bypass(table.is_bypassing(f64::from(value)), self);
        }
        self.engine.pending.lock().push(HostEvent::Param {
            id,
            value,
            offset: 0,
        });
        // Rendering or not, the value moves: while the host doesn't render, the next ticks
        // flush it to the plugin, so its editor follows.
        self.engine.requests.flush.store(true, Ordering::Release);
    }

    /// The plugin's edits to the tree, in order, as automation events.
    /// `[main-thread]`
    pub(crate) fn deliver_edits(&self, tree: &AUParameterTree) {
        /// Clears the flag however the delivery ends: a setter that panics (the guard
        /// around the tick catches it) must not leave the observer deaf on this thread.
        struct Notifying;
        impl Drop for Notifying {
            fn drop(&mut self) {
                NOTIFYING.set(false);
            }
        }
        let table = self.engine.table();
        NOTIFYING.set(true);
        let _notifying = Notifying;
        while let Some(edit) = self.engine.edits.pop() {
            let (id, kind) = match edit {
                Edit::Begin(id) => (id, AUParameterAutomationEventType::Touch),
                Edit::Value(id) => (id, AUParameterAutomationEventType::Value),
                Edit::End(id) => (id, AUParameterAutomationEventType::Release),
            };
            let Some(value) = table.get(id).map(Param::value) else {
                continue;
            };
            // SAFETY: the unit's own tree and one of its parameters, messaged on the main
            // thread; a null originator means the change comes from the unit itself.
            unsafe {
                if let Some(param) = tree.parameterWithAddress(u64::from(id)) {
                    param.setValue_originator_atHostTime_eventType(
                        value,
                        std::ptr::null_mut(),
                        0,
                        kind,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_identifiers_are_key_path_safe() {
        assert_eq!(group_identifier("Filter Env.2"), "g_Filter_Env_2");
    }
}
