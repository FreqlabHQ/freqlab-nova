// [Freqlab Nova] AU channel layout tags and the channel order they imply.
//
// The AUv2 wrapper reports a layout tag for every layout the CLAP plugin takes, accepts
// the host's choice through kAudioUnitProperty_AudioChannelLayout, and hands the plugin
// the host's channel buffers in the plugin's order. AU's 7.1 family carries the side
// surrounds on channels 4-5 and the rear ones on 6-7, where a CLAP 7.1 has back on 4-5
// and side on 6-7, so for those tags the wrapper permutes the buffer pointers.
//
// This host checks that end to end with a plugin that tells its channels apart: Nova
// Latency Probe's hidden "Tag Channels" switch adds n + 1 to the plugin's channel n. The
// input carries 100 * (k + 1) on AU channel k, so AU output channel k must come back as
// 100 * (k + 1) + (the plugin channel AU channel k is) + 1: the hundreds say the input
// and output orders agree, the units say which plugin channel it was.
//
// Every plugin gets the basic checks (tags reported, a writable default layout). The
// order checks are skipped for a plugin without an input (instruments), without 7.1, or
// without the switch, and the 7.1.4 ones for a plugin without 7.1.4.
#include <AudioToolbox/AudioToolbox.h>
#include <CoreFoundation/CoreFoundation.h>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <stdexcept>
#include <string>
#include <vector>

static constexpr double kSampleRate = 48000;
static constexpr UInt32 kBlockFrames = 256;

struct NotApplicable : std::runtime_error
{
  using std::runtime_error::runtime_error;
};

static void require(bool condition, const std::string &message)
{
  if (!condition) throw std::runtime_error(message);
}
static void ok(OSStatus status, const char *what)
{
  if (status != noErr)
    throw std::runtime_error(std::string(what) + " failed: " + std::to_string(status));
}

static OSStatus input(void *, AudioUnitRenderActionFlags *, const AudioTimeStamp *, UInt32,
                      UInt32 frames, AudioBufferList *buffers)
{
  for (UInt32 c = 0; c < buffers->mNumberBuffers; ++c)
    std::fill_n(static_cast<float *>(buffers->mBuffers[c].mData), frames, 100.0f * float(c + 1));
  return noErr;
}

static AudioUnit load(const char *path)
{
  auto url = CFURLCreateFromFileSystemRepresentation(nullptr, reinterpret_cast<const UInt8 *>(path),
                                                     std::char_traits<char>::length(path), true);
  auto bundle = CFBundleCreate(nullptr, url);
  CFRelease(url);
  require(bundle && CFBundleLoadExecutable(bundle), "Cannot load AU bundle");
  auto info =
      static_cast<CFArrayRef>(CFBundleGetValueForInfoDictionaryKey(bundle, CFSTR("AudioComponents")));
  auto componentInfo = static_cast<CFDictionaryRef>(CFArrayGetValueAtIndex(info, 0));
  auto code = [&](CFStringRef key)
  {
    char text[5]{};
    require(CFStringGetCString(static_cast<CFStringRef>(CFDictionaryGetValue(componentInfo, key)), text,
                               sizeof(text), kCFStringEncodingASCII),
            "Invalid AU code");
    return (UInt32(text[0]) << 24) | (UInt32(text[1]) << 16) | (UInt32(text[2]) << 8) | UInt32(text[3]);
  };
  AudioComponentDescription description{code(CFSTR("type")), code(CFSTR("subtype")),
                                        code(CFSTR("manufacturer")), 0, 0};
  auto factory = reinterpret_cast<AudioComponentFactoryFunction>(CFBundleGetFunctionPointerForName(
      bundle, static_cast<CFStringRef>(CFDictionaryGetValue(componentInfo, CFSTR("factoryFunction")))));
  require(factory != nullptr, "Cannot find AU factory");
  auto component = AudioComponentRegister(&description, CFSTR("Channel layout test"), 1, factory);
  AudioUnit unit = nullptr;
  ok(AudioComponentInstanceNew(component, &unit), "AudioComponentInstanceNew");
  CFRelease(bundle);
  return unit;
}

static std::vector<AudioChannelLayoutTag> supportedTags(AudioUnit unit, AudioUnitScope scope)
{
  UInt32 size = 0;
  Boolean writable = false;
  ok(AudioUnitGetPropertyInfo(unit, kAudioUnitProperty_SupportedChannelLayoutTags, scope, 0, &size,
                              &writable),
     "SupportedChannelLayoutTags info");
  std::vector<AudioChannelLayoutTag> tags(size / sizeof(AudioChannelLayoutTag));
  ok(AudioUnitGetProperty(unit, kAudioUnitProperty_SupportedChannelLayoutTags, scope, 0, tags.data(),
                          &size),
     "SupportedChannelLayoutTags");
  return tags;
}

static bool has(const std::vector<AudioChannelLayoutTag> &tags, AudioChannelLayoutTag tag)
{
  return std::find(tags.begin(), tags.end(), tag) != tags.end();
}

static AudioChannelLayoutTag currentTag(AudioUnit unit, AudioUnitScope scope)
{
  UInt32 size = 0;
  Boolean writable = false;
  ok(AudioUnitGetPropertyInfo(unit, kAudioUnitProperty_AudioChannelLayout, scope, 0, &size, &writable),
     "AudioChannelLayout info");
  require(writable, "AudioChannelLayout is not writable (Logic only sends layouts to writable ones)");
  std::vector<char> storage(size);
  ok(AudioUnitGetProperty(unit, kAudioUnitProperty_AudioChannelLayout, scope, 0, storage.data(), &size),
     "AudioChannelLayout");
  return reinterpret_cast<AudioChannelLayout *>(storage.data())->mChannelLayoutTag;
}

static OSStatus setTag(AudioUnit unit, AudioUnitScope scope, AudioChannelLayoutTag tag)
{
  AudioChannelLayout layout{};
  layout.mChannelLayoutTag = tag;
  return AudioUnitSetProperty(unit, kAudioUnitProperty_AudioChannelLayout, scope, 0, &layout,
                              sizeof(layout));
}

static void setChannels(AudioUnit unit, UInt32 channels)
{
  AudioStreamBasicDescription format{};
  format.mSampleRate = kSampleRate;
  format.mFormatID = kAudioFormatLinearPCM;
  format.mFormatFlags =
      kAudioFormatFlagIsFloat | kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsPacked;
  format.mBytesPerPacket = format.mBytesPerFrame = 4;
  format.mFramesPerPacket = 1;
  format.mChannelsPerFrame = channels;
  format.mBitsPerChannel = 32;
  for (auto scope : {kAudioUnitScope_Input, kAudioUnitScope_Output})
    ok(AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, scope, 0, &format, sizeof(format)),
       "StreamFormat");
}

// The parameter called "Tag Channels", if the plugin has one.
static bool findTagSwitch(AudioUnit unit, AudioUnitParameterID &id)
{
  UInt32 size = 0;
  Boolean writable = false;
  if (AudioUnitGetPropertyInfo(unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, &size,
                               &writable) != noErr)
    return false;
  std::vector<AudioUnitParameterID> ids(size / sizeof(AudioUnitParameterID));
  ok(AudioUnitGetProperty(unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, ids.data(),
                          &size),
     "ParameterList");
  for (auto candidate : ids)
  {
    AudioUnitParameterInfo info{};
    UInt32 infoSize = sizeof(info);
    if (AudioUnitGetProperty(unit, kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, candidate,
                             &info, &infoSize) != noErr)
      continue;
    bool match = false;
    if (info.cfNameString)
    {
      match = CFStringCompare(info.cfNameString, CFSTR("Tag Channels"), 0) == kCFCompareEqualTo;
      if (info.flags & kAudioUnitParameterFlag_CFNameRelease) CFRelease(info.cfNameString);
    }
    if (match)
    {
      id = candidate;
      return true;
    }
  }
  return false;
}

// Renders a few blocks and returns, per AU output channel, the plugin channel it was
// (from the tag), checking on the way that each channel kept its own input.
static std::vector<int> pluginChannels(AudioUnit unit, UInt32 channels)
{
  std::vector<std::vector<float>> data(channels, std::vector<float>(kBlockFrames));
  std::vector<char> storage(sizeof(AudioBufferList) + channels * sizeof(AudioBuffer));
  auto *buffers = reinterpret_cast<AudioBufferList *>(storage.data());
  AudioTimeStamp timeStamp{};
  timeStamp.mFlags = kAudioTimeStampSampleTimeValid;
  // the switch is a parameter event: give it a block to arrive in
  for (int block = 0; block < 3; ++block)
  {
    buffers->mNumberBuffers = channels;
    for (UInt32 c = 0; c < channels; ++c)
    {
      std::fill(data[c].begin(), data[c].end(), -1.0f);
      buffers->mBuffers[c] = {1, kBlockFrames * sizeof(float), data[c].data()};
    }
    AudioUnitRenderActionFlags flags = 0;
    ok(AudioUnitRender(unit, &flags, &timeStamp, 0, kBlockFrames, buffers), "AudioUnitRender");
    timeStamp.mSampleTime += kBlockFrames;
  }
  std::vector<int> result(channels);
  for (UInt32 c = 0; c < channels; ++c)
  {
    // the host may have been handed the plugin's own buffers back
    const float *out = static_cast<const float *>(buffers->mBuffers[c].mData);
    const float value = out[kBlockFrames - 1];
    const float hundreds = 100.0f * float(c + 1);
    const float tag = value - hundreds;
    require(tag >= 0.5f && tag < float(channels) + 0.5f, "AU channel " + std::to_string(c) +
                                                             " came back as " + std::to_string(value) +
                                                             ": not its own input plus a channel tag");
    result[c] = int(std::lround(tag)) - 1;
  }
  return result;
}

static std::string list(const std::vector<int> &values)
{
  std::string text;
  for (auto v : values) text += (text.empty() ? "" : " ") + std::to_string(v);
  return text;
}

struct Case
{
  const char *name;
  AudioChannelLayoutTag tag;  // 0: leave the layout unset, the wrapper's default applies
  AudioChannelLayoutTag expectedTag;
  std::vector<int> pluginChannelOfAuChannel;
};

int main(int argc, char **argv)
{
  if (argc != 2)
  {
    std::fprintf(stderr, "usage: au-channel-layouts /path/to/plugin.component\n");
    return 2;
  }
  AudioUnit unit = nullptr;
  try
  {
    unit = load(argv[1]);

    // Every plugin with audio: a tag list on the output, and a writable layout that
    // matches the current width.
    // [Freqlab Nova] A MIDI effect (aumi) has only the wrapper's placeholder silent
    // output, with no CLAP port behind it and so no layout to report.
    {
      UInt32 size = 0;
      Boolean writable = false;
      if (AudioUnitGetPropertyInfo(unit, kAudioUnitProperty_SupportedChannelLayoutTags,
                                   kAudioUnitScope_Output, 0, &size, &writable) == kAudioUnitErr_InvalidProperty)
      {
        AudioComponentDescription description{};
        AudioComponentGetDescription(AudioComponentInstanceGetComponent(unit), &description);
        if (description.componentType == kAudioUnitType_MIDIProcessor)
          throw NotApplicable("MIDI effect without audio ports; channel layouts not tested");
      }
    }
    const auto outputTags = supportedTags(unit, kAudioUnitScope_Output);
    require(!outputTags.empty(), "Output reports no channel layout tags");
    UInt32 outChannels = 0;
    {
      AudioStreamBasicDescription format{};
      UInt32 size = sizeof(format);
      ok(AudioUnitGetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &format,
                              &size),
         "StreamFormat");
      outChannels = format.mChannelsPerFrame;
    }
    const auto defaultTag = currentTag(unit, kAudioUnitScope_Output);
    require(AudioChannelLayoutTag_GetNumberOfChannels(defaultTag) == outChannels,
            "Default output layout does not match the output width");
    require(has(outputTags, defaultTag), "Default output layout is not among the supported tags");
    std::printf("PASS: output reports %zu layout tags and a writable default (0x%X)\n",
                outputTags.size(), unsigned(defaultTag));

    UInt32 inputs = 0;
    UInt32 countSize = sizeof(inputs);
    ok(AudioUnitGetProperty(unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Input, 0, &inputs,
                            &countSize),
       "ElementCount");
    if (inputs == 0) throw NotApplicable("instrument without an audio input; channel order not tested");
    const auto inputTags = supportedTags(unit, kAudioUnitScope_Input);
    if (!has(inputTags, kAudioChannelLayoutTag_MPEG_7_1_C) ||
        !has(outputTags, kAudioChannelLayoutTag_MPEG_7_1_C))
      throw NotApplicable("plugin offers no 7.1 layout; channel order not tested");
    AudioUnitParameterID tagSwitch = 0;
    if (!findTagSwitch(unit, tagSwitch))
      throw NotApplicable("plugin has no \"Tag Channels\" switch; channel order not tested");
    ok(AudioUnitSetParameter(unit, tagSwitch, kAudioUnitScope_Global, 0, 1.0f, 0), "SetParameter");

    AURenderCallbackStruct callback{input, nullptr};
    ok(AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0,
                            &callback, sizeof(callback)),
       "SetRenderCallback");

    // AU channel k is plugin channel [k]. CLAP 7.1 is FL FR FC LFE BL BR SL SR, 7.1.4 adds
    // TFL TFR TBL TBR.
    const std::vector<int> au71 = {0, 1, 2, 3, 6, 7, 4, 5};
    std::vector<Case> cases = {
        {"stereo", kAudioChannelLayoutTag_Stereo, kAudioChannelLayoutTag_Stereo, {0, 1}},
        {"5.1 (MPEG_5_1_A, same order)",
         kAudioChannelLayoutTag_MPEG_5_1_A,
         kAudioChannelLayoutTag_MPEG_5_1_A,
         {0, 1, 2, 3, 4, 5}},
        {"5.1 (MPEG_5_1_B, L R Ls Rs C LFE)",
         kAudioChannelLayoutTag_MPEG_5_1_B,
         kAudioChannelLayoutTag_MPEG_5_1_B,
         {0, 1, 4, 5, 2, 3}},
        {"7.1 with no layout set (default MPEG_7_1_C)", 0, kAudioChannelLayoutTag_MPEG_7_1_C, au71},
        {"7.1 (MPEG_7_1_C, side before rear)", kAudioChannelLayoutTag_MPEG_7_1_C,
         kAudioChannelLayoutTag_MPEG_7_1_C, au71},
        {"7.1 (WAVE_7_1, CLAP's own order)",
         kAudioChannelLayoutTag_WAVE_7_1,
         kAudioChannelLayoutTag_WAVE_7_1,
         {0, 1, 2, 3, 4, 5, 6, 7}},
        {"7.1 (Logic_7_1_B, L R Ls Rs Rls Rrs C LFE)",
         kAudioChannelLayoutTag_Logic_7_1_B,
         kAudioChannelLayoutTag_Logic_7_1_B,
         {0, 1, 6, 7, 4, 5, 2, 3}},
        {"7.1.4 (Atmos_7_1_4)",
         kAudioChannelLayoutTag_Atmos_7_1_4,
         kAudioChannelLayoutTag_Atmos_7_1_4,
         {0, 1, 2, 3, 6, 7, 4, 5, 8, 9, 10, 11}},
        {"7.1.4 (Logic_Atmos_7_1_4_B, L R Rls Rrs Ls Rs C LFE ...)",
         kAudioChannelLayoutTag_Logic_Atmos_7_1_4_B,
         kAudioChannelLayoutTag_Logic_Atmos_7_1_4_B,
         {0, 1, 4, 5, 6, 7, 2, 3, 8, 9, 10, 11}},
        // [Freqlab Nova] LCRS, 6.0 and 6.1: CLAP's centre surround is BC.
        {"LCRS (MPEG_4_0_A, same order)",
         kAudioChannelLayoutTag_MPEG_4_0_A,
         kAudioChannelLayoutTag_MPEG_4_0_A,
         {0, 1, 2, 3}},
        {"LCRS (MPEG_4_0_B, C L R Cs)",
         kAudioChannelLayoutTag_MPEG_4_0_B,
         kAudioChannelLayoutTag_MPEG_4_0_B,
         {2, 0, 1, 3}},
        {"6.0 (AudioUnit_6_0, L R Ls Rs C Cs)",
         kAudioChannelLayoutTag_AudioUnit_6_0,
         kAudioChannelLayoutTag_AudioUnit_6_0,
         {0, 1, 3, 4, 2, 5}},
        {"6.1 (MPEG_6_1_A, same order)",
         kAudioChannelLayoutTag_MPEG_6_1_A,
         kAudioChannelLayoutTag_MPEG_6_1_A,
         {0, 1, 2, 3, 4, 5, 6}},
    };

    int skipped = 0;
    for (const auto &test : cases)
    {
      const auto channels = UInt32(test.pluginChannelOfAuChannel.size());
      if (test.tag && (!has(inputTags, test.tag) || !has(outputTags, test.tag)))
      {
        std::printf("SKIP: %s not offered\n", test.name);
        ++skipped;
        continue;
      }
      AudioUnitUninitialize(unit);
      // A layout from an earlier case is dropped with the width it was set for; going
      // through another width first drops one of the same width too.
      setChannels(unit, channels == 2 ? 6 : 2);
      setChannels(unit, channels);
      for (auto scope : {kAudioUnitScope_Input, kAudioUnitScope_Output})
      {
        if (test.tag) ok(setTag(unit, scope, test.tag), "set AudioChannelLayout");
        require(currentTag(unit, scope) == test.expectedTag,
                std::string(test.name) + ": the AU reports another layout");
      }
      ok(AudioUnitInitialize(unit), "AudioUnitInitialize");
      const auto got = pluginChannels(unit, channels);
      require(got == test.pluginChannelOfAuChannel,
              std::string(test.name) + ": AU channels reached plugin " + "channels " + list(got) +
                  ", expected " + list(test.pluginChannelOfAuChannel));
      std::printf("PASS: %s: AU channels are plugin channels %s\n", test.name, list(got).c_str());
    }

    // While initialized: another spelling of the live layout reorders at once, a layout
    // the plugin would have to be reconfigured for is refused.
    AudioUnitUninitialize(unit);
    setChannels(unit, 2);
    setChannels(unit, 8);
    ok(AudioUnitInitialize(unit), "AudioUnitInitialize");
    require(pluginChannels(unit, 8) == au71, "7.1 default order before the live change");
    for (auto scope : {kAudioUnitScope_Input, kAudioUnitScope_Output})
      ok(setTag(unit, scope, kAudioChannelLayoutTag_WAVE_7_1), "set WAVE_7_1 while initialized");
    require(pluginChannels(unit, 8) == std::vector<int>({0, 1, 2, 3, 4, 5, 6, 7}),
            "a layout set while initialized did not change the order");
    require(setTag(unit, kAudioUnitScope_Output, kAudioChannelLayoutTag_Atmos_5_1_2) != noErr,
            "a layout the plugin does not have was accepted");
    std::printf("PASS: a tag set while initialized reorders at once; an unsupported one is refused\n");

    if (skipped > 0) std::printf("SKIP: %d layout cases not offered by this plugin\n", skipped);
    AudioUnitUninitialize(unit);
    AudioComponentInstanceDispose(unit);
    return 0;
  }
  catch (const NotApplicable &skip)
  {
    std::printf("SKIP: %s\n", skip.what());
    if (unit) AudioComponentInstanceDispose(unit);
    return 0;
  }
  catch (const std::exception &error)
  {
    std::fprintf(stderr, "FAIL: %s\n", error.what());
    if (unit) AudioComponentInstanceDispose(unit);
    return 1;
  }
}
