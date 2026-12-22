#pragma once

/*
    AUv2 channel layout tags <-> CLAP channel maps

    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.

    An AUv2 host learns which layouts a bus takes from kAudioUnitProperty_SupportedChannelLayoutTags
    and picks one with kAudioUnitProperty_AudioChannelLayout - by its tag, and the tag
    fixes the channel order the host renders in. A CLAP port describes its layout with a
    clap.surround channel map in the plugin's own order. For most layouts there are several
    tags of the same speakers in different orders, and the one a host knows (Logic's 7.1
    is MPEG_7_1_C: L R C LFE Ls Rs Rls Rrs, side pair before the rear one) is rarely the
    order of the plugin (a CLAP, VST3 or WAVE 7.1 has the back pair before the side pair).

    So the wrapper offers every tag of the plugin's speakers, and hands the plugin the
    host's channel buffers in the plugin's order: the buffer pointers are permuted, the
    samples are not touched, and the plugin gets the channel map it declared, which is
    always one it accepts.

    Which CLAP position each channel of a tag is comes from the CoreAudio label table the
    AUv3 wrapper uses (detail/shared/coreaudio_channellayout.h) - the same reading of the
    surround pairs in both formats.
*/

#include <AudioToolbox/AudioToolbox.h>

#include <clap/clap.h>

#include <cstdint>
#include <vector>

namespace Clap::AUv2Channels
{
// Every tag whose channels are the map's set of positions, the one to report by default
// first. Empty when no tag has exactly that set.
std::vector<AudioChannelLayoutTag> tagsForChannelMap(const uint8_t *map, uint32_t count);

// For a tag and the CLAP channel map of the port behind it: auIndexForClapChannel[j] is
// the channel of the tag that carries the plugin's channel j. Returns false - leaving the
// output alone - when the tag does not hold the map's set of positions; the caller then
// keeps the channels in order.
bool channelOrder(AudioChannelLayoutTag tag, const uint8_t *map, uint32_t count,
                  uint32_t *auIndexForClapChannel);

// A set of speakers to ask a plugin for, and the tag it would be offered as.
struct SpeakerSet
{
  AudioChannelLayoutTag tag;
  std::vector<uint8_t> positions;  // in CLAP's ascending order
};

// The surround layouts to ask a plugin for by their speakers, one per set of speakers:
// a tag that only spells an earlier set in another order (MPEG_5_1_B for MPEG_5_1_A) is
// left out. An Atmos tag with a top middle pair is asked for with the top front pair
// first, which is how most plugins state their 5.1.2 and 7.1.2 (see tagsForChannelMap).
std::vector<SpeakerSet> speakerSetsToProbe();

// A layout as a single tag: the tag itself, or for a layout given by channel descriptions
// or a bitmap, the tag of exactly those channels in that order. 0 when there is none.
AudioChannelLayoutTag tagOf(const AudioChannelLayout &layout);
}  // namespace Clap::AUv2Channels
