//! The macro bank: mapping, rebinding across builds, following the plugin, and
//! several plugins in one bank.

use super::*;
use crate::rematch::Rename;

const S: SlotId = SlotId::FIRST;

const STEPPED: u32 = 1 << 0; // CLAP_PARAM_IS_STEPPED
const HIDDEN: u32 = 1 << 2; // CLAP_PARAM_IS_HIDDEN
const READONLY: u32 = 1 << 3; // CLAP_PARAM_IS_READONLY

fn param(id: u32, name: &str, min: f64, max: f64, flags: u32) -> ParamInfo {
    ParamInfo {
        id,
        name: name.into(),
        module: String::new(),
        min,
        max,
        default: min,
        flags,
    }
}

fn synth() -> Vec<ParamInfo> {
    vec![
        param(10, "Cutoff", 20.0, 20_000.0, 0),
        param(11, "Meter", 0.0, 1.0, READONLY),
        param(12, "Secret", 0.0, 1.0, HIDDEN),
        param(13, "Voices", 1.0, 16.0, STEPPED),
        param(14, "Resonance", 0.0, 1.0, 0),
    ]
}

fn shapes(params: &[ParamInfo]) -> Vec<ParamShape> {
    params.iter().map(ParamShape::of).collect()
}

#[test]
fn names_say_whose_plugin_once_the_macros_drive_more_than_one_slot() {
    let mut bank = MacroBank::new(&[100, 101]);
    let params = synth();
    let label = |slot: SlotId| Some(format!("Plugin {}", slot.0));
    bank.map(0, S, &params[0], None);
    assert_eq!(bank.name_with(0, label), "1: Cutoff", "one slot: no need");
    bank.map(1, SlotId(2), &params[3], None);
    assert_eq!(bank.name_with(0, label), "1: Cutoff (Plugin 1)");
    assert_eq!(bank.name_with(1, label), "2: Voices (Plugin 2)");
    assert_eq!(bank.name(1), "2: Voices");
}

#[test]
fn host_ids_are_fixed_and_names_follow_the_mapping() {
    let mut bank = MacroBank::new(&[100, 101, 102]);
    assert_eq!(bank.index_of(101), Some(1));
    assert_eq!(bank.name(0), "Macro 1");
    bank.auto_map(S, &synth(), |_| None);
    assert_eq!(bank.name(0), "1: Cutoff");
    // The meter and the hidden parameter are skipped.
    assert_eq!(bank.name(1), "2: Voices");
    assert_eq!(bank.name(2), "3: Resonance");
    assert_eq!(bank.slot(2).unwrap().host_id, 102);
}

#[test]
fn values_scale_over_the_target_range_and_steps_round() {
    let mut bank = MacroBank::new(&[1, 2]);
    let params = synth();
    bank.map(0, S, &params[0], None);
    bank.map(1, S, &params[3], None);
    assert_eq!(bank.set_value(0, 0.5), Some((S, 10, 10_010.0)));
    assert_eq!(bank.set_value(1, 0.5), Some((S, 13, 9.0)));
    assert_eq!(bank.set_value(1, 7.0), Some((S, 13, 16.0)));
    // A hosted change moves the macro, without a jump back.
    assert_eq!(bank.follow_hosted(S, 10, 20.0), vec![(0, 0.0)]);
    assert!(bank.follow_hosted(S, 10, 20.0).is_empty());
}

#[test]
fn a_value_that_is_not_a_number_never_reaches_a_macro() {
    let mut bank = MacroBank::new(&[1]);
    let params = synth();
    bank.map(0, S, &params[0], Some(15_005.0));
    let before = bank.values();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(bank.follow_hosted(S, 10, bad).is_empty());
        assert_eq!(bank.set_value(0, bad), None);
        bank.map(0, S, &params[0], Some(bad));
        assert_eq!(bank.values(), before);
    }
    let shape = ParamShape::of(&params[0]);
    assert_eq!(shape.to_normalized(f64::NAN), 0.0);
    assert_eq!(shape.to_plain(f64::NAN), shape.min);
}

#[test]
fn mapping_takes_the_current_value() {
    let mut bank = MacroBank::new(&[1]);
    bank.map(0, S, &synth()[0], Some(15_005.0));
    assert!((bank.slot(0).unwrap().value - 0.75).abs() < 1e-9);
}

#[test]
fn a_rebuild_is_rematched_and_missing_parameters_keep_their_macro() {
    let mut bank = MacroBank::new(&[1, 2, 3]);
    let params = synth();
    bank.map(0, S, &params[0], None);
    bank.map(1, S, &params[4], None);
    bank.map(2, S, &params[3], None);
    bank.set_value(0, 0.25);
    // Cutoff kept its ID with a narrower range, Resonance was renumbered, Voices is gone.
    let rebuilt = vec![
        param(10, "Cutoff", 20.0, 10_000.0, 0),
        param(40, "Resonance", 0.0, 2.0, 0),
    ];
    let report = bank.rebind(S, &rebuilt, None);
    assert_eq!(
        report,
        RebindReport {
            kept: 1,
            renumbered: 1,
            missing: 1,
            ..RebindReport::default()
        }
    );
    // 0.25 of the old range is 5015 Hz, carried in hertz.
    let (_, _, cutoff) = bank.set_value(0, bank.slot(0).unwrap().value).unwrap();
    assert!((cutoff - 5015.0).abs() < 1e-6, "{cutoff}");
    assert_eq!(bank.set_value(1, 1.0), Some((S, 40, 2.0)));
    assert_eq!(bank.set_value(2, 1.0), None);
    assert_eq!(bank.name(2), "Macro 3");
    // It comes back with the parameter.
    bank.rebind(S, &synth(), None);
    assert_eq!(bank.name(2), "3: Voices");
}

#[test]
fn an_undecided_match_keeps_the_mapping_inactive_until_accepted() {
    let mut bank = MacroBank::new(&[1]);
    bank.map(0, S, &param(13, "Voices", 1.0, 16.0, STEPPED), None);
    bank.set_value(0, 1.0);
    // The same ID, renamed, with another step count: a rename or a reused ID.
    let rebuilt = vec![param(13, "Polyphony", 1.0, 32.0, STEPPED)];
    assert_eq!(bank.rebind(S, &rebuilt, None).ambiguous, 1);
    assert_eq!(bank.set_value(0, 1.0), None, "it drives nothing meanwhile");
    assert_eq!(bank.name(0), "Macro 1");
    let flags: Vec<_> = bank.flagged().collect();
    assert_eq!(
        flags,
        [(
            0,
            &MacroFlag::Ambiguous {
                why: Ambiguity::ShapeChanged,
                candidates: vec![Candidate {
                    param_id: 13,
                    name: "Polyphony".into()
                }]
            }
        )]
    );
    bank.accept(0, &rebuilt).unwrap();
    assert_eq!(bank.name(0), "1: Polyphony");
    // 16 voices carried in plain units onto the wider range.
    assert_eq!(
        bank.set_value(0, bank.slot(0).unwrap().value),
        Some((S, 13, 16.0))
    );
    assert_eq!(bank.flagged().count(), 0);
}

#[test]
fn a_value_outside_a_new_range_is_clamped_and_flagged() {
    let mut bank = MacroBank::new(&[1]);
    bank.map(0, S, &synth()[0], Some(15_000.0));
    let report = bank.rebind(S, &[param(10, "Cutoff", 20.0, 10_000.0, 0)], None);
    assert_eq!(report.clamped, 1);
    assert_eq!(
        bank.set_value(0, bank.slot(0).unwrap().value),
        Some((S, 10, 10_000.0))
    );
    assert!(matches!(
        bank.flagged().next(),
        Some((0, MacroFlag::Clamped { .. }))
    ));
    bank.accept(0, &[]).unwrap();
    assert_eq!(bank.flagged().count(), 0);
}

#[test]
fn added_parameters_take_free_macros_and_removed_ones_stay_reserved() {
    let mut bank = MacroBank::new(&[1, 2, 3, 4]);
    let first = vec![
        param(0, "Drive", 0.0, 1.0, 0),
        param(1, "Tone", 0.0, 1.0, 0),
    ];
    bank.auto_map(S, &first, |_| None);
    // Index-numbered: "Mix" inserted first renumbers the others, and "Tone" is gone.
    let second = vec![
        param(0, "Mix", 0.0, 1.0, 0),
        param(1, "Drive", 0.0, 1.0, 0),
        param(2, "Air", 0.0, 1.0, 0),
    ];
    bank.rebind(S, &second, None);
    let added = bank.adopt_new(S, &second, &shapes(&first), None, |_| None);
    assert_eq!(added, [2, 3]);
    assert_eq!(
        (0..4).map(|i| bank.name(i)).collect::<Vec<_>>(),
        ["1: Drive", "Macro 2", "3: Mix", "4: Air"]
    );
    // Tone's macro is reserved: no free macro is left for another addition, and Tone
    // comes back to it.
    let third = vec![
        param(0, "Mix", 0.0, 1.0, 0),
        param(1, "Drive", 0.0, 1.0, 0),
        param(2, "Air", 0.0, 1.0, 0),
        param(3, "Tone", 0.0, 1.0, 0),
        param(4, "Width", 0.0, 1.0, 0),
    ];
    bank.rebind(S, &third, None);
    assert!(
        bank.adopt_new(S, &third, &shapes(&second), None, |_| None)
            .is_empty()
    );
    assert_eq!(bank.name(1), "2: Tone");
}

#[test]
fn a_hint_renames_without_asking() {
    let mut bank = MacroBank::new(&[1]);
    bank.map(0, S, &param(3, "Res", 0.0, 1.0, 0), None);
    let rebuilt = vec![param(8, "Resonance", 0.0, 4.0, 0)];
    let hint = MappingHint {
        renames: vec![Rename {
            from: "Res".into(),
            to: "Resonance".into(),
        }],
        ..MappingHint::default()
    };
    assert_eq!(bank.rebind(S, &rebuilt, Some(&hint)).kept, 1);
    assert_eq!(bank.name(0), "1: Resonance");
}

#[test]
fn mappings_round_trip_through_the_state() {
    let mut bank = MacroBank::new(&[1, 2, 3]);
    bank.auto_map(S, &synth(), |_| None);
    bank.set_value(2, 0.25);
    let (mappings, values) = (bank.mappings(), bank.values());
    let mut restored = MacroBank::new(&[1, 2, 3]);
    restored.restore(&mappings, &values);
    // Inactive until the hosted plugin is there.
    assert_eq!(restored.set_value(0, 0.5), None);
    restored.rebind(S, &synth(), None);
    restored.set_value(2, 0.25);
    assert_eq!(restored, bank);
    // Out-of-range indices and NaN values are dropped, not trusted.
    let mut short = MacroBank::new(&[1]);
    short.restore(
        &[MacroMapping {
            slot: S,
            index: 5,
            param_id: 1,
            name: "x".into(),
            range: None,
            stepped: false,
            enumerated: false,
        }],
        &[f64::NAN],
    );
    assert_eq!(short.mappings(), vec![]);
    assert_eq!(short.values(), vec![0.5]);
}

#[test]
fn a_mapping_without_a_saved_range_never_confirms_a_rename() {
    let mut bank = MacroBank::new(&[1]);
    bank.restore(
        &[MacroMapping {
            slot: S,
            index: 0,
            param_id: 4,
            name: "Mix".into(),
            range: None,
            stepped: false,
            enumerated: false,
        }],
        &[0.3],
    );
    assert_eq!(
        bank.rebind(S, &[param(4, "Drive", 0.0, 1.0, 0)], None)
            .ambiguous,
        1
    );
    let mut kept = bank.clone();
    kept.restore(&bank.mappings(), &[0.3]);
    kept.rebind(S, &[param(4, "Mix", 0.0, 1.0, 0)], None);
    assert_eq!(kept.slot(0).unwrap().value, 0.3, "carried as it was");
}

#[test]
fn a_swap_back_recalls_the_plugins_own_mapping() {
    let mut memory = MappingMemory::default();
    let mut bank = MacroBank::new(&[1, 2]);
    let a = synth();
    bank.map(1, S, &a[0], None);
    bank.set_value(1, 0.8);
    memory.remember("clap:a", S, &bank);
    // B maps afresh.
    bank.auto_map(S, &[param(1, "Room", 0.0, 1.0, 0)], |_| None);
    memory.remember("clap:b", S, &bank);
    assert!(memory.recall("clap:a", S, &mut bank));
    bank.rebind(S, &a, None);
    assert_eq!(bank.name(0), "Macro 1");
    assert_eq!(bank.name(1), "2: Cutoff");
    assert!((bank.slot(1).unwrap().value - 0.8).abs() < 1e-12);
    assert!(!memory.recall("clap:c", S, &mut bank));
}

#[test]
fn the_memory_keeps_the_most_recent_within_its_limits() {
    let mut memory = MappingMemory::default();
    let mut bank = MacroBank::new(&(0..200).collect::<Vec<_>>());
    let many: Vec<ParamInfo> = (0..200)
        .map(|id| param(id, &format!("P{id}"), 0.0, 1.0, 0))
        .collect();
    bank.auto_map(S, &many, |_| None);
    for n in 0..40 {
        memory.remember(&format!("plugin {n}"), S, &bank);
    }
    let total: usize = memory.entries().iter().map(|e| e.mappings.len()).sum();
    assert!(memory.entries().len() <= MAX_REMEMBERED);
    assert!(total <= MAX_REMEMBERED_MAPPINGS);
    assert_eq!(memory.entries().last().unwrap().key, "plugin 39");
    // An empty bank forgets the plugin rather than remembering nothing.
    memory.remember("plugin 39", S, &MacroBank::new(&[1]));
    assert!(memory.entries().iter().all(|e| e.key != "plugin 39"));
}

#[test]
fn macros_of_several_plugins_keep_to_their_own_plugin() {
    let other = SlotId(2);
    // Two plugins with the same parameter IDs.
    let (first, second) = (synth(), synth());
    let mut bank = MacroBank::new(&[100, 101, 102, 103]);
    bank.map(0, S, &first[0], Some(1_000.0));
    bank.auto_map(other, &second, |_| None);
    let targets: Vec<_> = bank
        .slots()
        .iter()
        .map(|slot| slot.target.as_ref().map(|t| (t.slot, t.param_id())))
        .collect();
    assert_eq!(
        targets,
        [
            Some((S, 10)),
            Some((other, 10)),
            Some((other, 13)),
            Some((other, 14))
        ],
        "the second plugin takes the free macros only"
    );
    assert_eq!(bank.set_value(1, 1.0), Some((other, 10, 20_000.0)));
    // The second plugin's Cutoff moves: only its macro follows.
    assert_eq!(bank.follow_hosted(other, 10, 20.0), [(1, 0.0)]);
    assert_eq!(
        bank.slot(0).unwrap().value,
        ParamShape::of(&first[0]).to_normalized(1_000.0)
    );
    // A new build of the first plugin without Cutoff leaves the second's alone.
    let report = bank.rebind(S, &first[1..], None);
    assert_eq!(report.missing, 1);
    assert!(!bank.slot(0).unwrap().target.as_ref().unwrap().present);
    assert!(bank.slot(1).unwrap().target.as_ref().unwrap().present);
    // The second plugin goes: its mapping is remembered, and coming back where the
    // first plugin took a macro meanwhile, it gets back only the rest.
    let mut memory = MappingMemory::default();
    memory.remember("second", other, &bank);
    bank.clear_slot(other);
    assert_eq!(bank.mappings().len(), 1);
    bank.map(2, S, &first[4], None);
    assert!(memory.recall("second", SlotId(3), &mut bank));
    let held: Vec<_> = bank
        .mappings()
        .iter()
        .map(|mapping| (mapping.index, mapping.slot, mapping.param_id))
        .collect();
    assert_eq!(
        held,
        [
            (0, S, 10),
            (1, SlotId(3), 10),
            (2, S, 14),
            (3, SlotId(3), 14)
        ]
    );
}

#[test]
fn a_mapping_saved_before_there_were_several_plugins_is_the_first_slots() {
    let saved = r#"{"index":2,"paramId":10,"name":"Cutoff"}"#;
    let mapping: MacroMapping = serde_json::from_str(saved).unwrap();
    assert_eq!(mapping.slot, SlotId::FIRST);
}

#[test]
fn the_macros_following_a_parameter_are_those_mapped_to_it_while_it_is_there() {
    let mut bank = MacroBank::new(&[1, 2, 3]);
    let params = synth();
    bank.map(0, S, &params[0], None);
    bank.map(2, S, &params[0], None);
    bank.map(1, S, &params[4], None);
    assert_eq!(bank.following(S, 10).collect::<Vec<_>>(), [0, 2]);
    assert!(bank.following(SlotId(2), 10).next().is_none());
    // A build without Cutoff: its macros wait, following nothing.
    bank.rebind(S, &params[1..], None);
    assert!(bank.following(S, 10).next().is_none());
    assert_eq!(bank.following(S, 14).collect::<Vec<_>>(), [1]);
}
