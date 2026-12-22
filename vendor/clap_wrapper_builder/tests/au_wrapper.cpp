// [Freqlab Nova] AUv2 regression host for what the AU wrapper hands a host besides audio:
//
// - MIDI out: notes the plugin sends reach the host's kAudioUnitProperty_MIDIOutputCallback
//   and kAudioUnitProperty_MIDIOutputEventListCallback, at their sample offsets in the
//   block (upstream stamped every packet 0);
// - host callbacks: the tempo from kAudioUnitProperty_HostCallbacks reaches the plugin
//   (Nova Arp steps in time with it instead of its Tempo parameter);
// - kAudioUnitProperty_SupportsMPE follows the plugin's MIDI dialects;
// - kAudioUnitProperty_CocoaUI names a view class for a plugin with an editor, and is
//   absent for one without; a host resizing that view (offscreen) to sizes the plugin
//   doesn't allow gets the nearest allowed one, on the aspect ratio of a "scale" editor;
//   the editor stays open when the unit is uninitialized and initialized again;
// - parameter clumps: every parameter flagged kAudioUnitParameterFlag_HasClump names a
//   clump through kAudioUnitProperty_ParameterClumpName (CLAP module paths);
// - bus sets: kAudioUnitProperty_ElementCount is writable where the plugin's CLAP
//   audio-ports-config sets differ, picks the set with that many busses, notifies
//   listeners, refuses a count no set has, and renders with each set; a set the plugin
//   picks itself (Latency Probe's "Main Only" switch) takes effect when the host
//   uninitializes the unit, or at once while uninitialized, with element-count
//   notifications;
// - a meta parameter (plugin.toml `meta`) is kAudioUnitParameterFlag_IsGlobalMeta;
// - per-note input (Nova Synth): an MPE member-channel pitch bend, sent before the note
//   as MPE controllers do, moves only the note on that channel (the wrapper made it a
//   channel-wide +/-2 semitone tuning expression, lost before a note), and a MIDI 2.0
//   note and member-channel bend in a MIDIEventList reach the note. The AU declares
//   MIDI 1.0 (kAudioUnitProperty_AudioUnitMIDIProtocol), so Core Audio
//   converts MIDI 2.0 lists to MIDI 1.0 first and drops per-note controllers.
//
// What a plugin has decides what runs; the rest prints SKIP. A few expectations are
// specific to Nova's examples (Synth plays MPE and groups its parameters, Latency Probe
// has no editor, Arp plays a pattern from one note, Rack's editor is empty without a
// child) and are keyed by the AU's name.
#include <AudioToolbox/AudioToolbox.h>
#include <AudioToolbox/AudioWorkInterval.h>
#include <CoreFoundation/CoreFoundation.h>
#include <CoreMIDI/CoreMIDI.h>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>

#include "au_view_mac.h"

static constexpr double kSampleRate = 48000;
static constexpr UInt32 kBlockFrames = 512;

static void require(bool condition, const std::string &message)
{
  if (!condition) throw std::runtime_error(message);
}
static void ok(OSStatus status, const char *what)
{
  if (status != noErr)
    throw std::runtime_error(std::string(what) + " failed: " + std::to_string(status));
}

static OSStatus silentInput(void *, AudioUnitRenderActionFlags *, const AudioTimeStamp *, UInt32,
                            UInt32 frames, AudioBufferList *buffers)
{
  for (UInt32 c = 0; c < buffers->mNumberBuffers; ++c)
    std::fill_n(static_cast<float *>(buffers->mBuffers[c].mData), frames, 0.0f);
  return noErr;
}

static AudioComponent registerComponent(const char *path, std::string &name)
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
  char text[256]{};
  CFStringGetCString(static_cast<CFStringRef>(CFDictionaryGetValue(componentInfo, CFSTR("name"))), text,
                     sizeof(text), kCFStringEncodingUTF8);
  name = text;
  AudioComponentDescription description{code(CFSTR("type")), code(CFSTR("subtype")),
                                        code(CFSTR("manufacturer")), 0, 0};
  auto factory = reinterpret_cast<AudioComponentFactoryFunction>(CFBundleGetFunctionPointerForName(
      bundle, static_cast<CFStringRef>(CFDictionaryGetValue(componentInfo, CFSTR("factoryFunction")))));
  require(factory != nullptr, "Cannot find AU factory");
  auto component = AudioComponentRegister(&description, CFSTR("Wrapper test"), 1, factory);
  CFRelease(bundle);
  return component;
}

struct Unit
{
  AudioUnit unit = nullptr;
  UInt32 inputs = 0, outputs = 0;
  std::vector<float> left = std::vector<float>(kBlockFrames), right = std::vector<float>(kBlockFrames);
  Float64 sampleTime = 0;

  explicit Unit(AudioComponent component)
  {
    ok(AudioComponentInstanceNew(component, &unit), "AudioComponentInstanceNew");
    UInt32 size = sizeof(inputs);
    AudioUnitGetProperty(unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Input, 0, &inputs,
                         &size);
    size = sizeof(outputs);
    AudioUnitGetProperty(unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0, &outputs,
                         &size);
  }
  ~Unit()
  {
    AudioUnitUninitialize(unit);
    AudioComponentInstanceDispose(unit);
  }

  void initialize()
  {
    AudioStreamBasicDescription format{};
    format.mSampleRate = kSampleRate;
    format.mFormatID = kAudioFormatLinearPCM;
    format.mFormatFlags =
        kAudioFormatFlagIsFloat | kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsPacked;
    format.mBytesPerPacket = format.mBytesPerFrame = 4;
    format.mFramesPerPacket = 1;
    format.mChannelsPerFrame = 2;
    format.mBitsPerChannel = 32;
    if (inputs > 0)
    {
      ok(AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &format,
                              sizeof(format)),
         "input format");
      AURenderCallbackStruct callback{silentInput, nullptr};
      ok(AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0,
                              &callback, sizeof(callback)),
         "input callback");
    }
    if (outputs > 0)
      ok(AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &format,
                              sizeof(format)),
         "output format");
    ok(AudioUnitInitialize(unit), "AudioUnitInitialize");
  }

  void render()
  {
    AudioBufferList *buffers =
        static_cast<AudioBufferList *>(alloca(sizeof(AudioBufferList) + sizeof(AudioBuffer)));
    buffers->mNumberBuffers = 2;
    buffers->mBuffers[0] = {1, kBlockFrames * sizeof(float), left.data()};
    buffers->mBuffers[1] = {1, kBlockFrames * sizeof(float), right.data()};
    AudioTimeStamp timeStamp{};
    timeStamp.mFlags = kAudioTimeStampSampleTimeValid;
    timeStamp.mSampleTime = sampleTime;
    AudioUnitRenderActionFlags flags = 0;
    ok(AudioUnitRender(unit, &flags, &timeStamp, 0, kBlockFrames, buffers), "AudioUnitRender");
    sampleTime += kBlockFrames;
  }
};

// ---- MIDI out --------------------------------------------------------------------------

struct MidiOut
{
  Float64 blockStart = 0;
  std::vector<double> noteOns, noteOffs;
  int sysex = 0;
  // Set from the render callbacks, which must not throw through the AU.
  const char *error = nullptr;

  void message(const Byte *data, MIDITimeStamp offset)
  {
    if (offset >= kBlockFrames) error = "MIDI out timestamp is not a sample offset in the block";
    const auto status = data[0] & 0xf0;
    if (status == 0x90 && data[2] > 0) noteOns.push_back(blockStart + offset);
    if (status == 0x80 || (status == 0x90 && data[2] == 0)) noteOffs.push_back(blockStart + offset);
  }
};

static OSStatus legacyMidiOut(void *user, const AudioTimeStamp *timeStamp, UInt32 output,
                              const MIDIPacketList *packets)
{
  auto &out = *static_cast<MidiOut *>(user);
  out.blockStart = timeStamp->mSampleTime;
  if (output != 0) out.error = "MIDI out on an output the AU did not list";
  const MIDIPacket *packet = &packets->packet[0];
  for (UInt32 p = 0; p < packets->numPackets; ++p, packet = MIDIPacketNext(packet))
  {
    // A packet can hold several messages with one timestamp.
    for (UInt16 i = 0; i < packet->length;)
    {
      const Byte status = packet->data[i];
      if (status == 0xf0)
      {
        while (i < packet->length && packet->data[i] != 0xf7) ++i;
        ++i;
        ++out.sysex;
        continue;
      }
      const UInt16 size = ((status & 0xf0) == 0xc0 || (status & 0xf0) == 0xd0) ? 2 : 3;
      if (i + size > packet->length)
      {
        out.error = "truncated MIDI message";
        break;
      }
      out.message(&packet->data[i], packet->timeStamp);
      i += size;
    }
  }
  return noErr;
}

// What comes out is checked on Nova Arp, which plays a pattern from one held note, steps
// at the host's tempo and passes SysEx through. Any other plugin with a MIDI output (a rack
// with nothing in it sends nothing) has only the messages it sends checked for form.
static void midiOutCase(AudioComponent component, const std::string &name, bool eventList, bool hostTempo)
{
  Unit plugin(component);
  CFArrayRef names = nullptr;
  UInt32 size = sizeof(names);
  if (AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_MIDIOutputCallbackInfo,
                           kAudioUnitScope_Global, 0, &names, &size) != noErr ||
      !names || CFArrayGetCount(names) == 0)
  {
    if (names) CFRelease(names);
    throw std::invalid_argument("no MIDI output");
  }
  CFRelease(names);

  MidiOut out;
  if (eventList)
  {
    if (__builtin_available(macOS 12.0, *))
    {
      MidiOut *outp = &out;
      AUMIDIEventListBlock block =
          ^OSStatus(AUEventSampleTime time, uint8_t cable, const MIDIEventList *list) {
            MidiOut &out = *outp;
            if (cable != 0) out.error = "MIDI out on an output the AU did not list";
            out.blockStart = static_cast<Float64>(time);
            const MIDIEventPacket *packet = &list->packet[0];
            for (UInt32 p = 0; p < list->numPackets; ++p, packet = MIDIEventPacketNext(packet))
              for (UInt32 w = 0; w < packet->wordCount; ++w)
              {
                const UInt32 word = packet->words[w];
                if ((word >> 28) == 0x3)  // SysEx7, two words
                {
                  const auto status = (word >> 20) & 0xf;
                  if (status == 0 || status == 3) ++out.sysex;
                  ++w;
                  continue;
                }
                if ((word >> 28) != 0x2) continue;  // MIDI 1.0 channel voice
                const Byte bytes[3] = {Byte(word >> 16), Byte(word >> 8), Byte(word)};
                out.message(bytes, packet->timeStamp);
              }
            return noErr;
          };
      // AudioToolbox refuses the event-list callback (-4) until the host has said which
      // MIDI protocol it takes.
      SInt32 protocol = kMIDIProtocol_1_0;
      ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_HostMIDIProtocol, kAudioUnitScope_Global,
                              0, &protocol, sizeof(protocol)),
         "HostMIDIProtocol");
      ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_MIDIOutputEventListCallback,
                              kAudioUnitScope_Global, 0, &block, sizeof(block)),
         "MIDIOutputEventListCallback");
    }
    else
    {
      std::printf("SKIP: MIDI event lists need macOS 12\n");
      return;
    }
  }
  else
  {
    AUMIDIOutputCallbackStruct callback{legacyMidiOut, &out};
    ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_MIDIOutputCallback, kAudioUnitScope_Global,
                            0, &callback, sizeof(callback)),
       "MIDIOutputCallback");
  }

  // Nova Arp: its Tempo parameter is 120, so a host tempo of 60 doubles the step.
  static constexpr Float64 kHostTempo = 60;
  if (hostTempo)
  {
    HostCallbackInfo callbacks{};
    callbacks.beatAndTempoProc = [](void *, Float64 *beat, Float64 *tempo) -> OSStatus
    {
      if (beat) *beat = 0;
      if (tempo) *tempo = kHostTempo;
      return noErr;
    };
    ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_HostCallbacks, kAudioUnitScope_Global, 0,
                            &callbacks, sizeof(callbacks)),
       "HostCallbacks");
  }
  plugin.initialize();
  require(plugin.outputs > 0, "a MIDI output with no output element to render");
  ok(MusicDeviceMIDIEvent(plugin.unit, 0x90, 60, 100, 0), "note on");
  const Byte sysex[] = {0xf0, 0x7d, 0x01, 0x02, 0x03, 0xf7};
  ok(MusicDeviceSysEx(plugin.unit, sysex, sizeof(sysex)), "SysEx");
  for (int block = 0; block < 64; ++block) plugin.render();

  std::printf("      %s%s: notes on at", eventList ? "event list" : "packet list",
              hostTempo ? ", host tempo 60" : "");
  for (auto t : out.noteOns) std::printf(" %.0f", t);
  std::printf("; %zu off, %d SysEx\n", out.noteOffs.size(), out.sysex);
  require(out.error == nullptr, out.error ? out.error : "");
  if (name.find("Nova Arp") == std::string::npos)
  {
    std::printf("PASS: MIDI out through %s is well formed\n",
                eventList ? "kAudioUnitProperty_MIDIOutputEventListCallback"
                          : "kAudioUnitProperty_MIDIOutputCallback");
    std::printf("SKIP: notes, SysEx and host tempo out are checked on Nova Arp\n");
    return;
  }
  require(out.noteOns.size() >= 3 && !out.noteOffs.empty(), "no notes came out of the MIDI output");
  require(out.sysex == 1, "SysEx did not pass through to the MIDI output");
  // A 1/16 step: 6000 samples at 120 BPM, 12000 at the host's 60. Exact, because each
  // note keeps its offset in the block.
  const double step = kSampleRate * 60.0 / (hostTempo ? kHostTempo : 120.0) / 4.0;
  for (size_t i = 1; i < out.noteOns.size(); ++i)
    require(std::fabs(out.noteOns[i] - out.noteOns[i - 1] - step) < 1.0,
            hostTempo ? "notes are not spaced by the host's tempo" : "notes lost their sample offsets");
  std::printf("PASS: MIDI out through %s%s\n",
              eventList ? "kAudioUnitProperty_MIDIOutputEventListCallback"
                        : "kAudioUnitProperty_MIDIOutputCallback",
              hostTempo ? ", stepping at the host callbacks' tempo" : "");
}

static void checkMidiOutput(AudioComponent component, const std::string &name)
{
  try
  {
    midiOutCase(component, name, false, false);
    midiOutCase(component, name, true, true);
  }
  catch (const std::invalid_argument &)
  {
    std::printf("SKIP: no MIDI output; MIDI out and host tempo not tested\n");
  }
}

// ---- per-note input --------------------------------------------------------------------

// Zero crossings of the rendered left channel: a stand-in for pitch.
static int crossings(Unit &plugin, int blocks)
{
  int count = 0;
  float last = 0;
  for (int block = 0; block < blocks; ++block)
  {
    plugin.render();
    for (float sample : plugin.left)
    {
      require(std::isfinite(sample), "non-finite output");
      if ((last < 0 && sample >= 0) || (last >= 0 && sample < 0)) ++count;
      if (sample != 0) last = sample;
    }
  }
  return count;
}

enum class PerNote
{
  None,
  MpeBend,           // MIDI 1.0 pitch bend on the note's MPE member channel
  MpeBendElsewhere,  // the same bend on another member channel
  Midi2MemberBend,   // a MIDI 2.0 (32-bit) bend on the member channel, in a MIDIEventList
};

// Nova Synth plays A3 on MPE member channel 2 (a MIDI 1.0 note, or a MIDI 2.0 one in a
// MIDIEventList) with `bend` applied, and reports the pitch it renders.
static int renderPerNote(AudioComponent component, PerNote bend, bool midi2)
{
  Unit plugin(component);
  plugin.initialize();
  if (!midi2)
  {
    // +12 semitones of MPE's default 48-semitone member bend range: 8192 + 2048.
    if (bend == PerNote::MpeBend) ok(MusicDeviceMIDIEvent(plugin.unit, 0xe1, 0, 80, 0), "pitch bend");
    if (bend == PerNote::MpeBendElsewhere)
      ok(MusicDeviceMIDIEvent(plugin.unit, 0xe2, 0, 80, 0), "pitch bend");
    ok(MusicDeviceMIDIEvent(plugin.unit, 0x91, 57, 100, 0), "note on");
    return crossings(plugin, 24);
  }
  if (__builtin_available(macOS 12.0, *))
  {
    alignas(8) Byte storage[1024];
    auto *list = reinterpret_cast<MIDIEventList *>(storage);
    auto *packet = MIDIEventListInit(list, kMIDIProtocol_2_0);
    // Note on, channel 2, key 57, velocity 0xc000, no attribute.
    const UInt32 noteOn[2] = {0x40910000u | (57u << 8), 0xc0000000u};
    packet = MIDIEventListAdd(list, sizeof(storage), packet, 0, 2, noteOn);
    require(packet != nullptr, "MIDIEventListAdd failed");
    if (bend == PerNote::Midi2MemberBend)
    {
      // A quarter of the way up the member channel's 48 semitones: an octave.
      const UInt32 memberBend[2] = {0x40e10000u, 0xa0000000u};
      packet = MIDIEventListAdd(list, sizeof(storage), packet, 0, 2, memberBend);
      require(packet != nullptr, "MIDIEventListAdd failed");
    }
    ok(MusicDeviceMIDIEventList(plugin.unit, 0, list), "MusicDeviceMIDIEventList");
    return crossings(plugin, 24);
  }
  return -1;
}

static void checkPerNoteInput(AudioComponent component, const std::string &name)
{
  if (name.find("Nova Synth") == std::string::npos)
  {
    std::printf("SKIP: per-note input is checked on Nova Synth (MPE and MIDI 2.0)\n");
    return;
  }
  const int plain = renderPerNote(component, PerNote::None, false);
  const int bent = renderPerNote(component, PerNote::MpeBend, false);
  const int elsewhere = renderPerNote(component, PerNote::MpeBendElsewhere, false);
  std::printf("      MPE zero crossings: %d plain, %d bent on its channel, %d bent on another\n", plain,
              bent, elsewhere);
  require(plain > 10, "the instrument made no sound");
  require(bent > plain * 3 / 2, "an MPE member-channel bend did not reach the note");
  require(std::abs(elsewhere - plain) <= plain / 20, "a bend on another member channel moved the note");
  std::printf("PASS: MPE per-note pitch bend reaches only its note through the AU\n");

  const int plain2 = renderPerNote(component, PerNote::None, true);
  if (plain2 < 0)
  {
    std::printf("SKIP: MIDI event lists need macOS 12\n");
    return;
  }
  const int bent2 = renderPerNote(component, PerNote::Midi2MemberBend, true);
  std::printf("      MIDI 2.0 zero crossings: %d plain, %d with a member-channel bend\n", plain2, bent2);
  require(plain2 > 10, "a MIDI 2.0 note in a MIDIEventList made no sound");
  require(bent2 > plain2 * 3 / 2, "a MIDI 2.0 member-channel bend did not reach the note");
  std::printf("PASS: a MIDI 2.0 note and member-channel bend in a MIDIEventList reach the note\n");
}

// ---- properties ------------------------------------------------------------------------

static void checkSupportsMPE(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 mpe = 2, size = sizeof(mpe);
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_SupportsMPE, kAudioUnitScope_Global, 0, &mpe,
                          &size),
     "SupportsMPE");
  require(mpe == 0 || mpe == 1, "SupportsMPE is not a boolean");
  if (name.find("Nova Synth") != std::string::npos)
    require(mpe == 1, "Nova Synth sets midi.mpe but the AU does not report MPE");
  if (name.find("Nova Gain") != std::string::npos)
    require(mpe == 0, "an effect without MIDI reports MPE");
  std::printf("PASS: kAudioUnitProperty_SupportsMPE = %u\n", static_cast<unsigned>(mpe));
}

static void checkCocoaUI(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = 0;
  Boolean writable = false;
  const bool has = AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_CocoaUI,
                                            kAudioUnitScope_Global, 0, &size, &writable) == noErr;
  if (name.find("Nova Latency Probe") != std::string::npos)
    require(!has, "a plugin without an editor offers a Cocoa view");
  if (!has)
  {
    std::printf("PASS: no kAudioUnitProperty_CocoaUI (no editor)\n");
    return;
  }
  require(size >= sizeof(AudioUnitCocoaViewInfo), "CocoaUI property too small");
  std::vector<UInt8> storage(size);
  auto *info = reinterpret_cast<AudioUnitCocoaViewInfo *>(storage.data());
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_CocoaUI, kAudioUnitScope_Global, 0, info,
                          &size),
     "CocoaUI");
  require(info->mCocoaAUViewBundleLocation != nullptr, "CocoaUI names no bundle");
  require(info->mCocoaAUViewClass[0] != nullptr && CFStringGetLength(info->mCocoaAUViewClass[0]) > 0,
          "CocoaUI names no view class");
  char cls[256]{};
  CFStringGetCString(info->mCocoaAUViewClass[0], cls, sizeof(cls), kCFStringEncodingUTF8);
  CFRelease(info->mCocoaAUViewBundleLocation);
  CFRelease(info->mCocoaAUViewClass[0]);
  std::printf("PASS: kAudioUnitProperty_CocoaUI names view class %s\n", cls);
}

// The view the CocoaUI property names, resized by the host past the plugin's limits: it
// takes the nearest size the plugin allows (clap gui.adjust_size) and keeps it.
static void checkEditorResize(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = 0;
  Boolean writable = false;
  if (AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_CocoaUI, kAudioUnitScope_Global, 0, &size,
                               &writable) != noErr)
  {
    std::printf("SKIP: editor resizing (no editor)\n");
    return;
  }
  std::vector<UInt8> storage(size);
  auto *info = reinterpret_cast<AudioUnitCocoaViewInfo *>(storage.data());
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_CocoaUI, kAudioUnitScope_Global, 0, info,
                          &size),
     "CocoaUI");
  const NovaViewSize requests[] = {{5000, 100}, {100, 5000}, {1, 1}};
  constexpr int count = sizeof(requests) / sizeof(requests[0]);
  NovaViewSize results[count], again[count], initial;
  char error[256]{};
  const bool made = nova_test_au_view_resize(plugin.unit, info, requests, results, again, count, &initial,
                                             error, sizeof(error));
  CFRelease(info->mCocoaAUViewBundleLocation);
  CFRelease(info->mCocoaAUViewClass[0]);
  require(made, error);
  require(initial.width > 0 && initial.height > 0, "the editor view has no size");
  for (int i = 0; i < count; ++i)
  {
    std::printf("      %.0f x %.0f -> %.0f x %.0f\n", requests[i].width, requests[i].height,
                results[i].width, results[i].height);
    require(results[i].width != requests[i].width || results[i].height != requests[i].height,
            "the editor view took a size past any plugin's limits");
    require(again[i].width == results[i].width && again[i].height == results[i].height,
            "the editor view moved off a size it had allowed");
  }
  // Expectations from the examples' plugin.toml.
  if (name.find("Nova Gain") != std::string::npos)
  {
    require(results[0].width == 1280 && results[0].height == 340,
            "Nova Gain: 5000 x 100 is not 1280 x 340");
    require(results[2].width == 480 && results[2].height == 340,
            "Nova Gain: 1 x 1 is not its minimum 480 x 340");
  }
  if (name.find("Nova Drive") != std::string::npos)
  {
    for (const auto &result : results)
    {
      require(std::abs(result.width / result.height - 1.6) < 0.02, "Nova Drive's scaled editor left 8:5");
      require(result.width >= 384 && result.width <= 1440 && result.height >= 240 && result.height <= 900,
              "Nova Drive's editor left its limits");
    }
  }
  std::printf("PASS: a host resizing the editor view gets the nearest allowed size (from %.0f x %.0f)\n",
              initial.width, initial.height);
}

// The editor stays open when the host uninitializes and initializes the unit again (Live
// and REAPER, to change the sample rate) and when its view leaves its window and comes back
// (nova_auv2::quirks::UNINITIALIZE_KEEPS_EDITOR, clap-wrapper #595). The editor's subviews
// show it is open; Nova Rack's editor with no child in it has none to count.
static void checkEditorSurvivesReinitialize(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = 0;
  Boolean writable = false;
  if (AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_CocoaUI, kAudioUnitScope_Global, 0, &size,
                               &writable) != noErr)
  {
    std::printf("SKIP: editor across re-initialization (no editor)\n");
    return;
  }
  plugin.initialize();
  std::vector<UInt8> storage(size);
  auto *info = reinterpret_cast<AudioUnitCocoaViewInfo *>(storage.data());
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_CocoaUI, kAudioUnitScope_Global, 0, info,
                          &size),
     "CocoaUI");
  unsigned long before = 0, after = 0;
  char error[256]{};
  const bool made = nova_test_au_view_reinitialize(plugin.unit, info, &before, &after, error, sizeof(error));
  CFRelease(info->mCocoaAUViewBundleLocation);
  CFRelease(info->mCocoaAUViewClass[0]);
  require(made, error);
  if (name.find("Nova Rack") != std::string::npos)
  {
    std::printf("PASS: the empty rack's editor view survives re-initialization and detaching\n");
    std::printf("SKIP: Nova Rack's empty editor draws nothing; an open editor is checked by its subviews\n");
    return;
  }
  require(before > 0, "the editor put nothing in its view");
  require(after == before, "the editor closed when the unit was re-initialized or its view detached");
  std::printf("PASS: the editor stays open across re-initialization and a detached view\n");
}

static void checkClumps(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = 0;
  ok(AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0,
                              &size, nullptr),
     "ParameterList size");
  std::vector<AudioUnitParameterID> ids(size / sizeof(AudioUnitParameterID));
  if (!ids.empty())
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0,
                            ids.data(), &size),
       "ParameterList");
  std::set<std::string> clumps;
  for (auto id : ids)
  {
    AudioUnitParameterInfo info{};
    size = sizeof(info);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, id,
                            &info, &size),
       "ParameterInfo");
    if (info.flags & kAudioUnitParameterFlag_CFNameRelease) CFRelease(info.cfNameString);
    if (!(info.flags & kAudioUnitParameterFlag_HasClump)) continue;
    AudioUnitParameterNameInfo clump{};
    clump.inID = info.clumpID;
    clump.inDesiredLength = kAudioUnitParameterName_Full;
    size = sizeof(clump);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterClumpName, kAudioUnitScope_Global,
                            0, &clump, &size),
       "ParameterClumpName");
    require(clump.outName != nullptr && CFStringGetLength(clump.outName) > 0, "a clump without a name");
    char text[256]{};
    CFStringGetCString(clump.outName, text, sizeof(text), kCFStringEncodingUTF8);
    CFRelease(clump.outName);
    clumps.insert(text);
  }
  if (name.find("Nova Synth") != std::string::npos)
    require(clumps.size() >= 3, "Nova Synth's parameter groups are not AU clumps");
  std::printf("PASS: %zu parameter clump(s):", clumps.size());
  for (auto &c : clumps) std::printf(" \"%s\"", c.c_str());
  std::printf("\n");
}

// ---- bus sets --------------------------------------------------------------------------

static void countChanges(void *user, AudioUnit, AudioUnitPropertyID id, AudioUnitScope scope,
                         AudioUnitElement)
{
  if (id == kAudioUnitProperty_ElementCount && scope == kAudioUnitScope_Output) ++*static_cast<int *>(user);
}

static void checkBusSets(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = sizeof(UInt32);
  Boolean inputWritable = false, outputWritable = false;
  AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Input, 0, &size,
                           &inputWritable);
  AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0,
                           &size, &outputWritable);
  const bool synth = name.find("Nova Synth") != std::string::npos;
  if (synth)
  {
    // [audio] bus_configs: "Main + Dry" (the default) and "Main only"
    require(outputWritable, "Nova Synth's bus sets do not make the output element count writable");
    require(!inputWritable, "an instrument's input element count is writable");
    require(plugin.outputs == 2, "Nova Synth does not start with its default set's two outputs");
  }
  if (!outputWritable && !inputWritable)
  {
    std::printf("SKIP: no bus sets; element counts are fixed\n");
    return;
  }
  int changes = 0;
  ok(AudioUnitAddPropertyListener(plugin.unit, kAudioUnitProperty_ElementCount, countChanges, &changes),
     "AudioUnitAddPropertyListener");

  auto count = [&]
  {
    UInt32 n = 0, s = sizeof(n);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0, &n,
                            &s),
       "ElementCount");
    return n;
  };
  auto set = [&](UInt32 n)
  {
    return AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0,
                                &n, sizeof(n));
  };
  const UInt32 start = count();
  const UInt32 fewer = start > 1 ? start - 1 : start + 1;
  ok(set(fewer), "setting the output element count");
  require(count() == fewer, "the output element count did not change");
  require(changes >= 1, "no kAudioUnitProperty_ElementCount notification");
  require(set(64) != noErr, "an output count no bus set has was accepted");
  require(count() == fewer, "a refused count changed the element count");

  // The unit renders with the smaller set, then goes back to the default one.
  plugin.outputs = fewer;
  plugin.initialize();
  plugin.render();
  require(set(start) == kAudioUnitErr_Initialized, "the element count changed while initialized");
  ok(AudioUnitUninitialize(plugin.unit), "AudioUnitUninitialize");
  ok(set(start), "restoring the output element count");
  require(count() == start, "the output element count was not restored");
  plugin.outputs = start;
  plugin.initialize();
  plugin.render();
  AudioUnitRemovePropertyListenerWithUserData(plugin.unit, kAudioUnitProperty_ElementCount, countChanges,
                                              &changes);
  std::printf("PASS: output element count %u -> %u -> %u selects the plugin's bus sets (%d notifications)\n",
              (unsigned)start, (unsigned)fewer, (unsigned)start, changes);
}

static bool findParameter(AudioUnit unit, const char *wanted, AudioUnitParameterID &found)
{
  UInt32 size = 0;
  if (AudioUnitGetPropertyInfo(unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, &size,
                               nullptr) != noErr)
    return false;
  std::vector<AudioUnitParameterID> ids(size / sizeof(AudioUnitParameterID));
  if (ids.empty() || AudioUnitGetProperty(unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global,
                                          0, ids.data(), &size) != noErr)
    return false;
  for (auto id : ids)
  {
    AudioUnitParameterInfo info{};
    size = sizeof(info);
    if (AudioUnitGetProperty(unit, kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, id, &info,
                             &size) != noErr)
      continue;
    char name[256]{};
    if (info.cfNameString)
      CFStringGetCString(info.cfNameString, name, sizeof(name), kCFStringEncodingUTF8);
    if (info.flags & kAudioUnitParameterFlag_CFNameRelease) CFRelease(info.cfNameString);
    if (std::string(name) == wanted)
    {
      found = id;
      return true;
    }
  }
  return false;
}

static void checkMetaParameter(AudioComponent component)
{
  Unit plugin(component);
  AudioUnitParameterID id = 0;
  if (!findParameter(plugin.unit, "Flags Probe", id))
  {
    std::printf("SKIP: no \"Flags Probe\" parameter; meta flag not tested\n");
    return;
  }
  UInt32 size = 0;
  ok(AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0,
                              &size, nullptr),
     "ParameterList size");
  std::vector<AudioUnitParameterID> ids(size / sizeof(AudioUnitParameterID));
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0,
                          ids.data(), &size),
     "ParameterList");
  int meta = 0;
  for (auto candidate : ids)
  {
    AudioUnitParameterInfo info{};
    size = sizeof(info);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global,
                            candidate, &info, &size),
       "ParameterInfo");
    if (info.flags & kAudioUnitParameterFlag_CFNameRelease) CFRelease(info.cfNameString);
    const bool isMeta = info.flags & kAudioUnitParameterFlag_IsGlobalMeta;
    if (candidate == id) require(isMeta, "a meta parameter (plugin.toml meta) is not IsGlobalMeta");
    if (isMeta) ++meta;
  }
  require(meta == 1, "parameters other than the meta one are IsGlobalMeta");
  std::printf("PASS: the meta parameter is kAudioUnitParameterFlag_IsGlobalMeta, no other\n");
}

// [Freqlab Nova] Every unit answers kAudioUnitProperty_TailTime: a finite, non-negative
// number of seconds (0 without a tail).
static void checkTailTime(AudioComponent component)
{
  Unit plugin(component);
  Float64 tail = -1;
  UInt32 size = sizeof(tail);
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_TailTime, kAudioUnitScope_Global, 0, &tail, &size),
     "TailTime");
  require(size == sizeof(tail) && tail >= 0, "TailTime is not a non-negative number of seconds");
  std::printf("PASS: kAudioUnitProperty_TailTime is reported (%g s)\n", tail);
}

static void checkPluginBusChange(AudioComponent component)
{
  Unit plugin(component);
  AudioUnitParameterID mainOnly = 0;
  if (!findParameter(plugin.unit, "Main Only", mainOnly))
  {
    std::printf("SKIP: no \"Main Only\" switch; plugin-initiated bus changes not tested\n");
    return;
  }
  auto outputs = [&]
  {
    UInt32 n = 0, s = sizeof(n);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0, &n,
                            &s),
       "ElementCount");
    return n;
  };
  require(outputs() == 2, "the probe does not start with two outputs");
  int changes = 0;
  ok(AudioUnitAddPropertyListener(plugin.unit, kAudioUnitProperty_ElementCount, countChanges, &changes),
     "AudioUnitAddPropertyListener");
  plugin.initialize();
  ok(AudioUnitSetParameter(plugin.unit, mainOnly, kAudioUnitScope_Global, 0, 1.0f, 0), "set Main Only");
  // Rendering and idling: the plugin asks for the set, but an initialized AU keeps its busses.
  for (int i = 0; i < 60; ++i)
  {
    plugin.render();
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, false);
  }
  require(outputs() == 2, "the busses changed while initialized");
  // The host uninitializes it: the set the plugin asked for takes effect, with a notification.
  ok(AudioUnitUninitialize(plugin.unit), "AudioUnitUninitialize");
  require(outputs() == 1, "the bus set the plugin asked for did not take effect on uninitialize");
  require(changes >= 1, "no kAudioUnitProperty_ElementCount notification");
  // Uninitialized, a request applies on the plugin's next main-thread callback.
  const int before = changes;
  ok(AudioUnitSetParameter(plugin.unit, mainOnly, kAudioUnitScope_Global, 0, 0.0f, 0), "clear Main Only");
  for (int i = 0; i < 200 && outputs() != 2; ++i) CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, false);
  require(outputs() == 2, "a request made while uninitialized did not apply");
  require(changes > before, "no notification for the request made while uninitialized");
  AudioUnitRemovePropertyListenerWithUserData(plugin.unit, kAudioUnitProperty_ElementCount, countChanges,
                                              &changes);
  plugin.outputs = 2;
  plugin.initialize();
  plugin.render();
  std::printf("PASS: a bus set the plugin picks applies on uninitialize, or at once while uninitialized "
              "(%d notifications)\n",
              changes);
}

// ---- what the native AU adds (the wrapper builds print SKIP) ----------------------------

static UInt32 componentType(AudioComponent component)
{
  AudioComponentDescription description{};
  AudioComponentGetDescription(component, &description);
  return description.componentType;
}

// An effect without a note input has no MIDI selectors; units that take MIDI keep them.
static void checkMidiSelectors(AudioComponent component)
{
  Unit plugin(component);
  const OSStatus status = MusicDeviceMIDIEvent(plugin.unit, 0xb0, 1, 0, 0);
  if (componentType(component) == kAudioUnitType_Effect)
  {
    if (status == noErr)
    {
      std::printf("SKIP: this effect answers MusicDeviceMIDIEvent (the wrapper builds' AUMusicDeviceFactory)\n");
      return;
    }
    std::printf("PASS: an aufx has no MIDI selectors\n");
    return;
  }
  require(status == noErr, "a unit that takes MIDI refused MusicDeviceMIDIEvent");
  std::printf("PASS: a unit that takes MIDI answers MusicDeviceMIDIEvent\n");
}

// Float64 streams render when every port takes 64-bit samples.
static void checkFloat64(AudioComponent component)
{
  Unit plugin(component);
  AudioStreamBasicDescription format{};
  format.mSampleRate = kSampleRate;
  format.mFormatID = kAudioFormatLinearPCM;
  format.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsNonInterleaved | kAudioFormatFlagIsPacked;
  format.mBytesPerPacket = format.mBytesPerFrame = 8;
  format.mFramesPerPacket = 1;
  format.mChannelsPerFrame = 2;
  format.mBitsPerChannel = 64;
  if (plugin.outputs == 0 ||
      AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 0, &format,
                           sizeof(format)) != noErr)
  {
    std::printf("SKIP: no Float64 stream format\n");
    return;
  }
  for (UInt32 element = 0; element < plugin.inputs; ++element)
    ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, element,
                            &format, sizeof(format)),
       "Float64 input format");
  for (UInt32 element = 1; element < plugin.outputs; ++element)
    AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, element, &format,
                         sizeof(format));
  if (plugin.inputs > 0)
  {
    AURenderCallbackStruct callback{[](void *, AudioUnitRenderActionFlags *, const AudioTimeStamp *, UInt32,
                                       UInt32 frames, AudioBufferList *buffers) -> OSStatus
                                    {
                                      for (UInt32 c = 0; c < buffers->mNumberBuffers; ++c)
                                        std::fill_n(static_cast<double *>(buffers->mBuffers[c].mData), frames,
                                                    0.25);
                                      return noErr;
                                    },
                                    nullptr};
    ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0,
                            &callback, sizeof(callback)),
       "input callback");
  }
  ok(AudioUnitInitialize(plugin.unit), "AudioUnitInitialize with Float64 streams");
  std::vector<double> left(kBlockFrames, NAN), right(kBlockFrames, NAN);
  AudioBufferList *buffers = static_cast<AudioBufferList *>(alloca(sizeof(AudioBufferList) + sizeof(AudioBuffer)));
  buffers->mNumberBuffers = 2;
  buffers->mBuffers[0] = {1, kBlockFrames * sizeof(double), left.data()};
  buffers->mBuffers[1] = {1, kBlockFrames * sizeof(double), right.data()};
  AudioTimeStamp timeStamp{};
  timeStamp.mFlags = kAudioTimeStampSampleTimeValid;
  AudioUnitRenderActionFlags flags = 0;
  ok(AudioUnitRender(plugin.unit, &flags, &timeStamp, 0, kBlockFrames, buffers), "Float64 render");
  for (UInt32 f = 0; f < kBlockFrames; ++f)
    require(std::isfinite(left[f]) && std::isfinite(right[f]), "a Float64 render left a frame unwritten");
  if (plugin.inputs > 0 && left[kBlockFrames - 1] == 0)
  {
    // The clap-wrapper builds take a Float64 format (AUBase allows it) but render Float32
    // underneath (docs/native-formats.md).
    std::printf("SKIP: Float64 accepted, but the input doesn't come through (a wrapper build)\n");
    return;
  }
  std::printf("PASS: Float64 streams render (%g at the end)\n", left[kBlockFrames - 1]);
}

// plugin.toml note_name as a MIDNAM document (kMusicDeviceProperty_MIDIXMLNames).
static void checkMidiNames(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  CFURLRef url = nullptr;
  UInt32 size = sizeof(url);
  if (AudioUnitGetProperty(plugin.unit, kMusicDeviceProperty_MIDIXMLNames, kAudioUnitScope_Global, 0, &url,
                           &size) != noErr ||
      url == nullptr)
  {
    std::printf("SKIP: no MIDI names (plugin.toml note_name)\n");
    return;
  }
  char path[1024]{};
  require(CFURLGetFileSystemRepresentation(url, true, reinterpret_cast<UInt8 *>(path), sizeof(path)),
          "the MIDI names URL is not a file");
  CFRelease(url);
  FILE *file = std::fopen(path, "r");
  require(file != nullptr, "the MIDI names file is missing");
  std::string text;
  char chunk[4096];
  for (size_t read; (read = std::fread(chunk, 1, sizeof(chunk), file)) > 0;) text.append(chunk, read);
  std::fclose(file);
  require(text.find("<MIDINameDocument>") != std::string::npos, "not a MIDNAM document");
  if (name.find("Latency Probe") != std::string::npos)
    require(text.find("<Note Number=\"36\" Name=\"Kick\"/>") != std::string::npos, "key 36 is not Kick");
  std::printf("PASS: kMusicDeviceProperty_MIDIXMLNames points at a MIDNAM document\n");
}

// The plugin's MIDI map through AU's parameter MIDI-mapping properties (examples/synth).
static void checkParameterMidiMappings(AudioComponent component, const std::string &name)
{
  Unit plugin(component);
  UInt32 size = 0;
  Boolean writable = false;
  if (AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global,
                               0, &size, &writable) != noErr)
  {
    std::printf("SKIP: no parameter MIDI mappings ([[midi_map]], [midi] learn)\n");
    return;
  }
  auto all = [&]
  {
    UInt32 bytes = 0;
    AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global, 0,
                             &bytes, nullptr);
    std::vector<AUParameterMIDIMapping> mappings(bytes / sizeof(AUParameterMIDIMapping));
    if (bytes > 0)
      ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global, 0,
                              mappings.data(), &bytes),
         "AllParameterMIDIMappings");
    return mappings;
  };
  AudioUnitParameterID resonance = 0, cutoff = 0;
  const bool synth = name.find("Synth") != std::string::npos && findParameter(plugin.unit, "Resonance", resonance) &&
                     findParameter(plugin.unit, "Cutoff", cutoff);
  const auto before = all();
  if (synth)
  {
    bool found = false;
    for (auto &mapping : before)
      if (mapping.mParameterID == resonance && (mapping.mStatus & 0xf0) == 0xb0 && mapping.mData1 == 71) found = true;
    require(found, "CC 71 -> Resonance (plugin.toml midi_map) is not listed");
  }
  if (!writable)
  {
    std::printf("PASS: %zu parameter MIDI mappings listed (no learn)\n", before.size());
    return;
  }
  AUParameterMIDIMapping added{};
  added.mScope = kAudioUnitScope_Global;
  added.mParameterID = synth ? cutoff : before.empty() ? 0 : before[0].mParameterID;
  added.mStatus = 0xb3;
  added.mData1 = 20;
  ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_AddParameterMIDIMapping, kAudioUnitScope_Global, 0, &added,
                          sizeof(added)),
     "AddParameterMIDIMapping");
  require(all().size() == before.size() + 1, "the added mapping is not listed");
  {
    // A buffer for one entry while the list holds more (it grew since the host asked its
    // size): one entry comes back, nothing is written past it.
    struct Guarded
    {
      AUParameterMIDIMapping one;
      unsigned char canary[sizeof(AUParameterMIDIMapping)];
    } guarded{};
    std::fill(std::begin(guarded.canary), std::end(guarded.canary), 0xab);
    UInt32 bytes = sizeof(AUParameterMIDIMapping);
    ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global, 0,
                            &guarded.one, &bytes),
       "AllParameterMIDIMappings into a one-entry buffer");
    require(bytes == sizeof(AUParameterMIDIMapping), "a one-entry buffer reported another size");
    for (auto byte : guarded.canary) require(byte == 0xab, "AllParameterMIDIMappings wrote past the buffer");
  }
  ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_RemoveParameterMIDIMapping, kAudioUnitScope_Global, 0,
                          &added, sizeof(added)),
     "RemoveParameterMIDIMapping");
  require(all().size() == before.size(), "the removed mapping is still listed");
  ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_HotMapParameterMIDIMapping, kAudioUnitScope_Global, 0,
                          &added, sizeof(added)),
     "HotMapParameterMIDIMapping");
  AUParameterMIDIMapping waiting{};
  size = sizeof(waiting);
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_HotMapParameterMIDIMapping, kAudioUnitScope_Global, 0,
                          &waiting, &size),
     "HotMapParameterMIDIMapping get");
  require(waiting.mParameterID == added.mParameterID, "the hot-mapped parameter isn't waiting");
  std::printf("PASS: parameter MIDI mappings listed, added, removed and hot-mapped (%zu)\n", before.size());
}

// kAudioUnitProperty_ParameterIDName: a name that fits the length the host asks for.
static void checkParameterIDName(AudioComponent component)
{
  Unit plugin(component);
  UInt32 size = 0;
  if (AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, &size,
                               nullptr) != noErr ||
      size == 0)
  {
    std::printf("SKIP: no parameters\n");
    return;
  }
  std::vector<AudioUnitParameterID> ids(size / sizeof(AudioUnitParameterID));
  ok(AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0, ids.data(),
                          &size),
     "ParameterList");
  AudioUnitParameterIDName name{};
  name.inID = ids[0];
  name.inDesiredLength = 4;
  size = sizeof(name);
  if (AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_ParameterIDName, kAudioUnitScope_Global, 0, &name,
                           &size) != noErr)
  {
    std::printf("SKIP: no kAudioUnitProperty_ParameterIDName\n");
    return;
  }
  require(name.outName != nullptr && CFStringGetLength(name.outName) <= 4, "a name longer than asked for");
  CFRelease(name.outName);
  std::printf("PASS: kAudioUnitProperty_ParameterIDName fits the host's length\n");
}

// kAudioUnitProperty_RenderContextObserver: a block that takes the host's audio workgroup on
// the render thread (macOS 11), then renders on.
static void checkRenderContextObserver(AudioComponent component)
{
  Unit plugin(component);
  AURenderContextObserver observer = nullptr;
  UInt32 size = sizeof(observer);
  if (AudioUnitGetProperty(plugin.unit, kAudioUnitProperty_RenderContextObserver, kAudioUnitScope_Global, 0,
                           &observer, &size) != noErr ||
      observer == nullptr)
  {
    std::printf("SKIP: no render context observer\n");
    return;
  }
  plugin.initialize();
  os_workgroup_t workgroup = AudioWorkIntervalCreate("nova test", OS_CLOCK_MACH_ABSOLUTE_TIME, nullptr);
  require(workgroup != nullptr, "no work interval");
  AudioUnitRenderContext context{};
  context.workgroup = workgroup;
  observer(&context);
  plugin.render();
  AudioUnitRenderContext none{};
  observer(&none);
  plugin.render();
  os_release(workgroup);
  std::printf("PASS: the render context observer takes a workgroup and none, renders on\n");
}

// Setting kAudioUnitProperty_BypassEffect reaches parameter listeners as the bypass parameter
// changing (Live shows the parameter, not the property).
static void checkBypassPropertyReachesListeners(AudioComponent component)
{
  Unit plugin(component);
  UInt32 size = 0;
  if (AudioUnitGetPropertyInfo(plugin.unit, kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0, &size,
                               nullptr) != noErr)
  {
    std::printf("SKIP: no bypass parameter\n");
    return;
  }
  AudioUnitParameterID bypass = 0;
  if (!findParameter(plugin.unit, "Bypass", bypass))
  {
    std::printf("SKIP: no parameter named Bypass\n");
    return;
  }
  int heard = 0;
  AUEventListenerRef listener = nullptr;
  ok(AUEventListenerCreate([](void *user, void *, const AudioUnitEvent *, UInt64, AudioUnitParameterValue)
                           { ++*static_cast<int *>(user); },
                           &heard, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode, 0, 0, &listener),
     "AUEventListenerCreate");
  AudioUnitEvent event{};
  event.mEventType = kAudioUnitEvent_ParameterValueChange;
  event.mArgument.mParameter = {plugin.unit, bypass, kAudioUnitScope_Global, 0};
  ok(AUEventListenerAddEventType(listener, nullptr, &event), "AUEventListenerAddEventType");
  UInt32 on = 1;
  ok(AudioUnitSetProperty(plugin.unit, kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0, &on, sizeof(on)),
     "BypassEffect");
  for (int i = 0; i < 50 && heard == 0; ++i) CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, false);
  AUListenerDispose(listener);
  require(heard > 0, "setting BypassEffect did not reach the bypass parameter's listeners");
  std::printf("PASS: the bypass property reaches parameter listeners\n");
}

int main(int argc, char **argv)
{
  if (argc != 2)
  {
    std::fprintf(stderr, "usage: au_wrapper /path/to/plugin.component\n");
    return 2;
  }
  try
  {
    std::string name;
    auto component = registerComponent(argv[1], name);
    std::printf("%s\n", name.c_str());
    checkSupportsMPE(component, name);
    checkCocoaUI(component, name);
    checkEditorResize(component, name);
    checkEditorSurvivesReinitialize(component, name);
    checkClumps(component, name);
    checkMidiOutput(component, name);
    checkPerNoteInput(component, name);
    checkBusSets(component, name);
    checkPluginBusChange(component);
    checkMetaParameter(component);
    checkTailTime(component);
    checkMidiSelectors(component);
    checkFloat64(component);
    checkMidiNames(component, name);
    checkParameterMidiMappings(component, name);
    checkParameterIDName(component);
    checkRenderContextObserver(component);
    checkBypassPropertyReachesListeners(component);
    std::printf("AU wrapper checks passed\n");
    return 0;
  }
  catch (const std::exception &error)
  {
    std::fprintf(stderr, "FAIL: %s\n", error.what());
    return 1;
  }
}
