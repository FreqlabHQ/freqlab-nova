// [Freqlab Nova] VST3 regression host for the CLAP-as-VST3 wrapper and the native VST3
// backend (a processor with a controller class of its own, connected as hosts connect
// them). Loads a built bundle with the VST3 SDK's hosting classes and checks, by what the
// plugin has:
//
// - every plugin: the interfaces Nova added (IProcessContextRequirements asks for the
//   transport, IAutomationState keeps the host's state, IPrefetchableSupport answers when
//   the plugin has CLAP's render extension),
//   parameter short titles (NOVA_PLUGIN_PARAM_SHORT_NAMES), and IParameterFunctionName
//   when the plugin declares parameter roles (NOVA_PLUGIN_PARAM_ROLES);
// - a MIDI input: IMidiMapping maps controllers to hidden proxy parameters on the
//   channels the plugin asked for, and nothing elsewhere; in a note effect (examples/arp)
//   the controller values reach the plugin, every point of a block at its offset, and a
//   program change through the channel's program-change proxy switches the Arp's mode;
// - an instrument: a note expression (tuning) and a pitch bend through IMidiMapping
//   reach the plugin, heard as a change in the pitch it renders;
// - a MIDI output: notes and SysEx come out of the event output bus (examples/arp), every
//   note with a note ID (the wrapper gives one to notes the plugin sends without), and the
//   note expressions and poly pressure the plugin sends come out as VST3 note expression
//   values and poly pressure events (the Arp passes them through);
// - bus sets (CLAP audio-ports-config): every bus of the largest set is a VST3 bus, and
//   activateBus switches an extra output on and off in the plugin (examples/synth); a bus
//   set the plugin picks itself reaches the host as kIoChanged with the new busses, from
//   the next idle tick and not from inside setActive (Latency Probe's "Main Only" switch,
//   MainContext::request_bus_config);
// - a preset list (CLAP preset-load as a VST3 program list): a program change loads
//   the preset, and the plugin's rescan, mark_dirty and preset_loaded reach the host;
// - track info: IInfoListener hands the track name and colour to the plugin;
// - IRemapParamID: a parameter's vst3_old_ids map to it (Latency Probe);
// - the plugin's own MIDI map and MIDI learn (examples/synth), key names (Latency Probe), key
//   switches, and remote pages as the XML Cubase reads for its Quick Controls, in both builds;
// - an editor: IParameterFinder on its view finds a parameter under one of its controls once
//   the page has loaded (offscreen), and nothing outside the view or after it is removed; a
//   view attached before the host asked its size opens at the plugin's size, not its minimum;
// - a plugin with more than one audio bus in a direction: a host that hands process()
//   fewer busses than declared (only the main one, or none) doesn't crash it, and the main
//   output stays finite (examples/ducker's side-chain, examples/synth's Dry Out); a bus the
//   host switched off, handed over with null channels, leaves the plugin rendering, and so
//   does an input bus on another bus's output memory (a host rendering in one buffer).
//
// Checks a plugin has nothing for print SKIP. Any failure exits non-zero.
#include "public.sdk/source/vst/hosting/module.h"
#include "public.sdk/source/vst/hosting/hostclasses.h"
#include "public.sdk/source/vst/hosting/eventlist.h"
#include "public.sdk/source/vst/hosting/parameterchanges.h"
#include "public.sdk/source/vst/hosting/processdata.h"
#include "pluginterfaces/base/funknownimpl.h"
#include "pluginterfaces/vst/ivstaudioprocessor.h"
#include "pluginterfaces/vst/ivstautomationstate.h"
#include "pluginterfaces/vst/ivstchannelcontextinfo.h"
#include "pluginterfaces/vst/ivstcomponent.h"
#include "pluginterfaces/vst/ivstcontextmenu.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"
#include "pluginterfaces/vst/ivstmessage.h"
#include "pluginterfaces/vst/ivstevents.h"
#include "pluginterfaces/vst/ivstmidicontrollers.h"
#include "pluginterfaces/vst/ivstmidilearn.h"
#include "pluginterfaces/vst/ivstrepresentation.h"
#include "public.sdk/source/common/memorystream.h"
#include "pluginterfaces/vst/ivstnoteexpression.h"
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/vst/ivstparameterfunctionname.h"
#include "pluginterfaces/vst/ivstplugview.h"
#include "pluginterfaces/vst/ivstprefetchablesupport.h"
#include "pluginterfaces/vst/ivstremapparamid.h"
#include "pluginterfaces/vst/ivstunits.h"

#if defined(__APPLE__)
#include <CoreFoundation/CoreFoundation.h>
// test_view_mac.mm
extern "C" void *nova_test_open_window(int width, int height);
extern "C" void *nova_test_window_view(void *window);
extern "C" void nova_test_close_window(void *window);
#elif defined(_WIN32)
#include <windows.h>
#endif

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#if !defined(_WIN32)
#include <unistd.h>
#endif
#include <cstring>
#include <functional>
#include <memory>
#include <stdexcept>
#include <string>
#include <utility>
#include <thread>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

static constexpr int32 kBlock = 512;
static constexpr double kRate = 48000.0;

static void require(bool condition, const std::string &message)
{
  if (!condition) throw std::runtime_error(message);
}

static std::string utf8(const String128 text)
{
  std::string out;
  for (int i = 0; i < 128 && text[i]; ++i)
    out.push_back(text[i] < 0x80 ? static_cast<char>(text[i]) : '?');
  return out;
}

static size_t length16(const String128 text)
{
  size_t n = 0;
  while (n < 128 && text[n]) ++n;
  return n;
}

// Runs the main thread's loop for `seconds`, as a host's UI thread would, so the plugin's
// main-thread timer fires: the wrapper's onIdle, the native VST3's idle tick (a run loop
// timer on macOS, a thread timer the message loop fires on Windows).
static void pumpMainThread(double seconds)
{
#if defined(__APPLE__)
  CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, false);
#elif defined(_WIN32)
  const auto end = std::chrono::steady_clock::now() + std::chrono::duration<double>(seconds);
  do
  {
    MSG message;
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE))
    {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  } while (std::chrono::steady_clock::now() < end);
#else
  std::this_thread::sleep_for(std::chrono::duration<double>(seconds));
#endif
}

struct Handler : U::Implements<U::Directly<IComponentHandler, IComponentHandler2, IComponentHandler3>>
{
  int32 restartFlags = 0;
  // Set by a check around its setActive call: a restart from inside it is recorded.
  bool inSetActive = false;
  bool restartedInSetActive = false;
  int dirtyCalls = 0;
  std::vector<std::pair<ParamID, ParamValue>> edits;
  tresult PLUGIN_API beginEdit(ParamID) override
  {
    return kResultOk;
  }
  tresult PLUGIN_API performEdit(ParamID id, ParamValue value) override
  {
    edits.emplace_back(id, value);
    return kResultOk;
  }
  tresult PLUGIN_API endEdit(ParamID) override
  {
    return kResultOk;
  }
  tresult PLUGIN_API restartComponent(int32 flags) override
  {
    restartFlags |= flags;
    if (inSetActive) restartedInSetActive = true;
    return kResultOk;
  }
  tresult PLUGIN_API setDirty(TBool state) override
  {
    if (state) ++dirtyCalls;
    return kResultOk;
  }
  tresult PLUGIN_API requestOpenEditor(FIDString) override
  {
    return kResultFalse;
  }
  tresult PLUGIN_API startGroupEdit() override
  {
    return kResultOk;
  }
  tresult PLUGIN_API finishGroupEdit() override
  {
    return kResultOk;
  }
  IContextMenu *PLUGIN_API createContextMenu(IPlugView *, const ParamID *) override
  {
    return nullptr;
  }
};

struct Instance
{
  IPtr<IComponent> component;
  IPtr<IAudioProcessor> processor;
  IPtr<IEditController> controller;
  // Set when the controller is a class of its own (the native VST3 build), not the component.
  bool separateController = false;
  IPtr<Handler> handler = owned(new Handler());
  HostProcessData data;
  EventList inputEvents{256};
  EventList outputEvents{1024};
  ParameterChanges inputChanges{64};
  ProcessContext context{};
  bool active = false;
  // What process() fills the main input with each block.
  float inputLevel = 0.0f;

  Instance(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
  {
    component = factory.createInstance<IComponent>(cid);
    require(component && component->initialize(host) == kResultOk, "component initialization failed");
    processor = U::cast<IAudioProcessor>(component);
    require(processor != nullptr, "the component is not an audio processor");
    controller = U::cast<IEditController>(component);
    if (!controller)
    {
      // A processor with a controller of its own: create and connect it, as hosts do.
      TUID controllerId{};
      require(component->getControllerClassId(controllerId) == kResultTrue, "no controller class");
      controller = factory.createInstance<IEditController>(VST3::UID::fromTUID(controllerId));
      require(controller && controller->initialize(host) == kResultOk,
              "controller initialization failed");
      auto componentPoint = U::cast<IConnectionPoint>(component);
      auto controllerPoint = U::cast<IConnectionPoint>(controller);
      require(componentPoint && controllerPoint, "the component and controller can't connect");
      componentPoint->connect(controllerPoint);
      controllerPoint->connect(componentPoint);
      separateController = true;
    }
    require(controller->setComponentHandler(handler) == kResultOk, "handler setup failed");
  }

  ~Instance()
  {
    if (active)
    {
      processor->setProcessing(false);
      component->setActive(false);
    }
    data.unprepare();
    controller->setComponentHandler(nullptr);
    if (separateController)
    {
      auto componentPoint = U::cast<IConnectionPoint>(component);
      auto controllerPoint = U::cast<IConnectionPoint>(controller);
      componentPoint->disconnect(controllerPoint);
      controllerPoint->disconnect(componentPoint);
      controller->terminate();
    }
    component->terminate();
  }

  int32 busCount(MediaType type, BusDirection dir)
  {
    return component->getBusCount(type, dir);
  }

  // Every bus on, or with `extraAudioBusses` false only the main audio busses.
  void activate(bool extraAudioBusses = true)
  {
    for (auto type : {kAudio, kEvent})
      for (auto dir : {kInput, kOutput})
        for (int32 i = 0; i < busCount(type, dir); ++i)
          component->activateBus(type, dir, i, type == kEvent || i == 0 || extraAudioBusses);
    ProcessSetup setup{kRealtime, kSample32, kBlock, kRate};
    require(processor->setupProcessing(setup) == kResultOk, "setupProcessing failed");
    require(data.prepare(*component, kBlock, kSample32), "process buffers could not be prepared");
    require(component->setActive(true) == kResultOk, "activation failed");
    active = true;
    processor->setProcessing(true);
    context.sampleRate = kRate;
    context.tempo = 120.0;
    context.timeSigNumerator = 4;
    context.timeSigDenominator = 4;
    context.state = ProcessContext::kTempoValid | ProcessContext::kTimeSigValid |
                    ProcessContext::kProjectTimeMusicValid | ProcessContext::kContTimeValid;
  }

  // One block. Events and parameter changes queued before the call go in with it.
  void process()
  {
    data.numSamples = kBlock;
    data.inputEvents = &inputEvents;
    data.outputEvents = &outputEvents;
    data.inputParameterChanges = &inputChanges;
    data.outputParameterChanges = nullptr;
    data.processContext = &context;
    for (int32 b = 0; b < data.numInputs; ++b)
      for (int32 c = 0; c < data.inputs[b].numChannels; ++c)
        if (float *channel = data.inputs[b].channelBuffers32[c])
          std::fill_n(channel, kBlock, b == 0 ? inputLevel : 0.0f);
    outputEvents.clear();
    require(processor->process(data) == kResultOk, "process failed");
    inputEvents.clear();
    inputChanges.clearQueue();
    context.projectTimeMusic += kBlock / kRate * context.tempo / 60.0;
    context.projectTimeSamples += kBlock;
    context.continousTimeSamples += kBlock;
  }

  // Zero crossings on the first output channel over `blocks` blocks: a stand-in for pitch.
  int renderCrossings(int blocks)
  {
    int crossings = 0;
    float last = 0;
    for (int i = 0; i < blocks; ++i)
    {
      process();
      require(data.numOutputs > 0 && data.outputs[0].numChannels > 0, "no audio output");
      const float *out = data.outputs[0].channelBuffers32[0];
      for (int32 s = 0; s < kBlock; ++s)
      {
        require(std::isfinite(out[s]), "non-finite output");
        if ((last < 0 && out[s] >= 0) || (last >= 0 && out[s] < 0)) ++crossings;
        if (out[s] != 0) last = out[s];
      }
    }
    return crossings;
  }

  void noteOn(int16 pitch, int32 noteId, int32 offset = 0)
  {
    Event e{};
    e.type = Event::kNoteOnEvent;
    e.sampleOffset = offset;
    e.noteOn.pitch = pitch;
    e.noteOn.velocity = 0.8f;
    e.noteOn.noteId = noteId;
    inputEvents.addEvent(e);
  }

  void setParam(ParamID id, ParamValue value)
  {
    int32 index = 0;
    if (auto *queue = inputChanges.addParameterData(id, index)) queue->addPoint(0, value, index);
  }

  bool hasParam(ParamID id, ParameterInfo &info)
  {
    for (int32 i = 0; i < controller->getParameterCount(); ++i)
      if (controller->getParameterInfo(i, info) == kResultOk && info.id == id) return true;
    return false;
  }
};

using Check = std::function<void(VST3::Hosting::PluginFactory &, const VST3::UID &, FUnknown *)>;

// An offscreen parent for an editor, and a main-thread pump that lets its WebView load
// (the plain pumpMainThread only sleeps on Windows, where the editor needs messages).
struct OffscreenParent
{
  void *window = nullptr;
  void *handle = nullptr;
  FIDString type = nullptr;

  OffscreenParent(int width, int height)
  {
#if defined(__APPLE__)
    window = nova_test_open_window(width, height);
    handle = nova_test_window_view(window);
    type = kPlatformTypeNSView;
#elif defined(_WIN32)
    handle = CreateWindowExW(WS_EX_TOOLWINDOW, L"STATIC", L"vst3_wrapper", WS_POPUP, -30000, -30000,
                             width, height, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    type = kPlatformTypeHWND;
#endif
    require(handle != nullptr, "no offscreen parent window");
  }

  ~OffscreenParent()
  {
#if defined(__APPLE__)
    nova_test_close_window(window);
#elif defined(_WIN32)
    DestroyWindow(static_cast<HWND>(handle));
#endif
  }

  static void pump(double seconds)
  {
#if defined(_WIN32)
    const auto until = std::chrono::steady_clock::now() + std::chrono::duration<double>(seconds);
    while (std::chrono::steady_clock::now() < until)
    {
      MSG msg;
      while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE))
      {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(5));
    }
#else
    pumpMainThread(seconds);
#endif
  }
};

// ---- every plugin ---------------------------------------------------------------------

static void checkInterfaces(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);

  auto requirements = U::cast<IProcessContextRequirements>(plugin.processor);
  require(requirements != nullptr, "no IProcessContextRequirements");
  const uint32 flags = requirements->getProcessContextRequirements();
  for (auto need :
       {IProcessContextRequirements::kNeedTempo, IProcessContextRequirements::kNeedTransportState,
        IProcessContextRequirements::kNeedTimeSignature,
        IProcessContextRequirements::kNeedProjectTimeMusic,
        IProcessContextRequirements::kNeedBarPositionMusic,
        IProcessContextRequirements::kNeedCycleMusic})
    require(flags & need, "process context requirements leave out what CLAP's transport carries");

  auto automation = U::cast<IAutomationState>(plugin.controller);
  require(automation != nullptr, "no IAutomationState");
  require(automation->setAutomationState(IAutomationState::kReadWriteState) == kResultOk,
          "setAutomationState(read/write) failed");
  require(automation->setAutomationState(IAutomationState::kNoAutomation) == kResultOk,
          "setAutomationState(none) failed");
  require(automation->setAutomationState(1 << 5) != kResultOk,
          "an unknown automation state was accepted");

  std::printf("PASS: process context requirements 0x%x, automation state\n", flags);

  // clap-wrapper offers IPrefetchableSupport to a plugin with CLAP's render extension.
  auto prefetch = U::cast<IPrefetchableSupport>(plugin.component);
  if (!prefetch)
  {
    std::printf("SKIP: no IPrefetchableSupport (the plugin has no CLAP render extension)\n");
    return;
  }
  PrefetchableSupport support = kNumPrefetchableSupport;
  require(prefetch->getPrefetchableSupport(support) == kResultOk, "getPrefetchableSupport failed");
  require(support == kIsYetPrefetchable || support == kIsNeverPrefetchable,
          "getPrefetchableSupport gave no answer");
  std::printf("PASS: prefetchable %u\n", static_cast<unsigned>(support));
}

// IParameterFinder (NOVA_PLUGIN_PARAM_AT_POINT): the page reports where its controls are,
// and the view answers for a point at once. Scans the view until a point names one of the
// plugin's parameters. Nova Rack's editor is its child's, with no page of its own: with no
// child it opens empty and names no parameter.
static void checkParameterFinder(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                 FUnknown *host, const std::string &name)
{
  Instance plugin(factory, cid, host);
  IPtr<IPlugView> view = owned(plugin.controller->createView(ViewType::kEditor));
  if (!view)
  {
    std::printf("SKIP: no editor\n");
    return;
  }
  auto finder = U::cast<IParameterFinder>(view);
  require(finder != nullptr, "the editor's view has no IParameterFinder");
  ParamID found = 0;
  require(finder->findParameter(10, 10, found) != kResultTrue,
          "a parameter found before the editor opened");

  OffscreenParent parent(1200, 900);
  require(view->isPlatformTypeSupported(parent.type) == kResultTrue,
          "the editor's platform type is refused");
  require(view->attached(parent.handle, parent.type) == kResultOk, "attached failed");
  ViewRect size{};
  require(view->getSize(&size) == kResultOk && size.getWidth() > 0 && size.getHeight() > 0,
          "the editor has no size");

  const auto scan = [&](ParamID &id, int32 &atX, int32 &atY)
  {
    for (int32 y = 4; y < size.getHeight(); y += 8)
      for (int32 x = 4; x < size.getWidth(); x += 8)
        if (finder->findParameter(x, y, id) == kResultTrue)
        {
          atX = x;
          atY = y;
          return true;
        }
    return false;
  };
  int32 atX = 0, atY = 0;
  bool hit = false;
  if (name == "Nova Rack")
  {
    OffscreenParent::pump(0.2);
    require(!scan(found, atX, atY), "the empty rack's editor names a parameter");
    require(view->removed() == kResultOk, "removed failed");
    std::printf("PASS: the empty rack's editor opens and names no parameter\n");
    std::printf("SKIP: IParameterFinder hits are checked on editors with a page\n");
    return;
  }
  // The WebView loads the page, which then reports its controls.
  for (int i = 0; i < 300 && !(hit = scan(found, atX, atY)); ++i) OffscreenParent::pump(0.05);
  require(hit, "no point of the editor names a parameter (the page never reported its controls)");
  ParameterInfo info{};
  require(plugin.hasParam(found, info), "findParameter named a parameter the controller doesn't have");
  ParamID outside = 0;
  require(finder->findParameter(-5, -5, outside) != kResultTrue, "a parameter found outside the view");
  require(finder->findParameter(size.getWidth() + 50, size.getHeight() + 50, outside) != kResultTrue,
          "a parameter found past the view's size");
  std::printf("PASS: IParameterFinder at (%d, %d) -> %s\n", atX, atY, utf8(info.title).c_str());

  require(view->removed() == kResultOk, "removed failed");
  OffscreenParent::pump(0.2);
  ParamID after = 0;
  require(finder->findParameter(atX, atY, after) != kResultTrue,
          "a parameter found after the editor closed");
  std::printf("PASS: IParameterFinder finds nothing once the editor is removed\n");
}

// A host may attach the view before calling getSize. The editor then opens at the size it
// would have reported, as it does for a host that asks first.
static void checkEditorSizeOnAttach(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                    FUnknown *host)
{
  ViewRect asked{}, attachedFirst{};
  {
    Instance plugin(factory, cid, host);
    IPtr<IPlugView> view = owned(plugin.controller->createView(ViewType::kEditor));
    if (!view)
    {
      std::printf("SKIP: no editor\n");
      return;
    }
    require(view->getSize(&asked) == kResultOk, "getSize failed");
  }
  {
    Instance plugin(factory, cid, host);
    IPtr<IPlugView> view = owned(plugin.controller->createView(ViewType::kEditor));
    OffscreenParent parent(1200, 900);
    require(view->attached(parent.handle, parent.type) == kResultOk, "attached failed");
    OffscreenParent::pump(0.1);
    require(view->getSize(&attachedFirst) == kResultOk, "getSize failed");
    view->removed();
  }
  const auto text = [](const ViewRect &r)
  { return std::to_string(r.getWidth()) + " x " + std::to_string(r.getHeight()); };
  require(asked.getWidth() == attachedFirst.getWidth() && asked.getHeight() == attachedFirst.getHeight(),
          "a view attached before getSize opened at " + text(attachedFirst) + ", not " + text(asked));
  std::printf("PASS: a view attached before getSize opens at %s\n", text(asked).c_str());
}

static void checkShortTitles(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  int shortened = 0;
  for (int32 i = 0; i < plugin.controller->getParameterCount(); ++i)
  {
    ParameterInfo info{};
    require(plugin.controller->getParameterInfo(i, info) == kResultOk, "getParameterInfo failed");
    if (info.flags & ParameterInfo::kIsHidden) continue;
    require(length16(info.shortTitle) > 0, "empty short title for " + utf8(info.title));
    const size_t titleLength = length16(info.title);
    if (length16(info.shortTitle) == titleLength &&
        std::memcmp(info.shortTitle, info.title, titleLength * sizeof(TChar)) == 0)
      continue;
    // A short title differs from the title only when the plugin named it (the usual 8
    // characters at most).
    require(length16(info.shortTitle) <= 8,
            "short title longer than 8 characters: " + utf8(info.shortTitle));
    std::printf("      %s -> %s\n", utf8(info.title).c_str(), utf8(info.shortTitle).c_str());
    ++shortened;
  }
  std::printf("PASS: short titles (%d from the plugin's short names)\n", shortened);
}

static void checkFunctionNames(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                               FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto names = U::cast<IParameterFunctionName>(plugin.controller);
  if (!names)
  {
    std::printf("SKIP: no IParameterFunctionName (the plugin declares no parameter roles)\n");
    return;
  }
  int found = 0;
  for (auto function : {FunctionNameType::kDryWetMix, FunctionNameType::kCompGainReduction,
                        FunctionNameType::kLowLatencyMode, FunctionNameType::kRandomize})
  {
    ParamID id = kNoParamId;
    if (names->getParameterIDFromFunctionName(kRootUnitId, function, id) != kResultTrue) continue;
    ParameterInfo info{};
    require(plugin.hasParam(id, info), std::string("function name ") + function + " names no parameter");
    std::printf("      %s -> %s\n", function, utf8(info.title).c_str());
    ++found;
  }
  require(found > 0, "IParameterFunctionName is offered but names nothing");
  ParamID none = 0;
  require(
      names->getParameterIDFromFunctionName(kRootUnitId, "Nova:NoSuchFunction", none) != kResultTrue &&
          none == kNoParamId,
      "an unknown function name resolved");
  std::printf("PASS: IParameterFunctionName (%d)\n", found);
}

static void checkTrackInfo(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto listener = U::cast<ChannelContext::IInfoListener>(plugin.controller);
  if (!listener)
  {
    std::printf("SKIP: no IInfoListener (the plugin has no CLAP track-info)\n");
    return;
  }
  auto list = HostAttributeList::make();
  String128 name{};
  const char *text = "Lead Vocal";
  for (int i = 0; text[i]; ++i) name[i] = static_cast<TChar>(text[i]);
  list->setString(ChannelContext::kChannelNameKey, name);
  list->setInt(ChannelContext::kChannelColorKey, 0xff336699);
  require(listener->setChannelContextInfos(list) == kResultOk, "setChannelContextInfos failed");
  std::printf("PASS: IInfoListener hands the track to CLAP track-info\n");
}

// Buses: main ones start active; one the plugin marks default-inactive (Nova's
// `[[bus]] active = false`) is offered switched off. Nova Synth's "Dry Out" is one.
static void checkBusDefaults(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host,
                             const std::string &name)
{
  Instance plugin(factory, cid, host);
  int inactive = 0;
  for (auto dir : {kInput, kOutput})
    for (int32 i = 0; i < plugin.busCount(kAudio, dir); ++i)
    {
      BusInfo bus{};
      require(plugin.component->getBusInfo(kAudio, dir, i, bus) == kResultOk, "getBusInfo failed");
      const bool on = bus.flags & BusInfo::kDefaultActive;
      if (bus.busType == kMain && i == 0) require(on, "a main bus starts inactive");
      if (!on)
      {
        ++inactive;
        std::printf("      %s starts inactive\n", utf8(bus.name).c_str());
      }
    }
  if (name == "Nova Synth")
    require(inactive == 1, "Nova Synth's Dry Out (active = false) does not start inactive");
  std::printf("PASS: bus default-active flags (%d inactive)\n", inactive);
}

// ---- MIDI in ---------------------------------------------------------------------------

static void checkMidiMapping(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto mapping = U::cast<IMidiMapping>(plugin.controller);
  if (plugin.busCount(kEvent, kInput) == 0 || !mapping)
  {
    std::printf("SKIP: no MIDI input with IMidiMapping\n");
    return;
  }
  int channels = 0;
  for (int16 channel = 0; channel < 16; ++channel)
  {
    ParamID id = kNoParamId;
    if (mapping->getMidiControllerAssignment(0, channel, kCtrlModWheel, id) != kResultTrue)
    {
      require(channel > 0, "no controller mapping on channel 1");
      continue;
    }
    ++channels;
    ParameterInfo info{};
    require(plugin.hasParam(id, info), "a controller maps to a parameter the host cannot see");
    require(info.flags & ParameterInfo::kIsHidden, "controller proxy parameters must be hidden");
    require(!(info.flags & ParameterInfo::kCanAutomate),
            "controller proxy parameters must not automate");
    ParamID bend = kNoParamId;
    require(
        mapping->getMidiControllerAssignment(0, channel, kPitchBend, bend) == kResultTrue && bend != id,
        "no pitch bend mapping next to the mod wheel");
  }
  // Past the channels the wrapper made proxies for there is nothing: upstream answered
  // with parameter 0 there, or read past its table.
  for (int16 channel : {static_cast<int16>(channels), static_cast<int16>(-1), static_cast<int16>(16)})
  {
    ParamID id = 12345;
    require(mapping->getMidiControllerAssignment(0, channel, kCtrlModWheel, id) != kResultTrue,
            "a controller maps on a channel with no proxies");
  }
  ParamID id = 0;
  require(mapping->getMidiControllerAssignment(1, 0, kCtrlModWheel, id) != kResultTrue,
          "a controller maps on a bus that does not exist");
  require(mapping->getMidiControllerAssignment(0, 0, static_cast<CtrlNumber>(-1), id) != kResultTrue,
          "a negative controller number maps");
  std::printf("PASS: IMidiMapping on %d channel(s)\n", channels);
}

// A note effect that passes controllers through (examples/arp): controller values the host
// sends through IMidiMapping proxies reach the plugin, every point in the block at its own
// offset, and come back out as VST3 MIDI CC events. Values map as the VST3 SDK converts a
// discrete normalized value (0.5 is CC 64, 1.0 is 127).
static void checkControllerReachesPlugin(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                         FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto mapping = U::cast<IMidiMapping>(plugin.controller);
  if (!mapping || plugin.busCount(kEvent, kInput) == 0 || plugin.busCount(kEvent, kOutput) == 0 ||
      plugin.busCount(kAudio, kOutput) > 0)
  {
    std::printf("SKIP: not a note effect with IMidiMapping; controllers to the plugin not tested\n");
    return;
  }
  ParamID modWheel = kNoParamId;
  require(mapping->getMidiControllerAssignment(0, 0, kCtrlModWheel, modWheel) == kResultTrue,
          "no mod wheel mapping");
  plugin.activate();
  int32 index = 0;
  auto *queue = plugin.inputChanges.addParameterData(modWheel, index);
  require(queue != nullptr, "no parameter queue");
  queue->addPoint(10, 0.5, index);
  queue->addPoint(100, 1.0, index);
  plugin.process();
  std::vector<std::pair<int32, int>> seen;  // offset, value
  for (int32 i = 0; i < plugin.outputEvents.getEventCount(); ++i)
  {
    Event e{};
    require(plugin.outputEvents.getEvent(i, e) == kResultOk, "getEvent failed");
    if (e.type == Event::kLegacyMIDICCOutEvent && e.midiCCOut.controlNumber == kCtrlModWheel)
    {
      require(e.midiCCOut.channel == 0, "the controller came out on another channel");
      seen.emplace_back(e.sampleOffset, e.midiCCOut.value);
    }
  }
  for (auto &[offset, value] : seen) std::printf("      CC 1 = %d at %d\n", value, offset);
  require(seen.size() == 2, "a controller point did not reach the plugin (expected two CC 1 events)");
  require(seen[0] == std::make_pair(int32{10}, 64) && seen[1] == std::make_pair(int32{100}, 127),
          "controller values or offsets changed on the way through the plugin");
  std::printf("PASS: controllers through IMidiMapping reach the plugin, every point at its offset\n");
}

// A MIDI program change through the wrapper's per-channel program-change proxy (a hidden
// kIsProgramChange parameter) reaches the plugin: Nova Arp switches its mode, so held
// notes start from the top (Down) instead of the bottom (Up).
static void checkProgramChangeReachesPlugin(VST3::Hosting::PluginFactory &factory,
                                            const VST3::UID &cid, FUnknown *host,
                                            const std::string &name)
{
  if (name != "Nova Arp")
  {
    std::printf("SKIP: MIDI program change to the plugin is checked on Nova Arp\n");
    return;
  }
  auto firstNote = [&](bool programChange)
  {
    Instance plugin(factory, cid, host);
    auto units = U::cast<IUnitInfo>(plugin.controller);
    require(units != nullptr, "no IUnitInfo");
    // The channel 1 proxy: hidden, kIsProgramChange, in the "MIDI Channel 1" unit.
    ParamID proxy = kNoParamId;
    for (int32 i = 0; i < plugin.controller->getParameterCount() && proxy == kNoParamId; ++i)
    {
      ParameterInfo info{};
      plugin.controller->getParameterInfo(i, info);
      if (!(info.flags & ParameterInfo::kIsProgramChange) || !(info.flags & ParameterInfo::kIsHidden))
        continue;
      for (int32 u = 0; u < units->getUnitCount(); ++u)
      {
        UnitInfo unit{};
        if (units->getUnitInfo(u, unit) == kResultOk && unit.id == info.unitId &&
            utf8(unit.name) == "MIDI Channel 1")
          proxy = info.id;
      }
    }
    require(proxy != kNoParamId, "no program-change proxy on MIDI channel 1");
    plugin.activate();
    if (programChange) plugin.setParam(proxy, 1.0 / 127.0);  // program 2: Down
    plugin.process();
    plugin.noteOn(60, 1);
    plugin.noteOn(64, 2);
    for (int block = 0; block < 32; ++block)
    {
      plugin.process();
      for (int32 i = 0; i < plugin.outputEvents.getEventCount(); ++i)
      {
        Event e{};
        plugin.outputEvents.getEvent(i, e);
        if (e.type == Event::kNoteOnEvent) return static_cast<int>(e.noteOn.pitch);
      }
    }
    return -1;
  };
  const int up = firstNote(false);
  const int down = firstNote(true);
  std::printf("      first arpeggio note %d without a program change, %d after program 2\n", up, down);
  require(up == 60, "the Arp's default mode (Up) did not start from the bottom");
  require(down == 64, "a MIDI program change through the program-change proxy did not reach the plugin");
  std::printf("PASS: a MIDI program change through the VST3 program-change proxy reaches the plugin\n");
}

// ---- instruments -----------------------------------------------------------------------

static bool isInstrument(Instance &plugin)
{
  return plugin.busCount(kEvent, kInput) > 0 && plugin.busCount(kAudio, kOutput) > 0 &&
         plugin.busCount(kAudio, kInput) == 0;
}

static void checkNoteExpression(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                FUnknown *host)
{
  auto render = [&](bool expression)
  {
    Instance plugin(factory, cid, host);
    if (!isInstrument(plugin)) return -1;
    plugin.activate();
    plugin.noteOn(57, 7);
    if (expression)
    {
      Event e{};
      e.type = Event::kNoteExpressionValueEvent;
      e.noteExpressionValue.typeId = kTuningTypeID;
      e.noteExpressionValue.noteId = 7;
      e.noteExpressionValue.value = 0.5 + 12.0 / 240.0;  // +12 semitones
      plugin.inputEvents.addEvent(e);
    }
    return plugin.renderCrossings(24);
  };
  const int plain = render(false);
  if (plain < 0)
  {
    std::printf("SKIP: not an instrument; note expression not tested\n");
    return;
  }
  const int raised = render(true);
  std::printf("      zero crossings: %d plain, %d an octave up\n", plain, raised);
  require(plain > 10, "the instrument made no sound");
  require(raised > plain * 3 / 2, "a tuning note expression did not reach the plugin");
  std::printf("PASS: a VST3 tuning note expression reaches the plugin\n");
}

static void checkPitchBendThroughMidiMapping(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                             FUnknown *host)
{
  auto render = [&](bool bend)
  {
    Instance plugin(factory, cid, host);
    auto mapping = U::cast<IMidiMapping>(plugin.controller);
    if (!isInstrument(plugin) || !mapping) return -1;
    ParamID id = kNoParamId;
    require(mapping->getMidiControllerAssignment(0, 0, kPitchBend, id) == kResultTrue,
            "no bend mapping");
    plugin.activate();
    if (bend) plugin.setParam(id, 1.0);  // full bend up
    plugin.noteOn(57, -1);
    return plugin.renderCrossings(48);
  };
  const int plain = render(false);
  if (plain < 0)
  {
    std::printf("SKIP: not an instrument with IMidiMapping; pitch bend not tested\n");
    return;
  }
  const int bent = render(true);
  std::printf("      zero crossings: %d plain, %d bent\n", plain, bent);
  require(bent > plain + plain / 20, "pitch bend through IMidiMapping did not reach the plugin");
  std::printf("PASS: pitch bend through an IMidiMapping proxy reaches the plugin\n");
}

// ---- MIDI out --------------------------------------------------------------------------

// What comes out is checked on Nova Arp, which plays a pattern from one held note and
// passes SysEx through. Any other plugin with an event output (a rack with nothing in it
// sends nothing) has only its events' offsets and bus checked.
static void checkMidiOutput(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host,
                            const std::string &name)
{
  Instance plugin(factory, cid, host);
  if (plugin.busCount(kEvent, kOutput) == 0 || plugin.busCount(kEvent, kInput) == 0)
  {
    std::printf("SKIP: no MIDI output; MIDI out not tested\n");
    return;
  }
  plugin.activate();
  plugin.noteOn(60, 1);
  Event sysex{};
  static uint8 bytes[] = {0xf0, 0x7d, 0x01, 0x02, 0x03, 0xf7};
  sysex.type = Event::kDataEvent;
  sysex.data.type = DataEvent::kMidiSysEx;
  sysex.data.size = sizeof(bytes);
  sysex.data.bytes = bytes;
  plugin.inputEvents.addEvent(sysex);

  int notes = 0, offs = 0, sysexOut = 0;
  for (int block = 0; block < 64; ++block)
  {
    plugin.process();
    for (int32 i = 0; i < plugin.outputEvents.getEventCount(); ++i)
    {
      Event e{};
      require(plugin.outputEvents.getEvent(i, e) == kResultOk, "getEvent failed");
      require(e.sampleOffset >= 0 && e.sampleOffset < kBlock, "output event outside its block");
      require(e.busIndex == 0, "output event on a bus that does not exist");
      if (e.type == Event::kNoteOnEvent) ++notes;
      if (e.type == Event::kNoteOffEvent) ++offs;
      if (e.type == Event::kDataEvent && e.data.type == DataEvent::kMidiSysEx &&
          e.data.size == sizeof(bytes) && std::memcmp(e.data.bytes, bytes, sizeof(bytes)) == 0)
        ++sysexOut;
    }
  }
  std::printf("      %d notes on, %d off, %d SysEx out\n", notes, offs, sysexOut);
  if (name != "Nova Arp")
  {
    std::printf("PASS: events out through VST3 are in their block and on bus 0\n");
    std::printf("SKIP: notes and SysEx out are checked on Nova Arp\n");
    return;
  }
  require(notes >= 2 && offs >= 1, "no notes came out of the event output bus");
  require(sysexOut == 1, "SysEx did not pass through to the event output bus");
  std::printf("PASS: MIDI notes and SysEx out through VST3\n");
}

static void checkNoteExpressionOutput(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                      FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (plugin.busCount(kEvent, kOutput) == 0 || plugin.busCount(kEvent, kInput) == 0 ||
      plugin.busCount(kAudio, kOutput) > 0)
  {
    std::printf("SKIP: not a note effect; note expressions out not tested\n");
    return;
  }
  plugin.activate();
  plugin.noteOn(60, 7);
  // The Arp passes note expressions and pressure through, so what goes in comes back out.
  Event e{};
  e.type = Event::kNoteExpressionValueEvent;
  e.sampleOffset = 16;
  e.noteExpressionValue.typeId = kTuningTypeID;
  e.noteExpressionValue.noteId = 7;
  e.noteExpressionValue.value = 0.5 + 12.0 / 240.0;  // +12 semitones
  plugin.inputEvents.addEvent(e);
  e.sampleOffset = 32;
  e.noteExpressionValue.typeId = kBrightnessTypeID;
  e.noteExpressionValue.value = 0.25;
  plugin.inputEvents.addEvent(e);
  e.sampleOffset = 48;
  e.noteExpressionValue.typeId = kVolumeTypeID;
  e.noteExpressionValue.value = 0.25;  // 0 dB
  plugin.inputEvents.addEvent(e);

  int tuning = 0, brightness = 0, volume = 0, ons = 0, offs = 0, unnamedNotes = 0, mismatched = 0;
  std::vector<std::pair<int16, int32>> sounding;  // pitch, note ID
  for (int block = 0; block < 32; ++block)
  {
    plugin.process();
    for (int32 i = 0; i < plugin.outputEvents.getEventCount(); ++i)
    {
      Event out{};
      require(plugin.outputEvents.getEvent(i, out) == kResultOk, "getEvent failed");
      if (out.type == Event::kNoteOnEvent)
      {
        ++ons;
        if (out.noteOn.noteId < 0) ++unnamedNotes;
        sounding.emplace_back(out.noteOn.pitch, out.noteOn.noteId);
      }
      if (out.type == Event::kNoteOffEvent)
      {
        ++offs;
        bool matched = false;
        for (auto it = sounding.begin(); it != sounding.end(); ++it)
          if (it->first == out.noteOff.pitch)
          {
            matched = it->second == out.noteOff.noteId;
            sounding.erase(it);
            break;
          }
        if (!matched) ++mismatched;
      }
      if (out.type != Event::kNoteExpressionValueEvent) continue;
      require(out.noteExpressionValue.noteId == 7, "a note expression lost its note ID");
      const auto value = out.noteExpressionValue.value;
      switch (out.noteExpressionValue.typeId)
      {
        case kTuningTypeID:
          require(std::fabs(value - (0.5 + 12.0 / 240.0)) < 1e-6, "tuning came out rescaled");
          require(out.sampleOffset == 16, "a note expression lost its sample offset");
          ++tuning;
          break;
        case kBrightnessTypeID:
          require(std::fabs(value - 0.25) < 1e-6, "brightness came out changed");
          ++brightness;
          break;
        case kVolumeTypeID:
          require(std::fabs(value - 0.25) < 1e-6, "volume (0 dB) came out rescaled");
          ++volume;
          break;
        default:
          break;
      }
    }
  }
  std::printf("      %d tuning, %d brightness, %d volume out; %d notes on, %d off\n", tuning, brightness,
              volume, ons, offs);
  require(tuning == 1 && brightness == 1 && volume == 1, "note expressions did not come out of VST3");
  require(ons >= 2 && unnamedNotes == 0, "a note went out without a note ID");
  require(mismatched == 0, "a note off did not carry its note on's ID");
  std::printf("PASS: note expressions out as VST3 note expression values; notes carry IDs\n");
}

// ---- bus sets --------------------------------------------------------------------------

static void checkBusSets(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host,
                         const std::string &name)
{
  if (name != "Nova Synth")
  {
    std::printf("SKIP: bus sets are checked on Nova Synth\n");
    return;
  }
  // Main + Dry and Main only: VST3 sees both outputs, whichever set the plugin starts in.
  auto dryLevel = [&](bool dryOn, float &main)
  {
    Instance plugin(factory, cid, host);
    require(plugin.busCount(kAudio, kOutput) == 2, "Nova Synth's largest bus set is not exposed");
    for (int32 i = 0; i < plugin.busCount(kEvent, kInput); ++i)
      plugin.component->activateBus(kEvent, kInput, i, true);
    plugin.component->activateBus(kAudio, kOutput, 0, true);
    plugin.component->activateBus(kAudio, kOutput, 1, dryOn);
    ProcessSetup setup{kRealtime, kSample32, kBlock, kRate};
    require(plugin.processor->setupProcessing(setup) == kResultOk, "setupProcessing failed");
    require(plugin.data.prepare(*plugin.component, kBlock, kSample32), "buffers");
    require(plugin.component->setActive(true) == kResultOk, "activation failed");
    plugin.active = true;
    plugin.processor->setProcessing(true);
    plugin.noteOn(72, 1);
    float dry = 0;
    main = 0;
    for (int block = 0; block < 8; ++block)
    {
      for (int32 c = 0; c < plugin.data.outputs[1].numChannels; ++c)
        std::memset(plugin.data.outputs[1].channelBuffers32[c], 0, kBlock * sizeof(float));
      plugin.process();
      for (int32 s = 0; s < kBlock; ++s)
      {
        main = std::max(main, std::fabs(plugin.data.outputs[0].channelBuffers32[0][s]));
        dry = std::max(dry, std::fabs(plugin.data.outputs[1].channelBuffers32[0][s]));
      }
    }
    return dry;
  };
  float mainOn = 0, mainOff = 0;
  const float on = dryLevel(true, mainOn);
  const float off = dryLevel(false, mainOff);
  std::printf("      Dry Out peak %.3f switched on, %.3f off (main %.3f, %.3f)\n", on, off, mainOn, mainOff);
  require(mainOn > 0.01 && mainOff > 0.01, "the main output is silent");
  require(on > 0.01, "the Dry Out bus is silent while switched on");
  require(off == 0.0f, "the Dry Out bus sounds while switched off");
  std::printf("PASS: bus sets expose every bus; activateBus switches Dry Out in the plugin\n");
}

// clap-wrapper 0.18: "do not crash when a host provides fewer audio busses than declared".
static void checkFewerBusses(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  const int32 inputs = plugin.busCount(kAudio, kInput);
  const int32 outputs = plugin.busCount(kAudio, kOutput);
  if (inputs < 2 && outputs < 2)
  {
    std::printf("SKIP: one audio bus per direction; fewer busses than declared not tested\n");
    return;
  }
  plugin.activate();
  const bool instrument = isInstrument(plugin);
  const int32 declaredInputs = plugin.data.numInputs;
  const int32 declaredOutputs = plugin.data.numOutputs;
  AudioBusBuffers *const declaredInputBusses = plugin.data.inputs;
  AudioBusBuffers *const declaredOutputBusses = plugin.data.outputs;
  require(declaredOutputs > 0, "no audio output");
  // Arrays of exactly the busses handed over, so that a read past them is a read past the
  // host's array, as it would be in a host; no input array at all when there is none.
  std::vector<AudioBusBuffers> mainInput(declaredInputBusses,
                                         declaredInputBusses + std::min(declaredInputs, 1));
  std::vector<AudioBusBuffers> mainOutput(declaredOutputBusses, declaredOutputBusses + 1);
  // HostProcessData frees the busses it counts, so they go back before it does, also when a
  // check fails (otherwise it frees the vectors' arrays and the failure is a malloc abort).
  struct Restore
  {
    HostProcessData &data;
    int32 inputs, outputs;
    AudioBusBuffers *inputBusses, *outputBusses;
    ~Restore()
    {
      data.numInputs = inputs;
      data.inputs = inputBusses;
      data.numOutputs = outputs;
      data.outputs = outputBusses;
    }
  } restore{plugin.data, declaredInputs, declaredOutputs, declaredInputBusses, declaredOutputBusses};
  // Main busses only, then (for an effect) no input busses at all.
  const std::pair<int32, int32> cases[] = {{std::min(declaredInputs, 1), 1}, {0, 1}};
  for (const auto &[ins, outs] : cases)
  {
    plugin.data.numInputs = ins;
    plugin.data.inputs = ins > 0 ? mainInput.data() : nullptr;
    plugin.data.numOutputs = outs;
    plugin.data.outputs = mainOutput.data();
    for (int block = 0; block < 4; ++block)
    {
      if (instrument && block == 0) plugin.noteOn(60, 1);
      // What a host's buffer may hold from before: a plugin that can't render with these
      // busses must still not hand it back.
      for (int32 c = 0; c < plugin.data.outputs[0].numChannels; ++c)
        std::fill_n(plugin.data.outputs[0].channelBuffers32[c], kBlock, std::nanf(""));
      plugin.process();
      for (int32 c = 0; c < plugin.data.outputs[0].numChannels; ++c)
        for (int32 i = 0; i < kBlock; ++i)
          require(std::isfinite(plugin.data.outputs[0].channelBuffers32[c][i]),
                  "non-finite main output with fewer busses than declared");
    }
  }
  // Every bus again.
  plugin.data.numInputs = declaredInputs;
  plugin.data.inputs = declaredInputBusses;
  plugin.data.numOutputs = declaredOutputs;
  plugin.data.outputs = declaredOutputBusses;
  plugin.process();
  std::printf("PASS: process() with fewer busses than declared (%d in, %d out declared)\n", inputs,
              outputs);
}

// [Freqlab Nova] A bus the host switched off arrives in process() with its channel count, a
// null pointer for every channel and every silence flag set, as hosts built on a common C++
// plugin framework pass it (pluginval among them). CLAP has no null channels; the plugin
// must still render, a switched-off input reading as silence.
static void checkSwitchedOffBusses(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                   FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (plugin.busCount(kAudio, kInput) < 2 && plugin.busCount(kAudio, kOutput) < 2)
  {
    std::printf("SKIP: one audio bus per direction; switched-off busses not tested\n");
    return;
  }
  const bool instrument = isInstrument(plugin);
  plugin.activate(false);
  require(plugin.data.numOutputs > 0 && plugin.data.outputs[0].numChannels > 0, "no audio output");
  if (!instrument && (plugin.data.numInputs == 0 || plugin.data.inputs[0].numChannels == 0))
  {
    std::printf("SKIP: neither an instrument nor a main input; switched-off busses not tested\n");
    return;
  }

  // Every bus past the main one gets null channels. HostProcessData frees the channels of
  // the arrays it made, so they go back before it does, also when a check fails.
  struct Nulled
  {
    AudioBusBuffers *bus;
    Sample32 **channels;
  };
  std::vector<Nulled> nulled;
  struct Restore
  {
    std::vector<Nulled> &nulled;
    ~Restore()
    {
      for (auto &n : nulled) n.bus->channelBuffers32 = n.channels;
    }
  } restore{nulled};
  int32 widest = 0;
  for (int32 b = 1; b < plugin.data.numInputs; ++b)
    widest = std::max(widest, plugin.data.inputs[b].numChannels);
  for (int32 b = 1; b < plugin.data.numOutputs; ++b)
    widest = std::max(widest, plugin.data.outputs[b].numChannels);
  std::vector<Sample32 *> nulls(static_cast<size_t>(widest), nullptr);
  int32 switchedOff = 0;
  for (auto [busses, count] : {std::pair{plugin.data.inputs, plugin.data.numInputs},
                               std::pair{plugin.data.outputs, plugin.data.numOutputs}})
    for (int32 b = 1; b < count; ++b)
    {
      nulled.push_back({&busses[b], busses[b].channelBuffers32});
      busses[b].channelBuffers32 = nulls.data();
      busses[b].silenceFlags = ~uint64(0);
      ++switchedOff;
    }

  if (instrument)
    plugin.noteOn(60, 1);
  else
    plugin.inputLevel = 0.25f;
  bool sounded = false;
  for (int block = 0; block < 8; ++block)
  {
    plugin.process();
    for (int32 c = 0; c < plugin.data.outputs[0].numChannels; ++c)
      for (int32 i = 0; i < kBlock; ++i)
      {
        const float sample = plugin.data.outputs[0].channelBuffers32[c][i];
        require(std::isfinite(sample), "non-finite main output with a bus switched off");
        sounded |= sample != 0.0f;
      }
  }
  require(sounded, "the main output stays silent while a bus is switched off (the plugin refused the "
                   "block's null channels)");
  std::printf("PASS: a switched-off bus (null channels) leaves the plugin rendering (%d busses off)\n",
              switchedOff);
}

// [Freqlab Nova] A host that renders in one buffer puts a bus's input channels on whatever
// output memory the same channel index has, another bus's when it skipped a switched-off bus
// before it. VST3 allows that; CLAP pairs an input only with its in-place partner. The plugin
// must still render, reading the input as it was when the block began.
static void checkInputOnAnotherBussesOutput(VST3::Hosting::PluginFactory &factory,
                                            const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (plugin.busCount(kAudio, kInput) < 2)
  {
    std::printf("SKIP: one audio input bus; an input on another bus's output not tested\n");
    return;
  }
  plugin.activate();
  require(plugin.data.numOutputs > 0 && plugin.data.outputs[0].numChannels > 0, "no audio output");
  require(plugin.data.inputs[0].numChannels > 0, "no main input");

  // The second input bus's channels on the main output's, given back before HostProcessData
  // frees the arrays it made, also when a check fails.
  AudioBusBuffers &second = plugin.data.inputs[1];
  struct Restore
  {
    AudioBusBuffers &bus;
    Sample32 **channels;
    ~Restore()
    {
      bus.channelBuffers32 = channels;
    }
  } restore{second, second.channelBuffers32};
  std::vector<Sample32 *> shared(static_cast<size_t>(second.numChannels));
  for (int32 c = 0; c < second.numChannels; ++c)
    shared[c] = plugin.data.outputs[0].channelBuffers32[c % plugin.data.outputs[0].numChannels];
  second.channelBuffers32 = shared.data();

  plugin.inputLevel = 0.25f;
  bool sounded = false;
  for (int block = 0; block < 8; ++block)
  {
    plugin.process();
    for (int32 c = 0; c < plugin.data.outputs[0].numChannels; ++c)
      for (int32 i = 0; i < kBlock; ++i)
      {
        const float sample = plugin.data.outputs[0].channelBuffers32[c][i];
        require(std::isfinite(sample), "non-finite main output with an input on the output's memory");
        sounded |= sample != 0.0f;
      }
  }
  require(sounded, "the main output stays silent with an input bus on another bus's output memory "
                   "(the plugin refused the block)");
  std::printf("PASS: an input bus on another bus's output memory leaves the plugin rendering\n");
}

static void checkPluginBusChange(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                 FUnknown *host)
{
  Instance plugin(factory, cid, host);
  ParamID mainOnly = kNoParamId;
  for (int32 i = 0; i < plugin.controller->getParameterCount(); ++i)
  {
    ParameterInfo info{};
    if (plugin.controller->getParameterInfo(i, info) == kResultOk && utf8(info.title) == "Main Only")
      mainOnly = info.id;
  }
  if (mainOnly == kNoParamId)
  {
    std::printf("SKIP: no \"Main Only\" switch; plugin-initiated bus changes not tested\n");
    return;
  }
  require(plugin.busCount(kAudio, kOutput) == 2, "the probe does not start with two outputs");
  plugin.activate();
  plugin.handler->restartFlags = 0;
  plugin.setParam(mainOnly, 1.0);
  // The plugin's main-thread side asks for the set; it is active, so it asks for a restart.
  for (int i = 0; i < 200 && !(plugin.handler->restartFlags & kIoChanged); ++i)
  {
    plugin.process();
    pumpMainThread(0.01);
  }
  require(plugin.handler->restartFlags & kIoChanged, "the plugin's restart request did not reach the host");
  require(plugin.busCount(kAudio, kOutput) == 2, "the busses changed while active");
  // The host restarts it. The set changes as it deactivates, so the host reads the new
  // busses as soon as setActive(false) returns, and it hears kIoChanged from the next idle
  // tick, which the main-thread pump below runs. Never from inside setActive: a host may
  // hold the lock its restart handling takes while it calls setActive (pluginval's
  // prepareToPlay does), and a restart from there hung it.
  plugin.handler->restartFlags = 0;
  plugin.processor->setProcessing(false);
  plugin.handler->inSetActive = true;
  require(plugin.component->setActive(false) == kResultOk, "deactivation failed");
  plugin.handler->inSetActive = false;
  require(!plugin.handler->restartedInSetActive,
          "the bus change restarted the component from inside setActive");
  plugin.active = false;
  require(plugin.busCount(kAudio, kOutput) == 1, "the host still sees two outputs");
  for (int i = 0; i < 200 && !(plugin.handler->restartFlags & kIoChanged); ++i) pumpMainThread(0.01);
  require(plugin.handler->restartFlags & kIoChanged, "the bus change did not reach the host as kIoChanged");
  // And it runs with the new busses.
  plugin.data.unprepare();
  plugin.activate();
  plugin.process();
  std::printf("PASS: a bus set the plugin picks reaches the host as kIoChanged (2 -> 1 outputs)\n");
}

static void checkParamRemap(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto remap = U::cast<IRemapParamID>(plugin.controller);
  if (!remap)
  {
    std::printf("SKIP: no IRemapParamID (the plugin declares no vst3_old_ids)\n");
    return;
  }
  ParamID latency = kNoParamId;
  for (int32 i = 0; i < plugin.controller->getParameterCount(); ++i)
  {
    ParameterInfo info{};
    if (plugin.controller->getParameterInfo(i, info) == kResultOk && utf8(info.title) == "Latency")
      latency = info.id;
  }
  // Latency Probe claims to replace 00000000-1111-2222-3333-444444444444, whose ID 7 was
  // its Latency parameter.
  const TUID old = INLINE_UID(0x00000000, 0x11112222, 0x33334444, 0x44444444);
  ParamID mapped = kNoParamId;
  require(remap->getCompatibleParamID(old, 7, mapped) == kResultTrue, "old parameter 7 is not remapped");
  require(latency != kNoParamId && mapped == latency, "old parameter 7 did not map to Latency");
  require(remap->getCompatibleParamID(old, 8, mapped) != kResultTrue, "an unknown old ID was remapped");
  std::printf("PASS: IRemapParamID maps an old parameter ID (vst3_old_ids)\n");
}

// ---- presets ---------------------------------------------------------------------------

static void checkPresetLoadReachesHost(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                       FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto units = U::cast<IUnitInfo>(plugin.controller);
  if (!units)
  {
    std::printf("SKIP: no IUnitInfo; presets not tested\n");
    return;
  }
  plugin.activate();
  // The wrapper indexes presets on a background thread; wait for a list of two or more.
  ProgramListInfo list{};
  bool found = false;
  for (int attempt = 0; attempt < 100 && !found; ++attempt)
  {
    for (int32 i = 0; i < units->getProgramListCount(); ++i)
    {
      ProgramListInfo info{};
      if (units->getProgramListInfo(i, info) != kResultOk || info.programCount < 2) continue;
      // The preset selector is the program list's visible parameter; the MIDI
      // program-change lists the SDK adds belong to hidden proxies.
      ParameterInfo param{};
      if (!plugin.hasParam(static_cast<ParamID>(info.id), param) ||
          (param.flags & ParameterInfo::kIsHidden))
        continue;
      list = info;
      found = true;
    }
    if (!found) pumpMainThread(0.05);
  }
  if (!found)
  {
    std::printf("SKIP: no preset program list; preset loading not tested\n");
    return;
  }
  ParameterInfo selector{};
  plugin.hasParam(static_cast<ParamID>(list.id), selector);
  require(selector.flags & ParameterInfo::kIsProgramChange,
          "the preset selector is not a program change");

  // Remember every value, load the second preset, and wait for the main thread to load it.
  std::vector<std::pair<ParamID, ParamValue>> before;
  for (int32 i = 0; i < plugin.controller->getParameterCount(); ++i)
  {
    ParameterInfo info{};
    plugin.controller->getParameterInfo(i, info);
    before.emplace_back(info.id, plugin.controller->getParamNormalized(info.id));
  }
  plugin.handler->restartFlags = 0;
  plugin.handler->dirtyCalls = 0;
  plugin.handler->edits.clear();
  const ParamValue target = 1.0 / selector.stepCount;
  plugin.setParam(selector.id, target);
  plugin.process();
  for (int i = 0; i < 100 && !(plugin.handler->restartFlags & kParamValuesChanged); ++i)
  {
    pumpMainThread(0.02);
    plugin.process();
  }
  require(plugin.handler->restartFlags & kParamValuesChanged,
          "the plugin's parameter rescan did not reach the host (restartComponent)");
  require(plugin.handler->dirtyCalls > 0, "the plugin's mark_dirty did not reach the host (setDirty)");
  int changed = 0;
  for (auto &[id, value] : before)
    if (id != selector.id && plugin.controller->getParamNormalized(id) != value) ++changed;
  require(changed > 0, "no parameter value changed with the preset");
  // This host sent the selector only through process(), as automation does, so the
  // controller still shows the old program: preset_loaded moves it, as a bracketed edit.
  bool moved = false;
  for (auto &[id, value] : plugin.handler->edits)
    if (id == selector.id && std::fabs(value - target) < 1e-9) moved = true;
  require(moved, "the plugin's preset_loaded did not move the host's program selector");
  std::printf(
      "PASS: a program change loads preset 2 (%d values changed); rescan, mark_dirty and "
      "preset_loaded reach the host\n",
      changed);
}

// ---- the native backend only ----------------------------------------------------------
// The wrapper builds don't offer these (clap-wrapper never mapped them); they print SKIP there.

static bool skipUnlessNative(const Instance &plugin, const char *what)
{
  if (plugin.separateController) return false;
  std::printf("SKIP: %s (the native VST3 backend only)\n", what);
  return true;
}

// plugin.toml note_name entries answer IUnitInfo::getProgramPitchName (Cubase drum maps).
static void checkPitchNames(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host,
                            const std::string &name)
{
  Instance plugin(factory, cid, host);
  auto units = U::cast<IUnitInfo>(plugin.controller);
  require(units != nullptr, "no IUnitInfo");
  if (units->hasProgramPitchNames(kNoProgramListId, 0) != kResultTrue)
  {
    std::printf("SKIP: no key names (plugin.toml note_name)\n");
    return;
  }
  int named = 0;
  String128 text{};
  for (int16 pitch = 0; pitch < 128; ++pitch)
    if (units->getProgramPitchName(kNoProgramListId, 0, pitch, text) == kResultTrue) ++named;
  require(named > 0, "hasProgramPitchNames but no pitch has a name");
  require(units->getProgramPitchName(kNoProgramListId, 0, 200, text) != kResultTrue,
          "a pitch outside 0..127 has a name");
  if (name.find("Latency Probe") != std::string::npos)
  {
    require(units->getProgramPitchName(kNoProgramListId, 0, 36, text) == kResultTrue &&
                utf8(text) == "Kick",
            "key 36 is not \"Kick\"");
    require(units->getProgramPitchName(kNoProgramListId, 0, 38, text) == kResultTrue &&
                utf8(text) == "Snare",
            "key 38 (named for channel 10) is not \"Snare\"");
    require(units->getProgramPitchName(kNoProgramListId, 0, 37, text) != kResultTrue,
            "key 37 has a name");
  }
  std::printf("PASS: getProgramPitchName names %d keys\n", named);
}

// An MPE plugin lists every predefined note expression type with the SDK's ranges.
static void checkNoteExpressionTypes(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                     FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (skipUnlessNative(plugin, "note expression types")) return;
  auto expressions = U::cast<INoteExpressionController>(plugin.controller);
  if (!expressions || expressions->getNoteExpressionCount(0, 0) == 0)
  {
    std::printf("SKIP: no note expressions (not an MPE plugin)\n");
    return;
  }
  struct Expected
  {
    NoteExpressionTypeID id;
    double defaultValue;
    bool bipolar;
  };
  const Expected expected[] = {{kVolumeTypeID, 0.25, false},     {kPanTypeID, 0.5, true},
                               {kTuningTypeID, 0.5, true},       {kVibratoTypeID, 0.0, false},
                               {kExpressionTypeID, 0.0, false}, {kBrightnessTypeID, 0.5, false}};
  for (int16 channel : {0, 5, 15})
    require(expressions->getNoteExpressionCount(0, channel) == 6,
            "not every note expression type is listed on channel " + std::to_string(channel));
  for (int32 i = 0; i < 6; ++i)
  {
    NoteExpressionTypeInfo info{};
    require(expressions->getNoteExpressionInfo(0, 0, i, info) == kResultOk, "getNoteExpressionInfo failed");
    require(info.typeId == expected[i].id, "note expression types out of the SDK's order");
    require(std::fabs(info.valueDesc.defaultValue - expected[i].defaultValue) < 1e-9,
            "wrong default for " + utf8(info.title));
    require(((info.flags & NoteExpressionTypeInfo::kIsBipolar) != 0) == expected[i].bipolar,
            "wrong bipolar flag for " + utf8(info.title));
    require(info.flags & NoteExpressionTypeInfo::kIsAbsolute, utf8(info.title) + " is not absolute");
  }
  String128 text{};
  require(expressions->getNoteExpressionStringByValue(0, 0, kVolumeTypeID, 0.25, text) == kResultTrue &&
              utf8(text) == "0.0",
          "volume 0.25 does not read 0.0 (dB)");
  require(expressions->getNoteExpressionStringByValue(0, 0, kTuningTypeID, 0.5 + 12.0 / 240.0, text) ==
                  kResultTrue &&
              utf8(text) == "+12.00",
          "tuning does not read in semitones");
  require(expressions->getNoteExpressionStringByValue(0, 0, kPanTypeID, 0.25, text) == kResultTrue &&
              utf8(text) == "L50",
          "pan does not read L50");
  NoteExpressionValue value = -1;
  const TChar twelve[] = {'+', '1', '2', 0};
  require(expressions->getNoteExpressionValueByString(0, 0, kTuningTypeID, twelve, value) == kResultTrue &&
              std::fabs(value - (0.5 + 12.0 / 240.0)) < 1e-9,
          "tuning text does not parse back");
  std::printf("PASS: all six note expression types, with the SDK's defaults, flags and units\n");
}

// getTailSamples while inactive answers the last activation's tail, not 0.
static void checkTailWhileInactive(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                   FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (skipUnlessNative(plugin, "the tail while inactive")) return;
  plugin.activate();
  const uint32 active = plugin.processor->getTailSamples();
  plugin.processor->setProcessing(false);
  plugin.component->setActive(false);
  plugin.active = false;
  require(plugin.processor->getTailSamples() == active, "the tail changed with deactivation");
  std::printf("PASS: getTailSamples keeps the last activation's tail while inactive (%u)\n", active);
}

// Output silence flags: silent channels are flagged, and the flags clear once there is sound.
static void checkSilenceFlags(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (skipUnlessNative(plugin, "silence flags")) return;
  plugin.activate();
  if (plugin.data.numOutputs == 0 || plugin.data.outputs[0].numChannels == 0)
  {
    std::printf("SKIP: no audio output; silence flags not tested\n");
    return;
  }
  const uint64 all = (uint64(1) << plugin.data.outputs[0].numChannels) - 1;
  for (int i = 0; i < 4; ++i) plugin.process();
  require((plugin.data.outputs[0].silenceFlags & all) == all,
          "a silent output does not carry its silence flags");
  bool sounded = false;
  if (isInstrument(plugin))
  {
    plugin.noteOn(60, 1);
    for (int i = 0; i < 4 && !sounded; ++i)
    {
      plugin.process();
      sounded = plugin.data.outputs[0].silenceFlags == 0;
    }
  }
  else if (plugin.data.numInputs > 0 && plugin.data.inputs[0].numChannels > 0)
  {
    for (int i = 0; i < 8 && !sounded; ++i)
    {
      plugin.data.numSamples = kBlock;
      plugin.data.inputEvents = &plugin.inputEvents;
      plugin.data.outputEvents = &plugin.outputEvents;
      plugin.data.inputParameterChanges = &plugin.inputChanges;
      plugin.data.processContext = &plugin.context;
      for (int32 c = 0; c < plugin.data.inputs[0].numChannels; ++c)
        for (int32 f = 0; f < kBlock; ++f) plugin.data.inputs[0].channelBuffers32[c][f] = 0.25f;
      plugin.data.inputs[0].silenceFlags = 0;
      require(plugin.processor->process(plugin.data) == kResultOk, "process failed");
      sounded = (plugin.data.outputs[0].silenceFlags & all) != all;
    }
  }
  else
  {
    std::printf("PASS: silent outputs carry silence flags (nothing to make sound with)\n");
    return;
  }
  require(sounded, "an output with sound kept its silence flags");
  std::printf("PASS: silent outputs carry silence flags, and lose them with sound\n");
}

// A block longer than setupProcessing's maximum is rendered whole, in chunks.
static void checkBlockLongerThanPrepared(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                         FUnknown *host)
{
  Instance plugin(factory, cid, host);
  if (skipUnlessNative(plugin, "blocks longer than prepared")) return;
  plugin.activate();
  if (plugin.data.numOutputs == 0 || plugin.data.outputs[0].numChannels == 0)
  {
    std::printf("SKIP: no audio output; long blocks not tested\n");
    return;
  }
  constexpr int32 kLong = kBlock * 3 + 100;
  HostProcessData longData;
  require(longData.prepare(*plugin.component, kLong, kSample32), "long buffers could not be prepared");
  for (int32 b = 0; b < longData.numInputs; ++b)
    for (int32 c = 0; c < longData.inputs[b].numChannels; ++c)
      for (int32 f = 0; f < kLong; ++f) longData.inputs[b].channelBuffers32[c][f] = 0.25f;
  for (int32 b = 0; b < longData.numOutputs; ++b)
    for (int32 c = 0; c < longData.outputs[b].numChannels; ++c)
      for (int32 f = 0; f < kLong; ++f) longData.outputs[b].channelBuffers32[c][f] = NAN;
  if (isInstrument(plugin)) plugin.noteOn(60, 1, kBlock * 3 + 10);
  longData.numSamples = kLong;
  longData.inputEvents = &plugin.inputEvents;
  longData.outputEvents = &plugin.outputEvents;
  longData.inputParameterChanges = &plugin.inputChanges;
  longData.processContext = &plugin.context;
  require(plugin.processor->process(longData) == kResultOk, "process failed");
  for (int32 c = 0; c < longData.outputs[0].numChannels; ++c)
    for (int32 f = 0; f < kLong; ++f)
      require(std::isfinite(longData.outputs[0].channelBuffers32[c][f]),
              "a block longer than prepared left frame " + std::to_string(f) + " unrendered");
  if (isInstrument(plugin))
  {
    float late = 0;
    for (int32 f = kBlock * 3 + 10; f < kLong; ++f) late = std::max(late, std::fabs(longData.outputs[0].channelBuffers32[0][f]));
    require(late > 0, "a note in the last chunk of a long block made no sound");
  }
  longData.unprepare();
  std::printf("PASS: a %d-frame block (prepared for %d) is rendered whole\n", kLong, kBlock);
}

// A plugin's own MIDI map (plugin.toml [[midi_map]]) answers IMidiMapping with the
// parameter itself, and IMidiLearn reaches the plugin (examples/synth: CC 71 -> Resonance).
static void checkPluginMidiMap(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host,
                               const std::string &name)
{
  if (name.find("Synth") == std::string::npos)
  {
    std::printf("SKIP: the plugin's own MIDI map is checked on Nova Synth\n");
    return;
  }
  Instance plugin(factory, cid, host);
  auto mapping = U::cast<IMidiMapping>(plugin.controller);
  require(mapping != nullptr, "no IMidiMapping");
  for (int16 channel : {0, 9})
  {
    ParamID id = kNoParamId;
    require(mapping->getMidiControllerAssignment(0, channel, 71, id) == kResultTrue,
            "CC 71 is not mapped");
    ParameterInfo info{};
    require(plugin.hasParam(id, info) && utf8(info.title) == "Resonance",
            "CC 71 maps to " + utf8(info.title) + ", not Resonance");
    require(!(info.flags & ParameterInfo::kIsHidden) && (info.flags & ParameterInfo::kCanAutomate),
            "a mapped controller must drive the visible, automatable parameter");
  }
  auto learn = U::cast<IMidiLearn>(plugin.controller);
  require(learn != nullptr, "no IMidiLearn");
  // Nothing waits for a controller: the plugin leaves it to the host.
  require(learn->onLiveMIDIControllerInput(0, 0, 20) != kResultTrue,
          "a live controller was taken with no learn waiting");
  require(learn->onLiveMIDIControllerInput(3, 0, 20) != kResultTrue, "a bus that doesn't exist was taken");
  std::printf("PASS: IMidiMapping answers the plugin's own map (CC 71 -> Resonance); IMidiLearn reaches it\n");
}

// User presets (the plugin's own preset folder, NOVA_USER_PRESETS here) follow the factory
// presets in the program list (examples/synth).
static void checkUserPresetsInProgramList(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                          FUnknown *host, const std::string &name)
{
  if (name.find("Synth") == std::string::npos)
  {
    std::printf("SKIP: user presets in the program list are checked on Nova Synth\n");
    return;
  }
  const auto count = [&]
  {
    Instance plugin(factory, cid, host);
    auto units = U::cast<IUnitInfo>(plugin.controller);
    require(units != nullptr, "no IUnitInfo");
    UnitInfo root{};
    require(units->getUnitInfo(0, root) == kResultTrue && root.programListId != kNoProgramListId,
            "no program list");
    for (int32 i = 0; i < units->getProgramListCount(); ++i)
    {
      ProgramListInfo info{};
      if (units->getProgramListInfo(i, info) == kResultOk && info.id == root.programListId)
      {
        String128 last{};
        units->getProgramName(info.id, info.programCount - 1, last);
        return std::make_pair(info.programCount, utf8(last));
      }
    }
    throw std::runtime_error("the root unit's program list is not listed");
  };
  {
    Instance probe(factory, cid, host);
    if (skipUnlessNative(probe, "user presets in the program list")) return;
  }
#if defined(_WIN32)
  std::printf("SKIP: user presets in the program list are checked on macOS and Linux\n");
  (void)count;
#else
  char folder[] = "/tmp/nova-user-presets-XXXXXX";
  require(mkdtemp(folder) != nullptr, "no temporary folder");
  setenv("NOVA_USER_PRESETS", folder, 1);
  const auto factoryOnly = count();
  const std::string file = std::string(folder) + "/My Sound.novapreset";
  if (FILE *out = std::fopen(file.c_str(), "w"))
  {
    std::fputs("{\"format\": \"nova-preset\", \"version\": 1, \"plugin\": \"com.freqlab.nova-synth\", "
               "\"name\": \"My Sound\", \"category\": \"\", \"state\": {}}",
               out);
    std::fclose(out);
  }
  const auto withUser = count();
  std::remove(file.c_str());
  rmdir(folder);
  unsetenv("NOVA_USER_PRESETS");
  require(withUser.first == factoryOnly.first + 1, "the user preset is not in the program list");
  require(withUser.second == "My Sound", "the user preset is not after the factory ones");
  std::printf("PASS: user presets follow the %d factory presets in the program list\n", factoryOnly.first);
#endif
}

// plugin.toml [[keyswitch]] entries answer IKeyswitchController.
static void checkKeyswitches(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid, FUnknown *host)
{
  Instance plugin(factory, cid, host);
  auto keyswitches = U::cast<IKeyswitchController>(plugin.controller);
  if (!keyswitches)
  {
    std::printf("SKIP: no key switches (plugin.toml keyswitch)\n");
    return;
  }
  const int32 count = keyswitches->getKeyswitchCount(0, 0);
  if (count == 0)
  {
    std::printf("SKIP: no key switches (plugin.toml keyswitch)\n");
    return;
  }
  for (int32 i = 0; i < count; ++i)
  {
    KeyswitchInfo info{};
    require(keyswitches->getKeyswitchInfo(0, 0, i, info) == kResultOk, "getKeyswitchInfo failed");
    require(info.keyswitchMin >= 0 && info.keyswitchMax <= 127 && info.keyswitchMin <= info.keyswitchMax,
            "a key switch outside 0..127");
    require(length16(info.title) > 0, "a key switch without a title");
  }
  std::printf("PASS: %d key switches\n", count);
}

// plugin.toml [[remote_page]]s answer IXmlRepresentationController, the XML Cubase reads for
// its Quick Controls: a page per remote page, a cell per slot (examples/synth).
static void checkXmlRepresentation(VST3::Hosting::PluginFactory &factory, const VST3::UID &cid,
                                   FUnknown *host, const std::string &name)
{
  Instance plugin(factory, cid, host);
  auto xml = U::cast<IXmlRepresentationController>(plugin.controller);
  if (!xml)
  {
    std::printf("SKIP: no remote pages (plugin.toml remote_page)\n");
    return;
  }
  char8 vendor[] = "Steinberg", other[] = "O2", quick[] = "Quick Controls 8 Cells", version[] = "1.0";
  RepresentationInfo foreign(vendor, other, version);
  auto refused = owned(new MemoryStream());
  require(xml->getXmlRepresentationStream(foreign, refused) != kResultTrue,
          "a representation for a remote of another size");
  RepresentationInfo info(vendor, quick, version);
  auto stream = owned(new MemoryStream());
  const bool hasPages = name.find("Synth") != std::string::npos;
  if (xml->getXmlRepresentationStream(info, stream) != kResultTrue)
  {
    require(!hasPages, "no Quick Controls representation");
    std::printf("SKIP: no remote pages (plugin.toml remote_page)\n");
    return;
  }
  const std::string text(stream->getData(), static_cast<size_t>(stream->getSize()));
  require(text.rfind("<?xml", 0) == 0 && text.find("</vstXML>") != std::string::npos,
          "not a VST XML document");
  require(text.find("parameterID=\"") != std::string::npos, "no control on any page");
  if (hasPages)
  {
    require(text.find("<page name=\"Tone\">") != std::string::npos &&
                text.find("<page name=\"Envelope\">") != std::string::npos,
            "the Synth's pages are missing");
    require(text.find("<cell></cell>") != std::string::npos, "the Tone page's empty slots are missing");
  }
  std::printf("PASS: IXmlRepresentationController describes the remote pages\n");
}

int main(int argc, char **argv)
{
  try
  {
    require(argc == 2, "usage: vst3_wrapper <plugin.vst3>");
    std::string error;
    auto module = VST3::Hosting::Module::create(argv[1], error);
    require(module != nullptr, "cannot load " + std::string(argv[1]) + ": " + error);
    auto host = owned(new HostApplication());
    auto factory = module->getFactory();
    factory.setHostContext(host);
    VST3::UID cid;
    std::string name;
    bool found = false;
    for (auto &info : factory.classInfos())
      if (info.category() == kVstAudioEffectClass)
      {
        cid = info.ID();
        found = true;
        name = info.name();
        std::printf("%s\n", name.c_str());
        break;
      }
    require(found, "no audio effect class");

    const Check checks[] = {checkInterfaces,
                            checkShortTitles,
                            checkFunctionNames,
                            checkTrackInfo,
                            checkMidiMapping,
                            checkControllerReachesPlugin,
                            checkNoteExpression,
                            checkPitchBendThroughMidiMapping,
                            checkNoteExpressionOutput,
                            checkPresetLoadReachesHost,
                            checkEditorSizeOnAttach};
    for (const auto &check : checks) check(factory, cid, host);
    checkMidiOutput(factory, cid, host, name);
    checkParameterFinder(factory, cid, host, name);
    checkProgramChangeReachesPlugin(factory, cid, host, name);
    checkBusDefaults(factory, cid, host, name);
    checkBusSets(factory, cid, host, name);
    checkFewerBusses(factory, cid, host);
    checkSwitchedOffBusses(factory, cid, host);
    checkInputOnAnotherBussesOutput(factory, cid, host);
    checkPluginBusChange(factory, cid, host);
    checkParamRemap(factory, cid, host);
    checkPitchNames(factory, cid, host, name);
    checkNoteExpressionTypes(factory, cid, host);
    checkTailWhileInactive(factory, cid, host);
    checkSilenceFlags(factory, cid, host);
    checkBlockLongerThanPrepared(factory, cid, host);
    checkPluginMidiMap(factory, cid, host, name);
    checkUserPresetsInProgramList(factory, cid, host, name);
    checkKeyswitches(factory, cid, host);
    checkXmlRepresentation(factory, cid, host, name);
    std::printf("VST3 wrapper checks passed\n");
    return 0;
  }
  catch (const std::exception &e)
  {
    std::fprintf(stderr, "FAIL: %s\n", e.what());
    return 1;
  }
}
