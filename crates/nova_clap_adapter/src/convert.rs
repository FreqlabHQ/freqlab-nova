//! CLAP encodings of the core's flag sets and layout types.

use clap_sys::ext::ambisonic::{
    CLAP_AMBISONIC_NORMALIZATION_MAXN, CLAP_AMBISONIC_NORMALIZATION_N2D,
    CLAP_AMBISONIC_NORMALIZATION_N3D, CLAP_AMBISONIC_NORMALIZATION_SN2D,
    CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN, CLAP_AMBISONIC_ORDERING_FUMA,
    clap_ambisonic_config,
};
use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORTS_RESCAN_CHANNEL_COUNT, CLAP_AUDIO_PORTS_RESCAN_FLAGS,
    CLAP_AUDIO_PORTS_RESCAN_IN_PLACE_PAIR, CLAP_AUDIO_PORTS_RESCAN_LIST,
    CLAP_AUDIO_PORTS_RESCAN_NAMES, CLAP_AUDIO_PORTS_RESCAN_PORT_TYPE,
};
use clap_sys::ext::note_ports::{
    CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI_MPE,
    CLAP_NOTE_DIALECT_MIDI2, CLAP_NOTE_PORTS_RESCAN_ALL, CLAP_NOTE_PORTS_RESCAN_NAMES,
};
use clap_sys::ext::params::{
    CLAP_PARAM_CLEAR_ALL, CLAP_PARAM_CLEAR_AUTOMATIONS, CLAP_PARAM_CLEAR_MODULATIONS,
    CLAP_PARAM_RESCAN_ALL, CLAP_PARAM_RESCAN_INFO, CLAP_PARAM_RESCAN_TEXT,
    CLAP_PARAM_RESCAN_VALUES,
};
use clap_sys::ext::posix_fd_support::{
    CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE,
};
use nova_plugin_api::layout::{AmbisonicConfig, AmbisonicNormalization, AmbisonicOrdering};
use nova_plugin_api::{
    AudioPortsRescanFlags, NoteDialects, NotePortsRescanFlags, ParamClearFlags, ParamRescanFlags,
    PosixFdFlags,
};

/// The flag word with the bit of each set flag, for a core flag set of plain `bool`s.
pub(crate) fn flag_bits(flags: &[(bool, u32)]) -> u32 {
    flags
        .iter()
        .filter(|(set, _)| *set)
        .fold(0, |bits, (_, bit)| bits | bit)
}

/// Translates between a CLAP flag word and a core flag set, bit by bit.
pub(crate) struct FlagMap(pub(crate) &'static [(u32, u32)]);

impl FlagMap {
    /// CLAP bits to core bits; bits the core has no flag for are dropped.
    pub(crate) fn to_core(&self, clap: u32) -> u32 {
        self.0
            .iter()
            .filter(|(clap_bit, _)| clap & clap_bit != 0)
            .fold(0, |core, (_, core_bit)| core | core_bit)
    }

    /// Core bits to CLAP bits.
    pub(crate) fn to_clap(&self, core: u32) -> u32 {
        self.0
            .iter()
            .filter(|(_, core_bit)| core & core_bit != 0)
            .fold(0, |clap, (clap_bit, _)| clap | clap_bit)
    }
}

pub(crate) const NOTE_DIALECTS: FlagMap = FlagMap(&[
    (CLAP_NOTE_DIALECT_CLAP, NoteDialects::NOTE.bits()),
    (CLAP_NOTE_DIALECT_MIDI, NoteDialects::MIDI.bits()),
    (CLAP_NOTE_DIALECT_MIDI_MPE, NoteDialects::MIDI_MPE.bits()),
    (CLAP_NOTE_DIALECT_MIDI2, NoteDialects::MIDI2.bits()),
]);

pub(crate) const POSIX_FD_FLAGS: FlagMap = FlagMap(&[
    (CLAP_POSIX_FD_READ, PosixFdFlags::READ.bits()),
    (CLAP_POSIX_FD_WRITE, PosixFdFlags::WRITE.bits()),
    (CLAP_POSIX_FD_ERROR, PosixFdFlags::ERROR.bits()),
]);

pub(crate) const PARAM_RESCAN_FLAGS: FlagMap = FlagMap(&[
    (CLAP_PARAM_RESCAN_VALUES, ParamRescanFlags::VALUES.bits()),
    (CLAP_PARAM_RESCAN_TEXT, ParamRescanFlags::TEXT.bits()),
    (CLAP_PARAM_RESCAN_INFO, ParamRescanFlags::INFO.bits()),
    (CLAP_PARAM_RESCAN_ALL, ParamRescanFlags::LIST.bits()),
]);

pub(crate) const PARAM_CLEAR_FLAGS: FlagMap = FlagMap(&[
    (CLAP_PARAM_CLEAR_ALL, ParamClearFlags::ALL.bits()),
    (
        CLAP_PARAM_CLEAR_AUTOMATIONS,
        ParamClearFlags::AUTOMATIONS.bits(),
    ),
    (
        CLAP_PARAM_CLEAR_MODULATIONS,
        ParamClearFlags::MODULATIONS.bits(),
    ),
]);

pub(crate) const AUDIO_PORTS_RESCAN_FLAGS: FlagMap = FlagMap(&[
    (
        CLAP_AUDIO_PORTS_RESCAN_NAMES,
        AudioPortsRescanFlags::NAMES.bits(),
    ),
    (
        CLAP_AUDIO_PORTS_RESCAN_FLAGS,
        AudioPortsRescanFlags::FLAGS.bits(),
    ),
    (
        CLAP_AUDIO_PORTS_RESCAN_CHANNEL_COUNT,
        AudioPortsRescanFlags::CHANNEL_COUNT.bits(),
    ),
    (
        CLAP_AUDIO_PORTS_RESCAN_PORT_TYPE,
        AudioPortsRescanFlags::PORT_TYPE.bits(),
    ),
    (
        CLAP_AUDIO_PORTS_RESCAN_IN_PLACE_PAIR,
        AudioPortsRescanFlags::IN_PLACE_PAIR.bits(),
    ),
    (
        CLAP_AUDIO_PORTS_RESCAN_LIST,
        AudioPortsRescanFlags::LIST.bits(),
    ),
]);

pub(crate) const NOTE_PORTS_RESCAN_FLAGS: FlagMap = FlagMap(&[
    (CLAP_NOTE_PORTS_RESCAN_ALL, NotePortsRescanFlags::ALL.bits()),
    (
        CLAP_NOTE_PORTS_RESCAN_NAMES,
        NotePortsRescanFlags::NAMES.bits(),
    ),
]);

pub(crate) fn note_dialects_from_clap(bits: u32) -> NoteDialects {
    NoteDialects::from_bits_truncate(NOTE_DIALECTS.to_core(bits))
}

pub(crate) fn note_dialects_to_clap(dialects: NoteDialects) -> u32 {
    NOTE_DIALECTS.to_clap(dialects.bits())
}

/// `None` for an ordering or normalization CLAP hasn't defined.
pub(crate) fn ambisonic_from_clap(config: &clap_ambisonic_config) -> Option<AmbisonicConfig> {
    let ordering = match config.ordering {
        CLAP_AMBISONIC_ORDERING_FUMA => AmbisonicOrdering::FuMa,
        CLAP_AMBISONIC_ORDERING_ACN => AmbisonicOrdering::Acn,
        _ => return None,
    };
    let normalization = match config.normalization {
        CLAP_AMBISONIC_NORMALIZATION_MAXN => AmbisonicNormalization::MaxN,
        CLAP_AMBISONIC_NORMALIZATION_SN3D => AmbisonicNormalization::Sn3d,
        CLAP_AMBISONIC_NORMALIZATION_N3D => AmbisonicNormalization::N3d,
        CLAP_AMBISONIC_NORMALIZATION_SN2D => AmbisonicNormalization::Sn2d,
        CLAP_AMBISONIC_NORMALIZATION_N2D => AmbisonicNormalization::N2d,
        _ => return None,
    };
    Some(AmbisonicConfig {
        ordering,
        normalization,
    })
}

pub(crate) fn ambisonic_to_clap(config: AmbisonicConfig) -> clap_ambisonic_config {
    clap_ambisonic_config {
        ordering: match config.ordering {
            AmbisonicOrdering::FuMa => CLAP_AMBISONIC_ORDERING_FUMA,
            AmbisonicOrdering::Acn => CLAP_AMBISONIC_ORDERING_ACN,
        },
        normalization: match config.normalization {
            AmbisonicNormalization::MaxN => CLAP_AMBISONIC_NORMALIZATION_MAXN,
            AmbisonicNormalization::Sn3d => CLAP_AMBISONIC_NORMALIZATION_SN3D,
            AmbisonicNormalization::N3d => CLAP_AMBISONIC_NORMALIZATION_N3D,
            AmbisonicNormalization::Sn2d => CLAP_AMBISONIC_NORMALIZATION_SN2D,
            AmbisonicNormalization::N2d => CLAP_AMBISONIC_NORMALIZATION_N2D,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_round_trips_and_unknown_clap_bits_are_dropped() {
        for map in [
            &NOTE_DIALECTS,
            &POSIX_FD_FLAGS,
            &PARAM_RESCAN_FLAGS,
            &PARAM_CLEAR_FLAGS,
            &AUDIO_PORTS_RESCAN_FLAGS,
            &NOTE_PORTS_RESCAN_FLAGS,
        ] {
            for &(clap, core) in map.0 {
                assert_eq!(map.to_core(clap), core);
                assert_eq!(map.to_clap(core), clap);
            }
            assert_eq!(map.to_core(1 << 31), 0);
        }
        let all = NoteDialects::NOTE | NoteDialects::MIDI | NoteDialects::MIDI2;
        assert_eq!(note_dialects_from_clap(note_dialects_to_clap(all)), all);
    }

    #[test]
    fn ambisonic_configs_round_trip() {
        for normalization in [
            AmbisonicNormalization::MaxN,
            AmbisonicNormalization::Sn3d,
            AmbisonicNormalization::N3d,
            AmbisonicNormalization::Sn2d,
            AmbisonicNormalization::N2d,
        ] {
            for ordering in [AmbisonicOrdering::FuMa, AmbisonicOrdering::Acn] {
                let config = AmbisonicConfig {
                    ordering,
                    normalization,
                };
                assert_eq!(
                    ambisonic_from_clap(&ambisonic_to_clap(config)),
                    Some(config)
                );
            }
        }
        let unknown = clap_ambisonic_config {
            ordering: 7,
            normalization: CLAP_AMBISONIC_NORMALIZATION_SN3D,
        };
        assert_eq!(ambisonic_from_clap(&unknown), None);
    }
}
