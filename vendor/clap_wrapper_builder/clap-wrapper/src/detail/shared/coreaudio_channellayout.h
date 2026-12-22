#pragma once

/*
    CoreAudio channel layouts <-> CLAP channel maps

    Copyright (c) 2026 Timo Kaluza (defiantnerd)

    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.

    A CoreAudio AudioChannelLayout - a layout tag, a channel bitmap or a list of channel
    labels - says which speaker each channel of an Audio Unit bus is for, and in which
    order. A CLAP port says the same with a list of CLAP_SURROUND_* positions
    (clap.surround) or an ambisonic configuration (clap.ambisonic).

    These are the translations that need no AVFoundation, in plain C++ on top of
    AudioToolbox, so that every Audio Unit format can share them: the AUv3 wrapper builds
    its AVAudioChannelLayouts from them (auv3_channellayout.h), the AUv2 wrapper its layout
    tags (auv2/channellayouts.h). One table of labels and one reading of the surround
    pairs, so that each format hands a plugin the same channel map for the same layout.
*/

#include <AudioToolbox/AudioToolbox.h>

#include <clap/clap.h>

#include <cstdint>
#include <vector>

namespace Clap::CoreAudioChannels
{
// The channel labels of a layout in channel order, whatever form the layout is in: a tag
// and a bitmap are expanded to the channel descriptions they stand for.
bool labelsOfLayout(const AudioChannelLayout *layout, std::vector<AudioChannelLabel> &labels);

// Builds the CLAP channel map of a layout, in the layout's channel order. Returns false -
// leaving map untouched - when the layout does not have channelCount channels or holds a
// channel CLAP has no position for (discrete channels among them).
bool channelMapFromLayout(const AudioChannelLayout *layout, uint32_t channelCount,
                          std::vector<uint8_t> &map);

// The ambisonic configuration a layout describes. Returns false for anything that is not
// one of the HOA or B-Format tags.
bool ambisonicConfigFromLayout(const AudioChannelLayout *layout, uint32_t channelCount,
                               clap_ambisonic_config_t &config);

// The channel labels of a CLAP channel map, in the map's order. Returns false - leaving
// labels untouched - when the map holds a position twice or one CoreAudio has no label for.
bool labelsFromChannelMap(const uint8_t *map, uint32_t count, std::vector<AudioChannelLabel> &labels);

// The layout tag CoreAudio has for exactly these labels in exactly this order. 0 when
// there is none.
AudioChannelLayoutTag tagForLabels(const std::vector<AudioChannelLabel> &labels);

// The HOA or B-Format tag of an ambisonic port. 0 when CoreAudio has no tag for the
// configuration.
AudioChannelLayoutTag tagForAmbisonicConfig(const clap_ambisonic_config_t &config,
                                            uint32_t channelCount);
}  // namespace Clap::CoreAudioChannels
