//! Rack states: several slots round trip with their states in order, a version 1 state
//! reads as one slot, and damaged or hostile settings are cut back to something whole.

use nova_plugin_host::PluginFormat;

use super::*;
use crate::slot_graph::Step;

fn identity(name: &str) -> PluginIdentity {
    PluginIdentity {
        format: PluginFormat::Clap,
        id: format!("com.example.{name}"),
        name: name.into(),
        vendor: "Example".into(),
        version: "1.0".into(),
        path: format!("/plugins/{name}.clap").into(),
        source: "Installed".into(),
    }
}

fn slot(id: u32, name: &str) -> SlotSettings {
    SlotSettings {
        id: SlotId(id),
        plugin: Some(identity(name)),
        ..SlotSettings::default()
    }
}

fn rack() -> RackSnapshot {
    RackSnapshot {
        settings: RackSettings {
            topology: Topology::from_steps(vec![
                Step::Slot(SlotId(1)),
                Step::Split(vec![vec![SlotId(3)], vec![SlotId(2)]]),
            ])
            .unwrap(),
            selected: Some(SlotId(3)),
            slots: vec![
                slot(1, "eq"),
                SlotSettings {
                    bypass: true,
                    mix: 0.25,
                    ..slot(2, "verb")
                },
                slot(3, "delay"),
            ],
            macros: vec![MacroMapping {
                index: 0,
                slot: SlotId(2),
                param_id: 7,
                name: "Size".into(),
                range: Some([0.0, 1.0]),
                stepped: false,
                enumerated: false,
            }],
            macro_values: vec![0.5; 8],
            latency: LatencyMode::Fixed { samples: 256 },
            extra: serde_json::json!({ "theme": "dark" }),
            ..RackSettings::default()
        },
        states: vec![b"eq state".to_vec(), Vec::new(), b"delay!".to_vec()],
    }
}

#[test]
fn several_slots_round_trip_with_their_states_in_order() {
    let original = rack();
    let bytes = original.encode();
    assert_eq!(&bytes[8..12], &2_u32.to_le_bytes());
    let decoded = RackSnapshot::decode(&bytes).unwrap();
    assert_eq!(decoded.states, original.states);
    let lengths: Vec<u64> = decoded
        .settings
        .slots
        .iter()
        .map(|slot| slot.state_length)
        .collect();
    assert_eq!(lengths, [8, 0, 6]);
    let mut expected = original.settings;
    for (slot, length) in expected.slots.iter_mut().zip(lengths) {
        slot.state_length = length;
    }
    assert_eq!(decoded.settings, expected);
}

#[test]
fn a_version_one_state_reads_as_the_first_slot() {
    let old = HostSnapshot {
        settings: HostSettings {
            plugin: Some(identity("verb")),
            watch: true,
            macros: vec![MacroMapping {
                index: 2,
                slot: SlotId::FIRST,
                param_id: 1,
                name: "Mix".into(),
                range: None,
                stepped: false,
                enumerated: false,
            }],
            bypass: true,
            ..HostSettings::default()
        },
        plugin_state: b"verb state".to_vec(),
    };
    let decoded = RackSnapshot::decode(&old.encode()).unwrap();
    let settings = &decoded.settings;
    assert_eq!(settings.topology.steps(), [Step::Slot(SlotId::FIRST)]);
    assert_eq!(settings.selected, Some(SlotId::FIRST));
    assert_eq!(settings.slots.len(), 1);
    assert_eq!(settings.slots[0].plugin, Some(identity("verb")));
    assert!(settings.slots[0].watch && settings.bypass);
    assert_eq!(settings.macros[0].slot, SlotId::FIRST);
    assert_eq!(decoded.states, [b"verb state".to_vec()]);
    assert_eq!(RackSnapshot::decode(&[]).unwrap(), RackSnapshot::default());
}

#[test]
fn damaged_settings_are_cut_back_to_a_whole_rack() {
    let mut hostile = rack();
    let settings = &mut hostile.settings;
    // A second slot 1, a chain that names a slot the rack hasn't, a selection likewise,
    // a mix that isn't a number, and a macro for a missing slot.
    settings.slots.push(slot(1, "twin"));
    settings.topology = Topology::from_steps(vec![Step::Slot(SlotId(9))]).unwrap();
    settings.selected = Some(SlotId(9));
    settings.slots[2].mix = f32::NAN;
    settings.macros[0].slot = SlotId(9);
    hostile.states.push(b"twin".to_vec());
    let decoded = RackSnapshot::decode(&hostile.encode()).unwrap();
    let settings = &decoded.settings;
    let ids: Vec<SlotId> = settings.slots.iter().map(|slot| slot.id).collect();
    assert_eq!(ids, [SlotId(1), SlotId(2), SlotId(3)], "the twin went");
    assert_eq!(
        settings.topology.slots().collect::<Vec<_>>(),
        ids,
        "every slot once, in a row"
    );
    assert_eq!(settings.selected, Some(SlotId(1)));
    assert_eq!(settings.slots[2].mix, 1.0);
    assert!(settings.macros.is_empty());
    assert_eq!(
        decoded.states[0], b"eq state",
        "each state stays with its slot"
    );
}

#[test]
fn states_longer_than_the_bytes_are_refused() {
    let mut bytes = rack().encode();
    bytes.truncate(bytes.len() - 1);
    assert_eq!(RackSnapshot::decode(&bytes), Err(SnapshotError::Truncated));
    let mut newer = rack().encode();
    newer[8..12].copy_from_slice(&3_u32.to_le_bytes());
    assert_eq!(
        RackSnapshot::decode(&newer),
        Err(SnapshotError::NewerVersion(3))
    );
}

#[test]
fn random_bytes_never_panic() {
    let valid = rack().encode();
    let mut seed = 0x6e6f_7661_u64;
    for _ in 0..2000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let mut bytes = valid.clone();
        let at = (seed as usize) % bytes.len();
        bytes[at] = (seed >> 32) as u8;
        bytes.truncate(((seed >> 40) as usize) % (bytes.len() + 1));
        let _ = RackSnapshot::decode(&bytes);
    }
}
