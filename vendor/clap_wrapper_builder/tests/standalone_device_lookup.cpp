// [Freqlab Nova] The standalone finds the audio devices saved in its settings by their
// stable id (CoreAudio's device UID, the WASAPI endpoint id), then by the name an RtAudio
// build saved, then by the display name, and only among devices with channels in the
// direction asked for: a saved choice survives a reboot or a replug that renumbers the
// devices (RtAudio's numeric ids are never saved). See StandaloneSettings and
// StandaloneHost::resolveInputDevice.
#include <cstdio>
#include <vector>

#include "detail/standalone/standalone_audio.h"

using freeaudio::clap_wrapper::standalone::AudioDevice;
using freeaudio::clap_wrapper::standalone::findDevice;

static int failures = 0;

static void check(bool ok, const char *what)
{
  if (!ok)
  {
    std::fprintf(stderr, "FAIL: %s\n", what);
    ++failures;
  }
}

static AudioDevice device(const char *id, const char *name, const char *legacyName,
                          uint32_t inputs, uint32_t outputs)
{
  AudioDevice d;
  d.id = id;
  d.name = name;
  d.legacyName = legacyName;
  d.inputChannels = inputs;
  d.outputChannels = outputs;
  return d;
}

int main()
{
  // Enumerated in a new order after a replug; the ids are the platform's own.
  const std::vector<AudioDevice> devices{
      device("BuiltInSpeakerDevice", "MacBook Pro Speakers", "Apple Inc.: MacBook Pro Speakers", 0, 2),
      device("AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1", "Scarlett 2i2", "Focusrite: Scarlett 2i2",
             2, 2),
      device("BuiltInMicrophoneDevice", "MacBook Pro Microphone",
             "Apple Inc.: MacBook Pro Microphone", 1, 0),
      // A device whose display name is another device's id must not shadow it.
      device("other", "BuiltInSpeakerDevice", "", 0, 2),
  };

  const auto *byId = findDevice(devices, "AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1", true);
  check(byId && byId->name == "Scarlett 2i2", "a saved id finds its device");

  const auto *byLegacy = findDevice(devices, "Focusrite: Scarlett 2i2", false);
  check(byLegacy && byLegacy->id == "AppleUSBAudioEngine:Focusrite:Scarlett 2i2:1",
        "a name an RtAudio build saved finds the device");

  const auto *byName = findDevice(devices, "MacBook Pro Microphone", true);
  check(byName && byName->id == "BuiltInMicrophoneDevice", "a display name finds the device");

  const auto *idFirst = findDevice(devices, "BuiltInSpeakerDevice", false);
  check(idFirst && idFirst->name == "MacBook Pro Speakers", "an id wins over a display name");

  check(findDevice(devices, "BuiltInMicrophoneDevice", false) == nullptr,
        "a device without outputs is not an output");
  check(findDevice(devices, "MacBook Pro Speakers", true) == nullptr,
        "a device without inputs is not an input");
  check(findDevice(devices, "", false) == nullptr, "nothing saved finds nothing");
  check(findDevice(devices, "Unplugged Interface", false) == nullptr,
        "a device that is gone finds nothing (the standalone falls back to the default)");

  if (failures == 0) std::printf("standalone_device_lookup: ok\n");
  return failures == 0 ? 0 : 1;
}
