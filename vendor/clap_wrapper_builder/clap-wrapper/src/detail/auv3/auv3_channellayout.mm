/*
    AUv3 channel layouts <-> CLAP channel maps

    Copyright (c) 2026 Timo Kaluza (defiantnerd)

    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.

    see auv3_channellayout.h for details
*/

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wnullability-completeness"
// the HOA and Atmos tags and labels are plain constants: using them needs no OS check
#pragma clang diagnostic ignored "-Wunguarded-availability-new"

#include "auv3_channellayout.h"

#include <cstddef>

namespace Clap::AUv3Channels
{
AVAudioChannelLayout *layoutFromChannelMap(const uint8_t *map, uint32_t count)
{
  std::vector<AudioChannelLabel> labels;
  if (!CoreAudioChannels::labelsFromChannelMap(map, count, labels))
  {
    return nil;
  }

  // Hosts show and offer layouts by their tag, so use one where CoreAudio has a tag for
  // exactly these channels in exactly this order.
  if (const auto tag = CoreAudioChannels::tagForLabels(labels))
  {
    return [AVAudioChannelLayout layoutWithLayoutTag:tag];
  }

  const size_t size =
      offsetof(AudioChannelLayout, mChannelDescriptions) + count * sizeof(AudioChannelDescription);
  std::vector<uint8_t> storage(size, 0);
  auto *layout = reinterpret_cast<AudioChannelLayout *>(storage.data());
  layout->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
  layout->mNumberChannelDescriptions = count;
  for (uint32_t i = 0; i < count; ++i)
  {
    layout->mChannelDescriptions[i].mChannelLabel = labels[i];
  }
  return [[AVAudioChannelLayout alloc] initWithLayout:layout];
}

AVAudioChannelLayout *layoutFromAmbisonicConfig(const clap_ambisonic_config_t &config,
                                                uint32_t channelCount)
{
  const auto tag = CoreAudioChannels::tagForAmbisonicConfig(config, channelCount);
  return tag ? [AVAudioChannelLayout layoutWithLayoutTag:tag] : nil;
}

AVAudioChannelLayout *layoutFromChannelCount(uint32_t channelCount)
{
  // in the WAVE channel order, which is the order CLAP's positions are numbered in
  static const uint8_t k30[] = {CLAP_SURROUND_FL, CLAP_SURROUND_FR, CLAP_SURROUND_FC};
  static const uint8_t kQuad[] = {CLAP_SURROUND_FL, CLAP_SURROUND_FR, CLAP_SURROUND_BL,
                                  CLAP_SURROUND_BR};
  static const uint8_t k50[] = {CLAP_SURROUND_FL, CLAP_SURROUND_FR, CLAP_SURROUND_FC, CLAP_SURROUND_BL,
                                CLAP_SURROUND_BR};
  static const uint8_t k51[] = {CLAP_SURROUND_FL,  CLAP_SURROUND_FR, CLAP_SURROUND_FC,
                                CLAP_SURROUND_LFE, CLAP_SURROUND_BL, CLAP_SURROUND_BR};
  static const uint8_t k70[] = {CLAP_SURROUND_FL, CLAP_SURROUND_FR, CLAP_SURROUND_FC, CLAP_SURROUND_BL,
                                CLAP_SURROUND_BR, CLAP_SURROUND_SL, CLAP_SURROUND_SR};
  static const uint8_t k71[] = {CLAP_SURROUND_FL, CLAP_SURROUND_FR, CLAP_SURROUND_FC, CLAP_SURROUND_LFE,
                                CLAP_SURROUND_BL, CLAP_SURROUND_BR, CLAP_SURROUND_SL, CLAP_SURROUND_SR};

  AVAudioChannelLayout *layout = nil;
  switch (channelCount)
  {
    case 0:
      return nil;
    case 1:
      return [AVAudioChannelLayout layoutWithLayoutTag:kAudioChannelLayoutTag_Mono];
    case 2:
      return [AVAudioChannelLayout layoutWithLayoutTag:kAudioChannelLayoutTag_Stereo];
    case 3:
      layout = layoutFromChannelMap(k30, 3);
      break;
    case 4:
      layout = layoutFromChannelMap(kQuad, 4);
      break;
    case 5:
      layout = layoutFromChannelMap(k50, 5);
      break;
    case 6:
      layout = layoutFromChannelMap(k51, 6);
      break;
    case 7:
      layout = layoutFromChannelMap(k70, 7);
      break;
    case 8:
      layout = layoutFromChannelMap(k71, 8);
      break;
    default:
      break;
  }

  if (!layout)
  {
    layout =
        [AVAudioChannelLayout layoutWithLayoutTag:kAudioChannelLayoutTag_DiscreteInOrder | channelCount];
  }
  return layout;
}
}  // namespace Clap::AUv3Channels

#pragma clang diagnostic pop
