//! VST3 speaker arrangements (`Steinberg::Vst::SpeakerArrangement`): one bit per speaker,
//! the channels in bit order, so a channel map whose speakers are not in ascending bit order
//! has no arrangement. The values are VST3's ABI constants (`vst/vstspeaker.h`).

use crate::speaker;

/// A VST3 speaker arrangement: one bit per speaker, the channels in bit order.
pub type SpeakerArrangement = u64;

/// `kEmpty`: no channels.
pub const EMPTY: SpeakerArrangement = 0;
/// `kMono`: VST3's mono speaker (`kSpeakerM`), a bit of its own.
pub const MONO: SpeakerArrangement = 1 << 19;
/// `kStereo`: L and R.
pub const STEREO: SpeakerArrangement = 0b11;

/// `k50`: L R C Ls Rs.
const K50: SpeakerArrangement = 0x37;
/// `k51`: L R C LFE Ls Rs.
const K51: SpeakerArrangement = 0x3f;
/// `k70Cine`: L R C Ls Rs Lc Rc.
const K70_CINE: SpeakerArrangement = 0xf7;
/// `k71Cine`: L R C LFE Ls Rs Lc Rc.
const K71_CINE: SpeakerArrangement = 0xff;

/// VST3's speakers and the positions they are, in position order (which is VST3's bit
/// order for these).
const SPEAKERS: [(SpeakerArrangement, u8); 22] = [
    (1 << 0, speaker::FRONT_LEFT),            // kSpeakerL
    (1 << 1, speaker::FRONT_RIGHT),           // kSpeakerR
    (1 << 2, speaker::FRONT_CENTER),          // kSpeakerC
    (1 << 3, speaker::LOW_FREQUENCY),         // kSpeakerLfe
    (1 << 4, speaker::BACK_LEFT),             // kSpeakerLs
    (1 << 5, speaker::BACK_RIGHT),            // kSpeakerRs
    (1 << 6, speaker::FRONT_LEFT_OF_CENTER),  // kSpeakerLc
    (1 << 7, speaker::FRONT_RIGHT_OF_CENTER), // kSpeakerRc
    (1 << 8, speaker::BACK_CENTER),           // kSpeakerCs
    (1 << 9, speaker::SIDE_LEFT),             // kSpeakerSl
    (1 << 10, speaker::SIDE_RIGHT),           // kSpeakerSr
    (1 << 11, speaker::TOP_CENTER),           // kSpeakerTc
    (1 << 12, speaker::TOP_FRONT_LEFT),       // kSpeakerTfl
    (1 << 13, speaker::TOP_FRONT_CENTER),     // kSpeakerTfc
    (1 << 14, speaker::TOP_FRONT_RIGHT),      // kSpeakerTfr
    (1 << 15, speaker::TOP_BACK_LEFT),        // kSpeakerTrl
    (1 << 16, speaker::TOP_BACK_CENTER),      // kSpeakerTrc
    (1 << 17, speaker::TOP_BACK_RIGHT),       // kSpeakerTrr
    (1 << 24, speaker::TOP_SIDE_LEFT),        // kSpeakerTsl
    (1 << 25, speaker::TOP_SIDE_RIGHT),       // kSpeakerTsr
    (1 << 59, speaker::WIDE_LEFT),            // kSpeakerLw
    (1 << 60, speaker::WIDE_RIGHT),           // kSpeakerRw
];

/// The ACN arrangements by channel count, orders 1 to 7 (`kAmbi1stOrderACN` to
/// `kAmbi7thOrderACN`). VST3 ambisonics are ACN ordered and SN3D normalised.
const AMBISONIC: [(u32, SpeakerArrangement); 7] = [
    (4, 0xf0_0000),
    (9, 0x7c0_00f0_0000),
    (16, 0x3_ffc0_00f0_0000),
    (25, 0x7ff_ffc0_00f0_0000),
    (36, 0xf_ffff_ffff),
    (49, 0x1_ffff_ffff_ffff),
    (64, u64::MAX),
];

/// How many channels an arrangement has.
pub fn channel_count(arrangement: SpeakerArrangement) -> u32 {
    arrangement.count_ones()
}

/// Whether an arrangement is one of the ACN ambisonic ones. Orders 5 and 7 are also the
/// first 36 and 64 speaker bits: VST3 reads those as ambisonic.
pub fn is_ambisonic(arrangement: SpeakerArrangement) -> bool {
    AMBISONIC
        .iter()
        .any(|&(_, ambisonic)| ambisonic == arrangement)
}

/// The ACN arrangement with `channels` channels (4, 9, ... 64), if VST3 has one.
pub fn ambisonic_arrangement(channels: u32) -> Option<SpeakerArrangement> {
    AMBISONIC
        .iter()
        .find(|&&(count, _)| count == channels)
        .map(|&(_, arrangement)| arrangement)
}

/// The speaker position of each channel of `arrangement`, in channel order; `None` for an
/// empty arrangement or one with a speaker that has no position (`kSpeakerM`, the ACN
/// speakers).
pub fn channel_map(arrangement: SpeakerArrangement) -> Option<Vec<u8>> {
    if arrangement == EMPTY {
        return None;
    }
    let mut map = Vec::new();
    let mut bits = arrangement;
    while bits != 0 {
        let speaker = bits.isolate_lowest_one();
        bits &= bits - 1;
        let (_, position) = SPEAKERS.iter().find(|&&(vst3, _)| vst3 == speaker)?;
        map.push(*position);
    }
    Some(map)
}

/// The arrangement of a channel map; `None` for an empty map, a position with no VST3
/// speaker, or channels out of VST3's order.
pub fn arrangement_from_map(map: &[u8]) -> Option<SpeakerArrangement> {
    let mut arrangement = EMPTY;
    let mut previous: SpeakerArrangement = 0;
    for &position in map {
        let &(speaker, _) = SPEAKERS.iter().find(|&&(_, known)| known == position)?;
        if speaker <= previous {
            return None;
        }
        arrangement |= speaker;
        previous = speaker;
    }
    (arrangement != EMPTY).then_some(arrangement)
}

/// The usual arrangement for a channel count: mono, stereo, 5.0, 5.1, 7.0 and 7.1 (cinema)
/// for 1, 2 and 5 to 8 channels, the first `channels` speaker bits otherwise; [`EMPTY`]
/// for none or more than 64.
pub fn arrangement_for_channels(channels: u32) -> SpeakerArrangement {
    match channels {
        0 => EMPTY,
        1 => MONO,
        2 => STEREO,
        5 => K50,
        6 => K51,
        7 => K70_CINE,
        8 => K71_CINE,
        64 => u64::MAX,
        n if n > 64 => EMPTY,
        n => (1 << n) - 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speaker::*;

    const SEVEN_ONE_FOUR: [u8; 12] = [
        FRONT_LEFT,
        FRONT_RIGHT,
        FRONT_CENTER,
        LOW_FREQUENCY,
        BACK_LEFT,
        BACK_RIGHT,
        SIDE_LEFT,
        SIDE_RIGHT,
        TOP_FRONT_LEFT,
        TOP_FRONT_RIGHT,
        TOP_BACK_LEFT,
        TOP_BACK_RIGHT,
    ];

    #[test]
    fn surround_maps_and_arrangements_translate_both_ways() {
        let five_one = [0, 1, 2, 3, 4, 5];
        assert_eq!(arrangement_from_map(&five_one), Some(K51));
        assert_eq!(channel_map(K51).as_deref(), Some(&five_one[..]));
        // `k71_4`.
        assert_eq!(arrangement_from_map(&SEVEN_ONE_FOUR), Some(0x2_d63f));
        assert_eq!(channel_map(0x2_d63f).as_deref(), Some(&SEVEN_ONE_FOUR[..]));
        // VST3's top side pair is bits 24 and 25, past its mono and first ACN speakers.
        assert_eq!(
            arrangement_from_map(&[TOP_SIDE_LEFT, TOP_SIDE_RIGHT]),
            Some(0b11 << 24)
        );
        // `k91_6_W`: 7.1.4, the top side pair, then the wide pair at bits 59 and 60.
        let mut nine_one_six = SEVEN_ONE_FOUR.to_vec();
        nine_one_six.extend([TOP_SIDE_LEFT, TOP_SIDE_RIGHT, WIDE_LEFT, WIDE_RIGHT]);
        assert_eq!(
            arrangement_from_map(&nine_one_six),
            Some(0x1800_0000_0302_d63f)
        );
        assert_eq!(
            channel_map(0x1800_0000_0302_d63f).as_deref(),
            Some(&nine_one_six[..])
        );
    }

    #[test]
    fn a_map_out_of_vst3_order_has_no_arrangement() {
        // Logic's 7.1: the side pair before the rear pair.
        let logic = [0, 1, 2, 3, SIDE_LEFT, SIDE_RIGHT, BACK_LEFT, BACK_RIGHT];
        assert_eq!(arrangement_from_map(&logic), None);
        assert_eq!(arrangement_from_map(&[FRONT_RIGHT, FRONT_LEFT]), None);
        assert_eq!(arrangement_from_map(&[FRONT_LEFT, FRONT_LEFT]), None);
        assert_eq!(arrangement_from_map(&[]), None);
        assert_eq!(arrangement_from_map(&[LAST + 1]), None);
    }

    #[test]
    fn ambisonic_arrangements_are_acn_by_order() {
        for (order, channels) in [(1, 4), (2, 9), (3, 16), (4, 25), (5, 36), (6, 49), (7, 64)] {
            let arrangement = ambisonic_arrangement(channels).unwrap();
            assert_eq!(channel_count(arrangement), channels, "order {order}");
            assert!(is_ambisonic(arrangement));
            assert_eq!(
                channel_map(arrangement),
                None,
                "ACN speakers have no position"
            );
        }
        assert_eq!(ambisonic_arrangement(5), None);
        assert!(!is_ambisonic(K51));
    }

    #[test]
    fn a_channel_count_has_the_usual_arrangement() {
        assert_eq!(arrangement_for_channels(1), MONO);
        assert_eq!(channel_map(MONO), None, "the mono speaker has no position");
        assert_eq!(arrangement_for_channels(2), STEREO);
        assert_eq!(arrangement_for_channels(6), K51);
        assert_eq!(arrangement_for_channels(4), 0b1111);
        assert_eq!(channel_count(arrangement_for_channels(64)), 64);
        assert_eq!(arrangement_for_channels(65), EMPTY);
        assert_eq!(arrangement_for_channels(0), EMPTY);
    }
}
