// Studio Pro 8.1.2 on Windows queries latency after switching to offline mode
// and before reactivation, then renders without another query. Exercise that
// sequence and latency changes with the plugin's state and a VST3 SDK host.
// [Freqlab Nova] Also against the native VST3 build: its controller is a class of its
// own, and it tells the host of a latency change from its idle tick, after setActive
// returned, so the test runs the message loop until the notice comes. The latency is
// set through the plugin's own state, as in au_latency_restart.cpp: a plugin whose state
// has no "latency_frames" field (Nova Latency Probe's has) reports SKIP.
#include "public.sdk/source/vst/hosting/module.h"
#include "public.sdk/source/vst/hosting/hostclasses.h"
#include "public.sdk/source/common/memorystream.h"
#include "pluginterfaces/base/funknownimpl.h"
#include "pluginterfaces/vst/ivstcomponent.h"
#include "pluginterfaces/vst/ivstaudioprocessor.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"
#include "pluginterfaces/vst/ivstmessage.h"
#include "pluginterfaces/vst/vstspeaker.h"

#include <windows.h>

#include <chrono>
#include <cstdio>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

struct Handler : U::Implements<U::Directly<IComponentHandler>>
{
  int32 flags = 0;
  tresult PLUGIN_API beginEdit(ParamID) override { return kResultOk; }
  tresult PLUGIN_API performEdit(ParamID, ParamValue) override { return kResultOk; }
  tresult PLUGIN_API endEdit(ParamID) override { return kResultOk; }
  tresult PLUGIN_API restartComponent(int32 value) override
  {
    flags |= value;
    return kResultOk;
  }
};

static void require(bool condition, const char *message)
{
  if (!condition) throw std::runtime_error(message);
}

// [Freqlab Nova] Runs the message loop, as a host's UI thread does, until the plugin
// reports a latency change or a second passes.
static bool latencyNoticed(const Handler &handler)
{
  const auto end = std::chrono::steady_clock::now() + std::chrono::seconds(1);
  while (!(handler.flags & kLatencyChanged) && std::chrono::steady_clock::now() < end)
  {
    MSG message;
    while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE))
    {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  return (handler.flags & kLatencyChanged) != 0;
}

// [Freqlab Nova] The plugin's saved state, as JSON.
static std::string savedState(IComponent *component)
{
  MemoryStream stream;
  require(component->getState(&stream) == kResultOk, "state save failed");
  return std::string(stream.getData(), static_cast<size_t>(stream.getSize()));
}

static const std::string kLatencyKey = "\"latency_frames\":";

// [Freqlab Nova] Loads `saved` with its latency_frames value replaced by `frames`.
static void setLatency(IComponent *component, std::string saved, uint32 frames)
{
  const auto at = saved.find(kLatencyKey) + kLatencyKey.size();
  saved.replace(at, saved.find_first_of(",}", at) - at, std::to_string(frames));
  MemoryStream stream(saved.data(), static_cast<TSize>(saved.size()));
  require(component->setState(&stream) == kResultOk, "state load failed");
}

int main(int argc, char **argv)
{
  try
  {
    require(argc == 2, "usage: vst3_latency_cache <plugin.vst3>");
    std::string error;
    auto module = VST3::Hosting::Module::create(argv[1], error);
    if (!module) throw std::runtime_error(error);
    auto host = owned(new HostApplication());
    auto handler = owned(new Handler());
    auto &factory = module->getFactory();
    factory.setHostContext(host);
    // [Freqlab Nova] The processor class: the native build lists its controller too.
    const VST3::Hosting::ClassInfo *effect = nullptr;
    auto classes = factory.classInfos();
    for (auto &info : classes)
      if (info.category() == kVstAudioEffectClass)
      {
        effect = &info;
        break;
      }
    require(effect != nullptr, "no audio effect class");
    auto component = factory.createInstance<IComponent>(effect->ID());
    require(component && component->initialize(host) == kResultOk, "component initialization failed");
    const std::string saved = savedState(component);
    if (saved.find(kLatencyKey) == std::string::npos)
    {
      std::puts("SKIP: the plugin's state has no latency_frames field; latency cache not tested");
      component->terminate();
      return 0;
    }
    auto processor = U::cast<IAudioProcessor>(component);
    require(processor != nullptr, "the component is not an audio processor");
    // [Freqlab Nova] A controller of its own is created and connected, as hosts do.
    auto controller = U::cast<IEditController>(component);
    IPtr<IConnectionPoint> componentPoint;
    IPtr<IConnectionPoint> controllerPoint;
    if (!controller)
    {
      TUID controllerId{};
      require(component->getControllerClassId(controllerId) == kResultTrue, "no controller class");
      controller = factory.createInstance<IEditController>(VST3::UID::fromTUID(controllerId));
      require(controller && controller->initialize(host) == kResultOk,
              "controller initialization failed");
      componentPoint = U::cast<IConnectionPoint>(component);
      controllerPoint = U::cast<IConnectionPoint>(controller);
      require(componentPoint && controllerPoint, "the component and controller can't connect");
      componentPoint->connect(controllerPoint);
      controllerPoint->connect(componentPoint);
    }
    require(controller->setComponentHandler(handler) == kResultOk, "handler setup failed");
    // [Freqlab Nova] Stereo on every bus the plugin has (the latency probe has an aux
    // output besides its main one).
    std::vector<SpeakerArrangement> inputs(component->getBusCount(kAudio, kInput), SpeakerArr::kStereo);
    std::vector<SpeakerArrangement> outputs(component->getBusCount(kAudio, kOutput), SpeakerArr::kStereo);
    require(processor->setBusArrangements(inputs.data(), static_cast<int32>(inputs.size()), outputs.data(),
                                          static_cast<int32>(outputs.size())) == kResultOk,
            "stereo setup failed");
    require(component->activateBus(kAudio, kInput, 0, true) == kResultOk, "input activation failed");
    require(component->activateBus(kAudio, kOutput, 0, true) == kResultOk, "output activation failed");
    ProcessSetup setup{kRealtime, kSample32, 512, 44100.0};
    require(processor->setupProcessing(setup) == kResultOk, "realtime setup failed");

    // No value is known before the first activation. The host must be notified
    // once the plugin can provide its actual latency.
    setLatency(component, saved, 256);
    require(processor->getLatencySamples() == 0, "initial inactive latency is not zero");
    handler->flags = 0;
    require(component->setActive(true) == kResultOk, "first activation failed");
    require(latencyNoticed(*handler), "missing first latency notification");
    // The host never queried while active: deactivation must still retain 256.
    require(component->setActive(false) == kResultOk, "first deactivation failed");
    require(processor->getLatencySamples() == 256, "inactive latency was not cached on activation");
    setup.processMode = kOffline;
    if (processor->setupProcessing(setup) != kResultOk)
    {
      // [Freqlab Nova] A plugin that must run in real time may refuse offline processing
      // (the latency probe does, as a fixture for that flag): the inactive query and the
      // reactivation are then checked in real time.
      std::puts("NOTE: the plugin refused offline processing; the reactivation stays real-time");
      setup.processMode = kRealtime;
      require(processor->setupProcessing(setup) == kResultOk, "realtime setup failed");
    }
    require(processor->getLatencySamples() == 256, "offline setup lost cached latency");
    handler->flags = 0;
    require(component->setActive(true) == kResultOk, "offline activation failed");
    require(latencyNoticed(*handler), "missing latency notification after inactive query");
    require(processor->getLatencySamples() == 256, "offline active latency mismatch");

    require(component->setActive(false) == kResultOk, "offline deactivation failed");
    setLatency(component, saved, 4096);
    require(processor->getLatencySamples() == 256, "inactive query did not return the last known value");
    handler->flags = 0;
    require(component->setActive(true) == kResultOk, "changed-latency activation failed");
    require(latencyNoticed(*handler), "missing changed-latency notification");
    require(component->setActive(false) == kResultOk, "changed-latency deactivation failed");
    require(processor->getLatencySamples() == 4096, "updated latency was not cached");
    setLatency(component, saved, 0);
    require(component->setActive(true) == kResultOk, "zero-latency activation failed");
    require(processor->getLatencySamples() == 0, "zero-latency update failed");
    require(component->setActive(false) == kResultOk, "final deactivation failed");
    require(processor->getLatencySamples() == 0, "zero latency was not cached");

    require(controller->setComponentHandler(nullptr) == kResultOk, "handler removal failed");
    if (controllerPoint)
    {
      componentPoint->disconnect(controllerPoint);
      controllerPoint->disconnect(componentPoint);
      require(controller->terminate() == kResultOk, "controller termination failed");
    }
    require(component->terminate() == kResultOk, "component termination failed");
    std::puts("VST3 latency cache regression passed");
    return 0;
  }
  catch (const std::exception &e)
  {
    std::fprintf(stderr, "FAIL: %s\n", e.what());
    return 1;
  }
}
