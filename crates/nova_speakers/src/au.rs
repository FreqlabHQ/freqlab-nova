//! Audio Unit channel layouts (`AudioChannelLayout`), the speaker positions their channels
//! are, and the tags that hold a set of speakers.
//!
//! A layout is a tag, a bitmap or a list of channel descriptions. A host learns which
//! layouts a bus takes from `SupportedChannelLayoutTags` and picks one with
//! `AudioChannelLayout`, and the tag fixes the channel order the host renders in. For most
//! layouts several tags name the same speakers in different orders, and the one a host
//! knows (Logic's 7.1 is `MPEG_7_1_C`: L R C LFE Ls Rs Rls Rrs, side pair before rear
//! pair) is rarely a plugin's order (a CLAP, VST3 or WAVE 7.1 has the back pair first).
//! So a plugin offers every tag of its speakers and is handed the host's channels in its
//! own order, and a host asking a unit for speakers in its order falls back to one of
//! those tags. What each tag holds is asked of AudioToolbox, not written down here.
//!
//! The tags and their order match clap-wrapper builds' (`auv2/channellayouts.cpp`,
//! `shared/coreaudio_channellayout.cpp`).

#![allow(
    non_upper_case_globals,
    reason = "Apple's constants keep their names, in patterns too"
)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock, PoisonError};

use objc2_audio_toolbox::{
    AudioFormatGetProperty, AudioFormatGetPropertyInfo,
    kAudioFormatProperty_ChannelLayoutForBitmap, kAudioFormatProperty_ChannelLayoutForTag,
    kAudioFormatProperty_TagForChannelLayout,
};
use objc2_core_audio_types::*;
pub use objc2_core_audio_types::{AudioChannelLabel, AudioChannelLayoutTag};

use crate::{AmbisonicConfig, AmbisonicNormalization, AmbisonicOrdering, ambisonic_order, speaker};

/// `kAudioChannelLayoutTag_Mono`.
pub const MONO: AudioChannelLayoutTag = kAudioChannelLayoutTag_Mono;
/// `kAudioChannelLayoutTag_Stereo`: L R.
pub const STEREO: AudioChannelLayoutTag = kAudioChannelLayoutTag_Stereo;
/// `kAudioChannelLayoutTag_UseChannelDescriptions`: the layout lists its channels.
pub const USE_CHANNEL_DESCRIPTIONS: AudioChannelLayoutTag =
    kAudioChannelLayoutTag_UseChannelDescriptions;
/// `kAudioChannelLayoutTag_UseChannelBitmap`: the layout is a bitmap of speakers.
pub const USE_CHANNEL_BITMAP: AudioChannelLayoutTag = kAudioChannelLayoutTag_UseChannelBitmap;

/// CoreAudio channel labels and speaker positions. Ls/Rs depend on context (the surround
/// pair of a 5.1, the side pair of a 7.1 that also has Rls/Rrs) and are handled apart;
/// both top-back label spellings are read, the Atmos one written.
const LABELS: &[(AudioChannelLabel, u8)] = &[
    (kAudioChannelLabel_Left, speaker::FRONT_LEFT),
    (kAudioChannelLabel_Right, speaker::FRONT_RIGHT),
    (kAudioChannelLabel_Center, speaker::FRONT_CENTER),
    (kAudioChannelLabel_LFEScreen, speaker::LOW_FREQUENCY),
    (kAudioChannelLabel_RearSurroundLeft, speaker::BACK_LEFT),
    (kAudioChannelLabel_RearSurroundRight, speaker::BACK_RIGHT),
    (kAudioChannelLabel_LeftSurroundDirect, speaker::SIDE_LEFT),
    (kAudioChannelLabel_RightSurroundDirect, speaker::SIDE_RIGHT),
    (kAudioChannelLabel_LeftCenter, speaker::FRONT_LEFT_OF_CENTER),
    (
        kAudioChannelLabel_RightCenter,
        speaker::FRONT_RIGHT_OF_CENTER,
    ),
    (kAudioChannelLabel_CenterSurround, speaker::BACK_CENTER),
    (kAudioChannelLabel_TopCenterSurround, speaker::TOP_CENTER),
    (
        kAudioChannelLabel_VerticalHeightLeft,
        speaker::TOP_FRONT_LEFT,
    ),
    (
        kAudioChannelLabel_VerticalHeightCenter,
        speaker::TOP_FRONT_CENTER,
    ),
    (
        kAudioChannelLabel_VerticalHeightRight,
        speaker::TOP_FRONT_RIGHT,
    ),
    (kAudioChannelLabel_LeftTopRear, speaker::TOP_BACK_LEFT),
    (kAudioChannelLabel_CenterTopRear, speaker::TOP_BACK_CENTER),
    (kAudioChannelLabel_RightTopRear, speaker::TOP_BACK_RIGHT),
    (kAudioChannelLabel_TopBackLeft, speaker::TOP_BACK_LEFT),
    (kAudioChannelLabel_TopBackCenter, speaker::TOP_BACK_CENTER),
    (kAudioChannelLabel_TopBackRight, speaker::TOP_BACK_RIGHT),
    (kAudioChannelLabel_LeftTopMiddle, speaker::TOP_SIDE_LEFT),
    (kAudioChannelLabel_RightTopMiddle, speaker::TOP_SIDE_RIGHT),
    (kAudioChannelLabel_LeftWide, speaker::WIDE_LEFT),
    (kAudioChannelLabel_RightWide, speaker::WIDE_RIGHT),
];

/// The number of channels a tag carries (`AudioChannelLayoutTag_GetNumberOfChannels`).
pub fn tag_channels(tag: AudioChannelLayoutTag) -> u32 {
    tag & 0xffff
}

/// An `AudioChannelLayout` header (tag, bitmap, description count); descriptions follow.
#[repr(C)]
#[derive(Clone, Copy)]
struct LayoutHeader {
    tag: AudioChannelLayoutTag,
    bitmap: u32,
    descriptions: u32,
}

/// `AudioChannelDescription`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Description {
    label: AudioChannelLabel,
    flags: u32,
    coordinates: [f32; 3],
}

const HEADER_BYTES: usize = std::mem::size_of::<LayoutHeader>();
const DESCRIPTION_BYTES: usize = std::mem::size_of::<Description>();

/// A channel layout as a unit or host sends it: a tag, a bitmap, or channel descriptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The layout tag, or [`USE_CHANNEL_BITMAP`] / [`USE_CHANNEL_DESCRIPTIONS`] for the
    /// fields below.
    pub tag: AudioChannelLayoutTag,
    /// The `AudioChannelBitmap` of speakers, read when the tag is [`USE_CHANNEL_BITMAP`].
    pub bitmap: u32,
    /// Each channel's label in order, read when the tag is [`USE_CHANNEL_DESCRIPTIONS`].
    pub labels: Vec<AudioChannelLabel>,
}

impl Layout {
    /// The layout a plain tag names, with no bitmap or descriptions.
    pub fn of_tag(tag: AudioChannelLayoutTag) -> Self {
        Self {
            tag,
            bitmap: 0,
            labels: Vec::new(),
        }
    }

    /// Reads an `AudioChannelLayout` of `size` bytes; `None` when it's too short for the
    /// descriptions it claims.
    ///
    /// # Safety
    ///
    /// `data` must point at `size` readable bytes.
    pub unsafe fn read(data: *const c_void, size: usize) -> Option<Self> {
        if size < HEADER_BYTES {
            return None;
        }
        // SAFETY: at least a header's bytes, read unaligned.
        let header = unsafe { data.cast::<LayoutHeader>().read_unaligned() };
        let count = header.descriptions as usize;
        if size < HEADER_BYTES + count * DESCRIPTION_BYTES {
            return None;
        }
        let labels = (0..count)
            .map(|index| {
                // SAFETY: inside the size checked above.
                unsafe {
                    data.cast::<u8>()
                        .add(HEADER_BYTES + index * DESCRIPTION_BYTES)
                        .cast::<Description>()
                        .read_unaligned()
                        .label
                }
            })
            .collect();
        Some(Self {
            tag: header.tag,
            bitmap: header.bitmap,
            labels,
        })
    }

    /// The layout's bytes as a property takes and returns them: the header and its
    /// descriptions (none for a tag), as `AUChannelLayout::Size` counts them.
    pub fn bytes(&self) -> Vec<u8> {
        let header = LayoutHeader {
            tag: self.tag,
            bitmap: self.bitmap,
            descriptions: self.labels.len() as u32,
        };
        let size = HEADER_BYTES + self.labels.len() * DESCRIPTION_BYTES;
        let mut bytes = vec![0u8; size];
        // SAFETY: the vector holds a header and every description.
        unsafe {
            bytes
                .as_mut_ptr()
                .cast::<LayoutHeader>()
                .write_unaligned(header);
            for (index, &label) in self.labels.iter().enumerate() {
                bytes
                    .as_mut_ptr()
                    .add(HEADER_BYTES + index * DESCRIPTION_BYTES)
                    .cast::<Description>()
                    .write_unaligned(Description {
                        label,
                        ..Description::default()
                    });
            }
        }
        bytes
    }

    /// How many channels the layout has.
    pub fn channels(&self) -> u32 {
        match self.tag {
            kAudioChannelLayoutTag_UseChannelDescriptions => self.labels.len() as u32,
            kAudioChannelLayoutTag_UseChannelBitmap => self.bitmap.count_ones(),
            tag => tag_channels(tag),
        }
    }
}

/// The labels of a layout's channels in order, asking AudioToolbox for a tag's or a
/// bitmap's.
fn labels_of(layout: &Layout) -> Option<Vec<AudioChannelLabel>> {
    if layout.tag == kAudioChannelLayoutTag_UseChannelDescriptions {
        return Some(layout.labels.clone());
    }
    let (property, specifier): (u32, [u32; 1]) =
        if layout.tag == kAudioChannelLayoutTag_UseChannelBitmap {
            (kAudioFormatProperty_ChannelLayoutForBitmap, [layout.bitmap])
        } else {
            (kAudioFormatProperty_ChannelLayoutForTag, [layout.tag])
        };
    let mut size = 0u32;
    // SAFETY: a 4-byte specifier, as both properties take.
    let status = unsafe {
        AudioFormatGetPropertyInfo(
            property,
            4,
            specifier.as_ptr().cast(),
            std::ptr::NonNull::from(&mut size),
        )
    };
    if status != 0 || (size as usize) < HEADER_BYTES {
        return None;
    }
    let mut storage = vec![0u32; (size as usize).div_ceil(4)];
    // SAFETY: storage of `size` bytes, 4-byte aligned like the layout.
    let status = unsafe {
        AudioFormatGetProperty(
            property,
            4,
            specifier.as_ptr().cast(),
            &mut size,
            storage.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: AudioToolbox wrote `size` bytes of layout.
    unsafe { Layout::read(storage.as_ptr().cast(), size as usize) }.map(|layout| layout.labels)
}

/// The speaker position of each channel of a layout, in its order; `None` for a layout with
/// a channel no position is, or two on one position.
pub fn positions_of(layout: &Layout) -> Option<Vec<u8>> {
    let labels = labels_of(layout)?;
    if labels.is_empty() {
        return None;
    }
    let rear_pair = labels.contains(&kAudioChannelLabel_RearSurroundLeft)
        || labels.contains(&kAudioChannelLabel_RearSurroundRight);
    let mut positions = Vec::with_capacity(labels.len());
    for label in labels {
        let position = match label {
            kAudioChannelLabel_LeftSurround if rear_pair => speaker::SIDE_LEFT,
            kAudioChannelLabel_LeftSurround => speaker::BACK_LEFT,
            kAudioChannelLabel_RightSurround if rear_pair => speaker::SIDE_RIGHT,
            kAudioChannelLabel_RightSurround => speaker::BACK_RIGHT,
            label => LABELS
                .iter()
                .find(|(known, _)| *known == label)
                .map(|&(_, position)| position)?,
        };
        if positions.contains(&position) {
            return None;
        }
        positions.push(position);
    }
    Some(positions)
}

/// The label a speaker position is written as, given the rest of the map.
fn label_of(position: u8, map: &[u8]) -> Option<AudioChannelLabel> {
    let side_pair = map.contains(&speaker::SIDE_LEFT) || map.contains(&speaker::SIDE_RIGHT);
    match position {
        speaker::SIDE_LEFT => Some(kAudioChannelLabel_LeftSurround),
        speaker::SIDE_RIGHT => Some(kAudioChannelLabel_RightSurround),
        speaker::BACK_LEFT if side_pair => Some(kAudioChannelLabel_RearSurroundLeft),
        speaker::BACK_LEFT => Some(kAudioChannelLabel_LeftSurround),
        speaker::BACK_RIGHT if side_pair => Some(kAudioChannelLabel_RearSurroundRight),
        speaker::BACK_RIGHT => Some(kAudioChannelLabel_RightSurround),
        position => LABELS
            .iter()
            .find(|&&(_, known)| known == position)
            .map(|&(label, _)| label),
    }
}

/// The label of each channel of a channel map, in its order; `None` when a position has
/// no label or two channels would share one.
pub fn labels_for_map(map: &[u8]) -> Option<Vec<AudioChannelLabel>> {
    let labels: Vec<AudioChannelLabel> = map
        .iter()
        .map(|&position| label_of(position, map))
        .collect::<Option<_>>()?;
    let distinct = labels
        .iter()
        .enumerate()
        .all(|(index, label)| !labels[..index].contains(label));
    (!labels.is_empty() && distinct).then_some(labels)
}

/// The tag of exactly these channels in exactly this order, or 0.
pub fn tag_for_labels(labels: &[AudioChannelLabel]) -> AudioChannelLayoutTag {
    if labels.is_empty() {
        return 0;
    }
    let layout = Layout {
        tag: kAudioChannelLayoutTag_UseChannelDescriptions,
        bitmap: 0,
        labels: labels.to_vec(),
    };
    let bytes = layout.bytes();
    let mut tag: AudioChannelLayoutTag = 0;
    let mut size = 4u32;
    // SAFETY: a full layout as the specifier, a 4-byte tag out.
    let status = unsafe {
        AudioFormatGetProperty(
            kAudioFormatProperty_TagForChannelLayout,
            bytes.len() as u32,
            bytes.as_ptr().cast(),
            &mut size,
            (&mut tag as *mut AudioChannelLayoutTag).cast(),
        )
    };
    // Checked rather than trusted: the order is what the audio is handed over in.
    if status == 0
        && tag != kAudioChannelLayoutTag_UseChannelDescriptions
        && labels_of(&Layout::of_tag(tag)).as_deref() == Some(labels)
    {
        tag
    } else {
        0
    }
}

/// The layout of a channel map in its own order: the tag of exactly that order where one
/// exists, else the channels described one by one. `None` when a position has no label.
pub fn layout_for_map(map: &[u8]) -> Option<Layout> {
    let labels = labels_for_map(map)?;
    Some(match tag_for_labels(&labels) {
        0 => Layout {
            tag: kAudioChannelLayoutTag_UseChannelDescriptions,
            bitmap: 0,
            labels,
        },
        tag => Layout::of_tag(tag),
    })
}

/// The surround tags offered, in the order they are preferred: for a set of speakers the
/// first tag that holds it is reported for a bus the host has set no layout on.
const SURROUND_TAGS: &[AudioChannelLayoutTag] = &[
    kAudioChannelLayoutTag_MPEG_3_0_A,
    kAudioChannelLayoutTag_MPEG_3_0_B,
    kAudioChannelLayoutTag_MPEG_4_0_A,
    kAudioChannelLayoutTag_MPEG_4_0_B,
    kAudioChannelLayoutTag_Quadraphonic,
    kAudioChannelLayoutTag_ITU_2_2,
    kAudioChannelLayoutTag_MPEG_5_0_A,
    kAudioChannelLayoutTag_MPEG_5_0_B,
    kAudioChannelLayoutTag_MPEG_5_0_C,
    kAudioChannelLayoutTag_MPEG_5_0_D,
    kAudioChannelLayoutTag_MPEG_5_1_A,
    kAudioChannelLayoutTag_MPEG_5_1_B,
    kAudioChannelLayoutTag_MPEG_5_1_C,
    kAudioChannelLayoutTag_MPEG_5_1_D,
    kAudioChannelLayoutTag_AudioUnit_6_0,
    kAudioChannelLayoutTag_MPEG_6_1_A,
    kAudioChannelLayoutTag_AudioUnit_7_0,
    kAudioChannelLayoutTag_MPEG_7_1_C,
    kAudioChannelLayoutTag_Logic_7_1_B,
    kAudioChannelLayoutTag_WAVE_7_1,
    kAudioChannelLayoutTag_Atmos_5_1_2,
    kAudioChannelLayoutTag_Atmos_7_1_2,
    kAudioChannelLayoutTag_Atmos_5_1_4,
    kAudioChannelLayoutTag_Atmos_7_1_4,
    kAudioChannelLayoutTag_Logic_Atmos_7_1_4_B,
    kAudioChannelLayoutTag_Logic_Atmos_7_1_6,
    kAudioChannelLayoutTag_Atmos_9_1_6,
];

fn positions_of_tag(tag: AudioChannelLayoutTag) -> Option<Vec<u8>> {
    positions_of(&Layout::of_tag(tag))
        .filter(|positions| positions.len() as u32 == tag_channels(tag))
}

/// `SURROUND_TAGS` with their positions, asked of AudioToolbox once.
fn surround_tags() -> &'static [(AudioChannelLayoutTag, Vec<u8>)] {
    static TABLE: OnceLock<Vec<(AudioChannelLayoutTag, Vec<u8>)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        SURROUND_TAGS
            .iter()
            .filter_map(|&tag| Some((tag, positions_of_tag(tag)?)))
            .collect()
    })
}

const TOP_SIDE_PAIR: [u8; 2] = [speaker::TOP_SIDE_LEFT, speaker::TOP_SIDE_RIGHT];
const TOP_FRONT_PAIR: [u8; 2] = [speaker::TOP_FRONT_LEFT, speaker::TOP_FRONT_RIGHT];

/// Whether `positions` has both speakers of `pair` and neither of `other`.
fn has_pair_without(positions: &[u8], pair: [u8; 2], other: [u8; 2]) -> bool {
    pair.iter().all(|position| positions.contains(position))
        && !other.iter().any(|position| positions.contains(position))
}

/// `position`, with the top side pair moved to the top front pair.
fn top_side_as_top_front(position: u8) -> u8 {
    match position {
        speaker::TOP_SIDE_LEFT => speaker::TOP_FRONT_LEFT,
        speaker::TOP_SIDE_RIGHT => speaker::TOP_FRONT_RIGHT,
        other => other,
    }
}

/// Whether `positions` (a tag's) are the set `map`, in any order; on success, what the
/// map's channels are called in the tag. A tag with a top middle pair and no top front
/// pair holds a map with the top front pair instead: most plugins build 5.1.2 and 7.1.2 on
/// the top front pair (as VST3's k51_2 and k71_2 do), and the order is the same.
fn holds_set(mut positions: Vec<u8>, map: &[u8]) -> Option<Vec<u8>> {
    if positions.len() != map.len() {
        return None;
    }
    if has_pair_without(&positions, TOP_SIDE_PAIR, TOP_FRONT_PAIR)
        && has_pair_without(map, TOP_FRONT_PAIR, TOP_SIDE_PAIR)
    {
        for position in &mut positions {
            *position = top_side_as_top_front(*position);
        }
    }
    let mut sorted = positions.clone();
    sorted.sort_unstable();
    let mut wanted = map.to_vec();
    wanted.sort_unstable();
    if wanted.windows(2).any(|pair| pair[0] == pair[1]) || sorted != wanted {
        return None;
    }
    Some(positions)
}

/// Every tag whose channels are `map`'s positions, the one to report by default first.
/// Cached per process: AudioToolbox's answers don't change.
pub fn tags_for_map(map: &[u8]) -> Vec<AudioChannelLayoutTag> {
    static KNOWN: OnceLock<Mutex<HashMap<Vec<u8>, Vec<AudioChannelLayoutTag>>>> = OnceLock::new();
    KNOWN
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(map.to_vec())
        .or_insert_with(|| find_tags_for_map(map))
        .clone()
}

fn find_tags_for_map(map: &[u8]) -> Vec<AudioChannelLayoutTag> {
    let mut tags: Vec<AudioChannelLayoutTag> = surround_tags()
        .iter()
        .filter(|(_, positions)| holds_set(positions.clone(), map).is_some())
        .map(|&(tag, _)| tag)
        .collect();
    // Last, the tag of exactly the plugin's order, should it be none of the above.
    if let Some(labels) = labels_for_map(map) {
        let exact = tag_for_labels(&labels);
        if exact != 0 && !tags.contains(&exact) {
            tags.push(exact);
        }
    }
    tags
}

/// For a tag and the plugin's map behind it: for each plugin channel, the tag's channel
/// that carries it. `None` when the tag doesn't hold the map's speakers.
pub fn channel_order(tag: AudioChannelLayoutTag, map: &[u8]) -> Option<Vec<u32>> {
    let named = holds_set(positions_of_tag(tag)?, map)?;
    map.iter()
        .map(|position| {
            named
                .iter()
                .position(|named| named == position)
                .map(|at| at as u32)
        })
        .collect()
}

/// A surround layout to ask a plugin for, and the tag it would be offered as.
#[derive(Debug)]
pub struct SpeakerSet {
    /// The layout tag the set is offered to hosts as.
    pub tag: AudioChannelLayoutTag,
    /// The set's speakers, as the plugin API's speaker positions, in ascending order.
    pub positions: Vec<u8>,
}

/// The surround layouts to probe a plugin for, one per set of speakers (a tag that spells
/// an earlier set in another order is left out). An Atmos tag with a top middle pair is
/// asked for with the top front pair first. Cached per process.
pub fn speaker_sets_to_probe() -> &'static [SpeakerSet] {
    static SETS: OnceLock<Vec<SpeakerSet>> = OnceLock::new();
    SETS.get_or_init(find_speaker_sets)
}

fn find_speaker_sets() -> Vec<SpeakerSet> {
    let mut sets = Vec::new();
    for (tag, positions) in surround_tags() {
        let mut variants = Vec::new();
        if has_pair_without(positions, TOP_SIDE_PAIR, TOP_FRONT_PAIR) {
            variants.push(
                positions
                    .iter()
                    .map(|&position| top_side_as_top_front(position))
                    .collect::<Vec<u8>>(),
            );
        }
        variants.push(positions.clone());
        for mut variant in variants {
            variant.sort_unstable();
            if tags_for_map(&variant).first() == Some(tag) {
                sets.push(SpeakerSet {
                    tag: *tag,
                    positions: variant,
                });
            }
        }
    }
    sets
}

/// A layout as one tag: the tag itself, or for channel descriptions or a bitmap, the tag of
/// exactly those channels in that order; 0 when there is none.
pub fn tag_of(layout: &Layout) -> AudioChannelLayoutTag {
    if layout.tag != kAudioChannelLayoutTag_UseChannelDescriptions
        && layout.tag != kAudioChannelLayoutTag_UseChannelBitmap
    {
        return layout.tag;
    }
    labels_of(layout).map_or(0, |labels| tag_for_labels(&labels))
}

/// The HOA tag of an ambisonic configuration with `channels` channels, or 0.
pub fn tag_for_ambisonic(config: AmbisonicConfig, channels: u32) -> AudioChannelLayoutTag {
    if ambisonic_order(channels).is_none() {
        return 0;
    }
    match (config.ordering, config.normalization) {
        (AmbisonicOrdering::Acn, AmbisonicNormalization::Sn3d) => {
            kAudioChannelLayoutTag_HOA_ACN_SN3D | channels
        }
        (AmbisonicOrdering::Acn, AmbisonicNormalization::N3d) => {
            kAudioChannelLayoutTag_HOA_ACN_N3D | channels
        }
        (AmbisonicOrdering::FuMa, AmbisonicNormalization::MaxN) if channels == 4 => {
            kAudioChannelLayoutTag_Ambisonic_B_Format
        }
        _ => 0,
    }
}

/// The ambisonic configuration a tag is ([`tag_for_ambisonic`] backwards), if it is one.
pub fn ambisonic_of_tag(tag: AudioChannelLayoutTag) -> Option<AmbisonicConfig> {
    let config = match tag & !0xffff {
        kAudioChannelLayoutTag_HOA_ACN_SN3D => AmbisonicConfig::ACN_SN3D,
        kAudioChannelLayoutTag_HOA_ACN_N3D => AmbisonicConfig {
            ordering: AmbisonicOrdering::Acn,
            normalization: AmbisonicNormalization::N3d,
        },
        _ if tag == kAudioChannelLayoutTag_Ambisonic_B_Format => AmbisonicConfig {
            ordering: AmbisonicOrdering::FuMa,
            normalization: AmbisonicNormalization::MaxN,
        },
        _ => return None,
    };
    (tag_for_ambisonic(config, tag_channels(tag)) == tag).then_some(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speaker::*;

    #[test]
    fn a_layout_round_trips_through_its_bytes() {
        let layout = Layout {
            tag: kAudioChannelLayoutTag_UseChannelDescriptions,
            bitmap: 0,
            labels: vec![kAudioChannelLabel_Left, kAudioChannelLabel_Right],
        };
        let bytes = layout.bytes();
        // SAFETY: the bytes just written.
        let read = unsafe { Layout::read(bytes.as_ptr().cast(), bytes.len()) }.unwrap();
        assert_eq!(read, layout);
        assert_eq!(tag_of(&layout), STEREO);
        // SAFETY: too short on purpose.
        assert!(unsafe { Layout::read(bytes.as_ptr().cast(), 20) }.is_none());
    }

    #[test]
    fn ambisonic_tags_need_square_channel_counts_and_read_back() {
        let third = tag_for_ambisonic(AmbisonicConfig::ACN_SN3D, 16);
        assert_eq!(third, kAudioChannelLayoutTag_HOA_ACN_SN3D | 16);
        assert_eq!(ambisonic_of_tag(third), Some(AmbisonicConfig::ACN_SN3D));
        assert_eq!(tag_for_ambisonic(AmbisonicConfig::ACN_SN3D, 5), 0);
        assert_eq!(
            ambisonic_of_tag(kAudioChannelLayoutTag_HOA_ACN_SN3D | 5),
            None
        );
        let b_format = AmbisonicConfig {
            ordering: AmbisonicOrdering::FuMa,
            normalization: AmbisonicNormalization::MaxN,
        };
        assert_eq!(
            ambisonic_of_tag(tag_for_ambisonic(b_format, 4)),
            Some(b_format)
        );
        assert_eq!(ambisonic_of_tag(STEREO), None);
    }

    #[test]
    fn a_map_is_laid_out_in_its_own_order() {
        // 5.1 in WAVE order has a tag of its own (`MPEG_5_1_A`).
        let five_one = [0, 1, 2, 3, 4, 5];
        let layout = layout_for_map(&five_one).unwrap();
        assert_ne!(layout.tag, USE_CHANNEL_DESCRIPTIONS);
        assert_eq!(positions_of(&layout).as_deref(), Some(&five_one[..]));
        // 7.1.4 in the plugin order: read back as given, whatever AudioToolbox calls it.
        let seven_one_four = [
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
        let layout = layout_for_map(&seven_one_four).unwrap();
        assert_eq!(layout.channels(), 12);
        assert_eq!(positions_of(&layout).as_deref(), Some(&seven_one_four[..]));
        // An order no tag has is described channel by channel.
        let swapped = [FRONT_RIGHT, FRONT_LEFT];
        let layout = layout_for_map(&swapped).unwrap();
        assert_eq!(layout.tag, USE_CHANNEL_DESCRIPTIONS);
        assert_eq!(positions_of(&layout).as_deref(), Some(&swapped[..]));
        assert!(layout_for_map(&[FRONT_LEFT, FRONT_LEFT]).is_none());
        assert!(layout_for_map(&[LAST + 1]).is_none());
        assert!(layout_for_map(&[]).is_none());
    }

    const SEVEN_ONE: [u8; 8] = [
        speaker::FRONT_LEFT,
        speaker::FRONT_RIGHT,
        speaker::FRONT_CENTER,
        speaker::LOW_FREQUENCY,
        speaker::BACK_LEFT,
        speaker::BACK_RIGHT,
        speaker::SIDE_LEFT,
        speaker::SIDE_RIGHT,
    ];

    #[test]
    fn a_7_1_map_is_offered_as_every_7_1_tag_logics_first() {
        let tags = tags_for_map(&SEVEN_ONE);
        assert_eq!(tags.first(), Some(&kAudioChannelLayoutTag_MPEG_7_1_C));
        assert!(tags.contains(&kAudioChannelLayoutTag_WAVE_7_1));
        assert!(tags.contains(&kAudioChannelLayoutTag_Logic_7_1_B));
    }

    #[test]
    fn mpeg_7_1_c_swaps_the_side_and_back_pairs() {
        // L R C LFE Ls Rs Rls Rrs: the plugin's back pair (4, 5) is AU channels 6 and 7.
        let order = channel_order(kAudioChannelLayoutTag_MPEG_7_1_C, &SEVEN_ONE).unwrap();
        assert_eq!(order, [0, 1, 2, 3, 6, 7, 4, 5]);
        let stereo = [speaker::FRONT_LEFT, speaker::FRONT_RIGHT];
        assert!(channel_order(kAudioChannelLayoutTag_MPEG_7_1_C, &stereo).is_none());
    }

    #[test]
    fn a_9_1_6_map_is_offered_as_the_atmos_tag() {
        let nine_one_six = [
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
            TOP_SIDE_LEFT,
            TOP_SIDE_RIGHT,
            WIDE_LEFT,
            WIDE_RIGHT,
        ];
        assert_eq!(
            tags_for_map(&nine_one_six).first(),
            Some(&kAudioChannelLayoutTag_Atmos_9_1_6)
        );
        // L R C LFE Ls Rs Rls Rrs Lw Rw Vhl Vhr Ltm Rtm Ltr Rtr.
        let order = channel_order(kAudioChannelLayoutTag_Atmos_9_1_6, &nine_one_six).unwrap();
        assert_eq!(
            order,
            [0, 1, 2, 3, 6, 7, 4, 5, 10, 11, 14, 15, 12, 13, 8, 9]
        );
        let layout = layout_for_map(&nine_one_six).unwrap();
        assert_eq!(positions_of(&layout).as_deref(), Some(&nine_one_six[..]));
        assert!(
            speaker_sets_to_probe()
                .iter()
                .any(|set| set.tag == kAudioChannelLayoutTag_Atmos_9_1_6)
        );
    }

    #[test]
    fn probed_sets_include_5_1_2_on_the_top_front_pair() {
        let sets = speaker_sets_to_probe();
        let atmos = sets
            .iter()
            .find(|set| set.tag == kAudioChannelLayoutTag_Atmos_5_1_2)
            .expect("5.1.2 probed");
        assert!(atmos.positions.contains(&speaker::TOP_FRONT_LEFT));
    }
}
