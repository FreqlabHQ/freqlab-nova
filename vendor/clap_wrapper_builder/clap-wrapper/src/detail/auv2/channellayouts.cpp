/*
    AUv2 channel layout tags <-> CLAP channel maps

    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.

    see channellayouts.h for details
*/

#pragma clang diagnostic push
// the Atmos and Logic tags are plain constants: using them needs no OS check
#pragma clang diagnostic ignored "-Wunguarded-availability-new"

#include "channellayouts.h"
#include "detail/shared/coreaudio_channellayout.h"

#include <algorithm>

namespace Clap::AUv2Channels
{
namespace
{
// The surround tags offered, in the order they are preferred: for a set of speakers the
// first tag that has them is the one reported for a bus the host has not set a layout on.
// Every known tag of the set is offered, so that a host which sets MPEG_5_1_B or
// Logic_Atmos_7_1_4_B gets its channels put in the plugin's order just the same. What each
// one holds is read from AudioToolbox (kAudioFormatProperty_ChannelLayoutForTag), not
// written down here a second time.
const AudioChannelLayoutTag kSurroundTags[] = {
    kAudioChannelLayoutTag_MPEG_3_0_A,           // L R C
    kAudioChannelLayoutTag_MPEG_3_0_B,           // C L R
    kAudioChannelLayoutTag_MPEG_4_0_A,           // L R C Cs (LCRS)
    kAudioChannelLayoutTag_MPEG_4_0_B,           // C L R Cs
    kAudioChannelLayoutTag_Quadraphonic,         // L R Ls Rs
    kAudioChannelLayoutTag_ITU_2_2,              // L R Ls Rs
    kAudioChannelLayoutTag_MPEG_5_0_A,           // L R C Ls Rs
    kAudioChannelLayoutTag_MPEG_5_0_B,           // L R Ls Rs C
    kAudioChannelLayoutTag_MPEG_5_0_C,           // L C R Ls Rs
    kAudioChannelLayoutTag_MPEG_5_0_D,           // C L R Ls Rs
    kAudioChannelLayoutTag_MPEG_5_1_A,           // L R C LFE Ls Rs
    kAudioChannelLayoutTag_MPEG_5_1_B,           // L R Ls Rs C LFE
    kAudioChannelLayoutTag_MPEG_5_1_C,           // L C R Ls Rs LFE
    kAudioChannelLayoutTag_MPEG_5_1_D,           // C L R Ls Rs LFE
    kAudioChannelLayoutTag_AudioUnit_6_0,        // L R Ls Rs C Cs
    kAudioChannelLayoutTag_MPEG_6_1_A,           // L R C LFE Ls Rs Cs
    kAudioChannelLayoutTag_AudioUnit_7_0,        // L R Ls Rs C Rls Rrs
    kAudioChannelLayoutTag_MPEG_7_1_C,           // L R C LFE Ls Rs Rls Rrs
    kAudioChannelLayoutTag_Logic_7_1_B,          // L R Ls Rs Rls Rrs C LFE
    kAudioChannelLayoutTag_WAVE_7_1,             // L R C LFE Rls Rrs Ls Rs
    kAudioChannelLayoutTag_Atmos_5_1_2,          // L R C LFE Ls Rs Ltm Rtm
    kAudioChannelLayoutTag_Atmos_7_1_2,          // L R C LFE Ls Rs Rls Rrs Ltm Rtm
    kAudioChannelLayoutTag_Atmos_5_1_4,          // L R C LFE Ls Rs Vhl Vhr Ltr Rtr
    kAudioChannelLayoutTag_Atmos_7_1_4,          // L R C LFE Ls Rs Rls Rrs Vhl Vhr Ltr Rtr
    kAudioChannelLayoutTag_Logic_Atmos_7_1_4_B,  // L R Rls Rrs Ls Rs C LFE Vhl Vhr Ltr Rtr
    kAudioChannelLayoutTag_Logic_Atmos_7_1_6,    // L R Rls Rrs Ls Rs C LFE Vhl Vhr Ltm Rtm Ltr Rtr
};

struct TagPositions
{
  AudioChannelLayoutTag tag;
  std::vector<uint8_t> positions;  // CLAP positions, in the tag's channel order
};

// The CLAP positions of a tag's channels, in the tag's order. False for a tag with a
// channel CLAP has no position for.
bool positionsOf(AudioChannelLayoutTag tag, std::vector<uint8_t> &positions)
{
  AudioChannelLayout layout{};
  layout.mChannelLayoutTag = tag;
  return CoreAudioChannels::channelMapFromLayout(&layout, AudioChannelLayoutTag_GetNumberOfChannels(tag),
                                                 positions);
}

// kSurroundTags with their positions, asked of AudioToolbox once.
const std::vector<TagPositions> &surroundTags()
{
  static const std::vector<TagPositions> table = []
  {
    std::vector<TagPositions> result;
    for (auto tag : kSurroundTags)
    {
      TagPositions entry{tag, {}};
      if (positionsOf(tag, entry.positions)) result.push_back(std::move(entry));
    }
    return result;
  }();
  return table;
}

bool contains(const std::vector<uint8_t> &positions, uint8_t position)
{
  return std::find(positions.begin(), positions.end(), position) != positions.end();
}

// Whether a tag's positions are the map's set, in whatever order. On success, positions
// is what the map's channels are called in the tag.
//
// One liberty is taken with the height pair. Atmos_5_1_2 and Atmos_7_1_2 name it "top
// middle" (Ltm/Rtm, CLAP's top side pair), but the 5.1.2 and 7.1.2 most plugins state are
// built on the top front pair, as VST3's k51_2 and k71_2 are. The order is the same either
// way, and a plugin with one 5.1.2 should not lose the tag hosts know it by over the name
// of its height pair: a tag with a top side pair and no top front pair holds a map with
// the top front pair and no top side pair.
bool holdsSet(std::vector<uint8_t> positions, const uint8_t *map, uint32_t count,
              std::vector<uint8_t> &named)
{
  if (!map || positions.size() != count) return false;

  std::vector<uint8_t> wanted(map, map + count);
  if (contains(positions, CLAP_SURROUND_TSL) && contains(positions, CLAP_SURROUND_TSR) &&
      !contains(positions, CLAP_SURROUND_TFL) && !contains(positions, CLAP_SURROUND_TFR) &&
      contains(wanted, CLAP_SURROUND_TFL) && contains(wanted, CLAP_SURROUND_TFR) &&
      !contains(wanted, CLAP_SURROUND_TSL) && !contains(wanted, CLAP_SURROUND_TSR))
  {
    std::replace(positions.begin(), positions.end(), uint8_t{CLAP_SURROUND_TSL},
                 uint8_t{CLAP_SURROUND_TFL});
    std::replace(positions.begin(), positions.end(), uint8_t{CLAP_SURROUND_TSR},
                 uint8_t{CLAP_SURROUND_TFR});
  }

  auto a = positions;
  std::sort(a.begin(), a.end());
  std::sort(wanted.begin(), wanted.end());
  // the same position twice is no layout
  if (std::adjacent_find(wanted.begin(), wanted.end()) != wanted.end()) return false;
  if (a != wanted) return false;

  named = std::move(positions);
  return true;
}
}  // namespace

std::vector<AudioChannelLayoutTag> tagsForChannelMap(const uint8_t *map, uint32_t count)
{
  std::vector<AudioChannelLayoutTag> tags;
  std::vector<uint8_t> named;
  for (const auto &entry : surroundTags())
  {
    if (holdsSet(entry.positions, map, count, named)) tags.push_back(entry.tag);
  }

  // Last, the tag CoreAudio has for exactly the plugin's order, should it be none of the
  // above: it needs no reordering, and is the tag the AUv3 wrapper reports for the port.
  std::vector<AudioChannelLabel> labels;
  if (CoreAudioChannels::labelsFromChannelMap(map, count, labels))
  {
    const auto exact = CoreAudioChannels::tagForLabels(labels);
    if (exact && std::find(tags.begin(), tags.end(), exact) == tags.end()) tags.push_back(exact);
  }
  return tags;
}

std::vector<SpeakerSet> speakerSetsToProbe()
{
  std::vector<SpeakerSet> sets;
  for (const auto &entry : surroundTags())
  {
    const auto &p = entry.positions;
    std::vector<std::vector<uint8_t>> variants;
    if (contains(p, CLAP_SURROUND_TSL) && contains(p, CLAP_SURROUND_TSR) &&
        !contains(p, CLAP_SURROUND_TFL) && !contains(p, CLAP_SURROUND_TFR))
    {
      auto front = p;
      std::replace(front.begin(), front.end(), uint8_t{CLAP_SURROUND_TSL}, uint8_t{CLAP_SURROUND_TFL});
      std::replace(front.begin(), front.end(), uint8_t{CLAP_SURROUND_TSR}, uint8_t{CLAP_SURROUND_TFR});
      variants.push_back(std::move(front));
    }
    variants.push_back(p);

    for (auto &positions : variants)
    {
      std::sort(positions.begin(), positions.end());
      const auto tags = tagsForChannelMap(positions.data(), static_cast<uint32_t>(positions.size()));
      if (tags.empty() || tags.front() != entry.tag) continue;
      sets.push_back({entry.tag, std::move(positions)});
    }
  }
  return sets;
}

bool channelOrder(AudioChannelLayoutTag tag, const uint8_t *map, uint32_t count,
                  uint32_t *auIndexForClapChannel)
{
  std::vector<uint8_t> positions, named;
  if (!auIndexForClapChannel || !positionsOf(tag, positions) ||
      !holdsSet(std::move(positions), map, count, named))
    return false;

  for (uint32_t clap = 0; clap < count; ++clap)
  {
    // holdsSet guarantees every position is found exactly once
    const auto at = std::find(named.begin(), named.end(), map[clap]);
    auIndexForClapChannel[clap] = static_cast<uint32_t>(at - named.begin());
  }
  return true;
}

AudioChannelLayoutTag tagOf(const AudioChannelLayout &layout)
{
  const auto tag = layout.mChannelLayoutTag;
  if (tag != kAudioChannelLayoutTag_UseChannelDescriptions &&
      tag != kAudioChannelLayoutTag_UseChannelBitmap)
    return tag;

  // Only a tag of exactly these channels in exactly this order: the order decides which
  // buffer the plugin is handed as which channel.
  std::vector<AudioChannelLabel> labels;
  if (!CoreAudioChannels::labelsOfLayout(&layout, labels)) return 0;
  return CoreAudioChannels::tagForLabels(labels);
}
}  // namespace Clap::AUv2Channels

#pragma clang diagnostic pop
