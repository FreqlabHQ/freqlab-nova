// Freqlab Nova: a C ABI over the VST3 SDK's hosting helpers, for nova_plugin_host.
//
// Loads a .vst3 module, creates a component and its edit controller (one object or two;
// two are connected through IConnectionPoint, as the VST3 SDK's hosting documentation
// asks), and drives them. Processing reuses event lists and parameter-change queues sized
// at activation (FixedParameterChanges), so the audio thread doesn't allocate. What the
// plugin tells its host (restart flags, dirty state, edits from its editor, resize
// requests) is recorded here and polled from Rust on the main thread.
//
// Two rules hold across the C ABI at the end of this file. Nothing unwinds out of it:
// every function is noexcept, so an exception (a plugin's, the SDK's, a failed
// allocation) ends the process there instead of unwinding into Rust. And text a plugin
// wrote or will read crosses as UTF-16 in fields the size of VST3's own (String128); Rust
// converts both ways, so no conversion here can read past a field a plugin filled to its
// end or throw on a lone surrogate.

#include "public.sdk/source/vst/hosting/module.h"
#include "public.sdk/source/vst/hosting/hostclasses.h"
#include "public.sdk/source/vst/hosting/eventlist.h"
#include "public.sdk/source/common/memorystream.h"
#include "public.sdk/source/vst/vstpresetfile.h"
#include "pluginterfaces/base/funknownimpl.h"
#include "pluginterfaces/gui/iplugview.h"
#include "pluginterfaces/gui/iplugviewcontentscalesupport.h"
#include "pluginterfaces/vst/ivstaudioprocessor.h"
#include "pluginterfaces/vst/ivstchannelcontextinfo.h"
#include "pluginterfaces/vst/ivstcomponent.h"
#include "pluginterfaces/vst/ivstcontextmenu.h"
#include "pluginterfaces/vst/ivsteditcontroller.h"
#include "pluginterfaces/vst/ivstevents.h"
#include "pluginterfaces/vst/ivstmessage.h"
#include "pluginterfaces/vst/ivstmidicontrollers.h"
#include "pluginterfaces/vst/ivstparameterchanges.h"
#include "pluginterfaces/vst/ivstprocesscontext.h"
#include "pluginterfaces/vst/ivstunits.h"

#include <algorithm>
#include <atomic>
#if SMTG_OS_LINUX
#include <poll.h>
#include <time.h>
#endif
#include <cstdint>
#include <cstring>
#include <exception>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

using namespace Steinberg;
using namespace Steinberg::Vst;

namespace {

void copyText(char *to, size_t size, const std::string &from)
{
  if (size == 0) return;
  size_t length = from.size() < size - 1 ? from.size() : size - 1;
  std::memcpy(to, from.data(), length);
  to[length] = 0;
}

void setError(char *error, int32_t size, const std::string &message)
{
  if (error && size > 0) copyText(error, static_cast<size_t>(size), message);
}

// A String128 as the ABI carries it: 128 UTF-16 units, the same bytes.
using NovaVst3Text = uint16_t[128];
static_assert(sizeof(NovaVst3Text) == sizeof(String128), "a String128 is 128 UTF-16 units");

// What a plugin wrote, whole: terminated or not, Rust reads no further than the field.
void copyOut(NovaVst3Text to, const String128 from)
{
  std::memcpy(to, from, sizeof(String128));
}

// Text for a plugin, which reads to the terminator: one is always there.
void copyIn(String128 to, const NovaVst3Text from)
{
  std::memcpy(to, from, sizeof(String128));
  to[127] = 0;
}

class NovaHostApplication : public HostApplication
{
public:
  tresult PLUGIN_API getName(String128 name) override
  {
    static const char16_t kName[] = u"Nova Host";
    std::memcpy(name, kName, sizeof(kName));
    return kResultTrue;
  }
};

// NovaVst3Event::kind, numbered as in vst3::ffi.
constexpr int32_t kEventNoteOn = 0;
constexpr int32_t kEventNoteOff = 1;
constexpr int32_t kEventPolyPressure = 2;
constexpr int32_t kEventSysEx = 3;
constexpr int32_t kEventNoteExpression = 4;
// Out only: a legacy MIDI CC event as MIDI 1.0 bytes packed into note_id (status |
// data1 << 8 | data2 << 16).
constexpr int32_t kEventLegacyMidi = 5;

// NovaVst3Transport::valid bits, as in vst3::ffi.
constexpr uint32_t kTransportTempo = 1;
constexpr uint32_t kTransportBeats = 2;
constexpr uint32_t kTransportTimeSignature = 4;
constexpr uint32_t kTransportBar = 8;
constexpr uint32_t kTransportLoop = 16;
constexpr uint32_t kTransportSamples = 32;

// Edit::kind, as nova_vst3_pop_edit hands it to vst3::ffi.
constexpr int32_t kEditValue = 0;
constexpr int32_t kEditBegin = 1;
constexpr int32_t kEditEnd = 2;

// Edits held for the host's next poll; past this a plugin's edits are dropped.
constexpr size_t kMaxPendingEdits = 4096;

struct Edit
{
  ParamID id;
  double value;
  int32_t kind;
};

struct MenuAction
{
  int32 tag;
  bool hasParam;
  ParamID param;
};

class HostMenu;

class Handler : public U::Implements<U::Directly<IComponentHandler, IComponentHandler2, IComponentHandler3, IUnitHandler>>
{
public:
  std::atomic<int32> restartFlags{0};
  std::atomic<bool> dirty{false};
  // A program list changed (IUnitHandler): its names, or the keys' names its programs give.
  std::atomic<bool> programListChanged{false};
  std::mutex mutex;
  std::vector<Edit> edits;
  // The host's own context-menu items (set by the application), put in every menu a
  // plugin asks for; the menu the plugin popped up, until the application acts on it or
  // closes it; host items chosen from it.
  std::vector<IContextMenuItem> hostItems;
  IPtr<HostMenu> popupMenu;
  bool popupPending = false;
  bool popupHasParam = false;
  ParamID popupParam = 0;
  int32 popupX = 0;
  int32 popupY = 0;
  std::vector<MenuAction> menuActions;

  void push(Edit edit)
  {
    std::lock_guard<std::mutex> lock(mutex);
    if (edits.size() < kMaxPendingEdits) edits.push_back(edit);
  }
  tresult PLUGIN_API beginEdit(ParamID id) override
  {
    push({id, 0.0, kEditBegin});
    return kResultOk;
  }
  tresult PLUGIN_API performEdit(ParamID id, ParamValue value) override
  {
    push({id, value, kEditValue});
    return kResultOk;
  }
  tresult PLUGIN_API endEdit(ParamID id) override
  {
    push({id, 0.0, kEditEnd});
    return kResultOk;
  }
  tresult PLUGIN_API restartComponent(int32 flags) override
  {
    restartFlags.fetch_or(flags);
    return kResultOk;
  }
  tresult PLUGIN_API setDirty(TBool state) override
  {
    if (state) dirty = true;
    return kResultOk;
  }
  tresult PLUGIN_API requestOpenEditor(FIDString) override { return kResultFalse; }
  tresult PLUGIN_API startGroupEdit() override { return kResultOk; }
  tresult PLUGIN_API finishGroupEdit() override { return kResultOk; }
  IContextMenu *PLUGIN_API createContextMenu(IPlugView *view, const ParamID *paramID) override;
  tresult PLUGIN_API notifyUnitSelection(UnitID) override { return kResultOk; }
  tresult PLUGIN_API notifyProgramListChange(ProgramListID, int32) override
  {
    programListChanged = true;
    return kResultOk;
  }
};

// What a host item of a menu does when chosen: the application hears about it from poll.
class HostTarget : public U::Implements<U::Directly<IContextMenuTarget>>
{
public:
  HostTarget(Handler *handler, bool hasParam, ParamID param) : handler(handler), hasParam(hasParam), param(param) {}
  tresult PLUGIN_API executeMenuItem(int32 tag) override
  {
    if (handler->menuActions.size() < 256) handler->menuActions.push_back({tag, hasParam, param});
    return kResultTrue;
  }

private:
  IPtr<Handler> handler;
  bool hasParam;
  ParamID param;
};

// The context menu the host makes for a plugin (IComponentHandler3::createContextMenu):
// the host's items first, then whatever the plugin adds. Popping it up hands it to the
// application (through poll), which shows it and runs the chosen item later; VST3 lets
// popup return before the choice, and the menu (and the plugin's targets) stay alive here
// until then.
class HostMenu : public U::Implements<U::Directly<IContextMenu>>
{
public:
  struct Entry
  {
    Item item;
    IPtr<IContextMenuTarget> target;
  };
  std::vector<Entry> entries;
  bool hasParam;
  ParamID param;

  HostMenu(Handler *handler, bool hasParam, ParamID param) : hasParam(hasParam), param(param), handler(handler)
  {
    auto target = owned(new HostTarget(handler, hasParam, param));
    for (const auto &item : handler->hostItems) entries.push_back({item, target});
  }
  int32 PLUGIN_API getItemCount() override { return static_cast<int32>(entries.size()); }
  tresult PLUGIN_API getItem(int32 index, Item &item, IContextMenuTarget **target) override
  {
    if (index < 0 || index >= static_cast<int32>(entries.size())) return kInvalidArgument;
    item = entries[static_cast<size_t>(index)].item;
    // The target goes out without a reference added: the interface doesn't say whether
    // to add one, plugins don't release it, and the VST3 host most of them are tested in
    // adds none either.
    if (target) *target = entries[static_cast<size_t>(index)].target;
    return kResultOk;
  }
  tresult PLUGIN_API addItem(const Item &item, IContextMenuTarget *target) override
  {
    if (entries.size() >= 1024) return kResultFalse;
    entries.push_back({item, target});
    return kResultOk;
  }
  tresult PLUGIN_API removeItem(const Item &item, IContextMenuTarget *target) override
  {
    for (auto it = entries.begin(); it != entries.end(); ++it)
    {
      if (it->item.tag == item.tag && it->target.get() == target)
      {
        entries.erase(it);
        return kResultOk;
      }
    }
    return kResultFalse;
  }
  tresult PLUGIN_API popup(UCoord x, UCoord y) override
  {
    handler->popupMenu = this;
    handler->popupPending = true;
    handler->popupHasParam = hasParam;
    handler->popupParam = param;
    handler->popupX = x;
    handler->popupY = y;
    return kResultOk;
  }

private:
  IPtr<Handler> handler;
};

IContextMenu *PLUGIN_API Handler::createContextMenu(IPlugView *, const ParamID *paramID)
{
  // Returned with the one reference the plugin releases.
  return new HostMenu(this, paramID != nullptr, paramID ? *paramID : 0);
}

#if SMTG_OS_LINUX
// Linux: the frame is also the host's run loop (Steinberg::Linux::IRunLoop), the only main
// thread a VST3 editor gets there. The plugin's descriptors and timers are serviced by
// `nova_vst3_run_loop`, which `Vst3Instance::poll` calls.
class Frame : public U::Implements<U::Directly<IPlugFrame, Linux::IRunLoop>>
#else
class Frame : public U::Implements<U::Directly<IPlugFrame>>
#endif
{
public:
  std::atomic<int64_t> request{-1};
  // The size the view was last given, and whether it is being given one now: a plugin that
  // answers onSize with resizeView for the same size isn't sized again (and again).
  ViewRect given{};
  bool inOnSize = false;

  tresult PLUGIN_API resizeView(IPlugView *view, ViewRect *size) override
  {
    if (!view || !size) return kInvalidArgument;
    request = (static_cast<int64_t>(size->getWidth()) << 32) | static_cast<uint32_t>(size->getHeight());
    bool same = size->getWidth() == given.getWidth() && size->getHeight() == given.getHeight();
    if (!(inOnSize && same)) give(view, *size);
    return kResultTrue;
  }

  // Gives the view `rect` (IPlugView::onSize), guarded against a plugin resizing itself
  // from inside the call.
  tresult give(IPlugView *view, ViewRect rect)
  {
    bool outer = !inOnSize;
    inOnSize = true;
    given = rect;
    tresult result = view->onSize(&rect);
    if (outer) inOnSize = false;
    return result;
  }

#if SMTG_OS_LINUX
  tresult PLUGIN_API registerEventHandler(Linux::IEventHandler *handler, Linux::FileDescriptor fd) override
  {
    if (!handler) return kInvalidArgument;
    eventHandlers.push_back({IPtr<Linux::IEventHandler>(handler), fd});
    return kResultTrue;
  }

  tresult PLUGIN_API unregisterEventHandler(Linux::IEventHandler *handler) override
  {
    auto end = std::remove_if(eventHandlers.begin(), eventHandlers.end(),
                              [handler](const EventEntry &entry) { return entry.handler.get() == handler; });
    if (end == eventHandlers.end()) return kInvalidArgument;
    eventHandlers.erase(end, eventHandlers.end());
    return kResultTrue;
  }

  tresult PLUGIN_API registerTimer(Linux::ITimerHandler *handler, Linux::TimerInterval milliseconds) override
  {
    if (!handler || milliseconds == 0) return kInvalidArgument;
    timers.push_back({IPtr<Linux::ITimerHandler>(handler), milliseconds, now() + milliseconds});
    return kResultTrue;
  }

  tresult PLUGIN_API unregisterTimer(Linux::ITimerHandler *handler) override
  {
    auto end = std::remove_if(timers.begin(), timers.end(),
                              [handler](const TimerEntry &entry) { return entry.handler.get() == handler; });
    if (end == timers.end()) return kInvalidArgument;
    timers.erase(end, timers.end());
    return kResultTrue;
  }

  // Calls the handlers whose descriptors are ready and the timers that are due. Works on
  // copies: a handler may register or unregister others while it runs.
  void run()
  {
    std::vector<EventEntry> handlers = eventHandlers;
    if (!handlers.empty())
    {
      std::vector<pollfd> fds;
      for (const auto &entry : handlers) fds.push_back({entry.fd, POLLIN, 0});
      if (::poll(fds.data(), fds.size(), 0) > 0)
      {
        for (size_t i = 0; i < fds.size(); ++i)
          if (fds[i].revents & (POLLIN | POLLERR | POLLHUP)) handlers[i].handler->onFDIsSet(handlers[i].fd);
      }
    }
    uint64_t at = now();
    std::vector<TimerEntry> due;
    for (auto &timer : timers)
    {
      if (timer.due <= at)
      {
        timer.due = at + timer.interval;
        due.push_back(timer);
      }
    }
    for (const auto &timer : due) timer.handler->onTimer();
  }

private:
  struct EventEntry
  {
    IPtr<Linux::IEventHandler> handler;
    Linux::FileDescriptor fd;
  };
  struct TimerEntry
  {
    IPtr<Linux::ITimerHandler> handler;
    Linux::TimerInterval interval;
    uint64_t due;
  };
  std::vector<EventEntry> eventHandlers;
  std::vector<TimerEntry> timers;

  static uint64_t now()
  {
    timespec time{};
    clock_gettime(CLOCK_MONOTONIC, &time);
    return static_cast<uint64_t>(time.tv_sec) * 1000 + static_cast<uint64_t>(time.tv_nsec) / 1000000;
  }
#endif
};

} // namespace

extern "C" {

// One parameter's changes within a block, in storage reserved at activation: a point that
// doesn't fit is refused. The SDK's hosting ParameterValueQueue grows its vector past a
// handful of points, on the audio thread (dense automation and a MIDI controller stream
// both get there).
class FixedValueQueue : public U::ImplementsNonDestroyable<U::Directly<IParamValueQueue>>
{
public:
  static constexpr size_t kPoints = 32;

  FixedValueQueue() { points.reserve(kPoints); }

  void reset(ParamID newId)
  {
    id = newId;
    points.clear();
  }

  ParamID PLUGIN_API getParameterId() override { return id; }
  int32 PLUGIN_API getPointCount() override { return static_cast<int32>(points.size()); }

  tresult PLUGIN_API getPoint(int32 index, int32 &sampleOffset, ParamValue &value) override
  {
    if (index < 0 || index >= static_cast<int32>(points.size())) return kResultFalse;
    sampleOffset = points[index].offset;
    value = points[index].value;
    return kResultTrue;
  }

  // Points stay sorted by offset; a second point at an offset replaces the first.
  tresult PLUGIN_API addPoint(int32 sampleOffset, ParamValue value, int32 &index) override
  {
    size_t at = points.size();
    for (size_t i = 0; i < points.size(); ++i)
    {
      if (points[i].offset == sampleOffset)
      {
        points[i].value = value;
        index = static_cast<int32>(i);
        return kResultTrue;
      }
      if (points[i].offset > sampleOffset)
      {
        at = i;
        break;
      }
    }
    if (points.size() == kPoints) return kResultFalse;
    // Within the reserved capacity: no allocation.
    points.insert(points.begin() + static_cast<std::ptrdiff_t>(at), Point{sampleOffset, value});
    index = static_cast<int32>(at);
    return kResultTrue;
  }

private:
  struct Point
  {
    int32 offset;
    ParamValue value;
  };
  ParamID id = kNoParamId;
  std::vector<Point> points;
};

// A block's parameter changes, one FixedValueQueue per parameter, all made at activation:
// a change to more parameters than there are queues is refused (the SDK's hosting
// ParameterChanges allocates another queue instead).
class FixedParameterChanges : public U::ImplementsNonDestroyable<U::Directly<IParameterChanges>>
{
public:
  // Queues made at most, whatever parameter count a plugin reports.
  static constexpr int32 kMaxQueues = 16384;

  // Main thread, inactive.
  void setMaxParameters(int32 count)
  {
    queues = std::vector<FixedValueQueue>(static_cast<size_t>(std::clamp(count, 0, kMaxQueues)));
    used = 0;
  }

  void clearQueue() { used = 0; }

  int32 PLUGIN_API getParameterCount() override { return used; }

  IParamValueQueue *PLUGIN_API getParameterData(int32 index) override
  {
    return index >= 0 && index < used ? &queues[static_cast<size_t>(index)] : nullptr;
  }

  IParamValueQueue *PLUGIN_API addParameterData(const ParamID &id, int32 &index) override
  {
    for (int32 i = 0; i < used; ++i)
      if (queues[static_cast<size_t>(i)].getParameterId() == id)
      {
        index = i;
        return &queues[static_cast<size_t>(i)];
      }
    if (used == static_cast<int32>(queues.size())) return nullptr;
    auto &queue = queues[static_cast<size_t>(used)];
    queue.reset(id);
    index = used++;
    return &queue;
  }

private:
  std::vector<FixedValueQueue> queues;
  int32 used = 0;
};

struct NovaVst3Module
{
  VST3::Hosting::Module::Ptr module;
  std::vector<VST3::Hosting::ClassInfo> classes;
  std::string factoryVendor;
};

struct NovaVst3ClassInfo
{
  uint8_t cid[16];
  char name[256];
  char vendor[256];
  char version[64];
  char subcategories[256];
  char sdk_version[64];
};

struct NovaVst3BusInfo
{
  int32_t channels;
  NovaVst3Text name;
  bool is_main;
  bool default_active;
  bool active;
};

struct NovaVst3Unit
{
  int32_t id;
  int32_t parent;
  int32_t program_list;
  NovaVst3Text name;
};

struct NovaVst3ProgramList
{
  int32_t id;
  int32_t count;
  NovaVst3Text name;
};

struct NovaVst3MenuItem
{
  NovaVst3Text name;
  int32_t tag;
  int32_t flags;
};

struct NovaVst3ParamInfo
{
  uint32_t id;
  NovaVst3Text title;
  NovaVst3Text short_title;
  NovaVst3Text units;
  int32_t step_count;
  double default_normalized;
  int32_t unit_id;
  int32_t flags;
};

struct NovaVst3Buffer
{
  int32_t channels;
  void **data;
};

struct NovaVst3Event
{
  int32_t kind; // kEvent*
  int32_t offset;
  int16_t channel;
  int16_t pitch;
  float velocity;
  int32_t note_id;
  uint32_t expression;
  double value;
  const uint8_t *bytes;
  uint32_t size;
  int32_t bus;
};

struct NovaVst3ParamPoint
{
  uint32_t id;
  int32_t offset;
  double value;
};

struct NovaVst3Transport
{
  int32_t playing;
  int32_t recording;
  int32_t looping;
  double tempo;
  double beats;
  double bar_start;
  double loop_start;
  double loop_end;
  int32_t numerator;
  int32_t denominator;
  uint32_t valid; // kTransport* bits
  int64_t project_samples;
};

struct NovaVst3Process
{
  int32_t frames;
  int64_t sample_time;
  double sample_rate;
  int32_t num_inputs;
  NovaVst3Buffer *inputs;
  int32_t num_outputs;
  NovaVst3Buffer *outputs;
  const NovaVst3Event *events;
  int32_t event_count;
  const NovaVst3ParamPoint *params;
  int32_t param_count;
  const NovaVst3Transport *transport;
  NovaVst3Event *out_events;
  int32_t out_event_capacity;
  int32_t out_event_count;
  NovaVst3ParamPoint *out_params;
  int32_t out_param_capacity;
  int32_t out_param_count;
};

struct NovaVst3Plugin
{
  VST3::Hosting::Module::Ptr module;
  IPtr<NovaHostApplication> host;
  IPtr<IComponent> component;
  IPtr<IAudioProcessor> processor;
  IPtr<IEditController> controller;
  IPtr<IConnectionPoint> componentPoint;
  IPtr<IConnectionPoint> controllerPoint;
  bool separateController = false;
  IPtr<Handler> handler;
  IPtr<Frame> frame;
  IPtr<IPlugView> view;
  // The display scale for the editor (IPlugViewContentScaleSupport), 0 until the host
  // gives one; and whether the view is being given it now.
  float contentScale = 0.f;
  bool scaling = false;
  bool active = false;
  bool processing = false;
  int32 sampleSize = kSample32;
  EventList inputEvents{1024};
  EventList outputEvents{1024};
  FixedParameterChanges inputChanges;
  FixedParameterChanges outputChanges;
  ProcessContext context{};
  std::vector<AudioBusBuffers> inputBuses;
  std::vector<AudioBusBuffers> outputBuses;
  // Bus activation the host asked for, [media][direction][index] (all on by default).
  std::vector<bool> busActive[2][2];
  // Buffers for buses switched off, [direction][bus][channel], when activation asked for
  // them: such a bus then keeps its channel count and gets buffers of its own (silent
  // inputs, discarded outputs) instead of none (quirk `SWITCHED_OFF_BUSES_GET_BUFFERS`).
  std::vector<std::vector<std::vector<double>>> offStore[2];
  std::vector<std::vector<void *>> offPointers[2];
  int32 maxBlock = 0;
};

NovaVst3Module *nova_vst3_module_load(const char *path, char *error, int32_t error_size) noexcept
{
  // The SDK's loader and class list throw (its own string conversion does, on a class
  // name that isn't UTF-16): such a module is refused, not fatal.
  try
  {
    std::string message;
    auto module = VST3::Hosting::Module::create(path, message);
    if (!module)
    {
      setError(error, error_size, message.empty() ? "not a VST3 module" : message);
      return nullptr;
    }
    auto result = std::make_unique<NovaVst3Module>();
    result->module = module;
    result->factoryVendor = module->getFactory().info().vendor();
    for (auto &info : module->getFactory().classInfos())
      if (info.category() == kVstAudioEffectClass) result->classes.push_back(info);
    return result.release();
  }
  catch (const std::exception &thrown)
  {
    setError(error, error_size, std::string("the module's factory couldn't be read: ") + thrown.what());
  }
  catch (...)
  {
    setError(error, error_size, "the module's factory couldn't be read");
  }
  return nullptr;
}

void nova_vst3_module_free(NovaVst3Module *module) noexcept
{
  delete module;
}

int32_t nova_vst3_class_count(NovaVst3Module *module) noexcept
{
  return static_cast<int32_t>(module->classes.size());
}

bool nova_vst3_class_info(NovaVst3Module *module, int32_t index, NovaVst3ClassInfo *out) noexcept
{
  if (index < 0 || index >= static_cast<int32_t>(module->classes.size())) return false;
  const auto &info = module->classes[static_cast<size_t>(index)];
  std::memcpy(out->cid, info.ID().data(), 16);
  copyText(out->name, sizeof(out->name), info.name());
  copyText(out->vendor, sizeof(out->vendor), info.vendor().empty() ? module->factoryVendor : info.vendor());
  copyText(out->version, sizeof(out->version), info.version());
  copyText(out->subcategories, sizeof(out->subcategories), info.subCategoriesString());
  copyText(out->sdk_version, sizeof(out->sdk_version), info.sdkVersion());
  return true;
}

void nova_vst3_destroy(NovaVst3Plugin *plugin) noexcept;

NovaVst3Plugin *nova_vst3_create(NovaVst3Module *module, const uint8_t *cid, char *error, int32_t error_size) noexcept
{
  auto plugin = new NovaVst3Plugin();
  plugin->module = module->module;
  plugin->host = owned(new NovaHostApplication());
  plugin->handler = owned(new Handler());
  plugin->frame = owned(new Frame());
  auto &factory = module->module->getFactory();
  VST3::UID uid = VST3::UID::fromTUID(reinterpret_cast<const char *>(cid));
  plugin->component = factory.createInstance<IComponent>(uid);
  if (!plugin->component || plugin->component->initialize(plugin->host) != kResultOk)
  {
    setError(error, error_size, "the component couldn't be created or initialised");
    plugin->component = nullptr;
    delete plugin;
    return nullptr;
  }
  plugin->processor = U::cast<IAudioProcessor>(plugin->component);
  if (!plugin->processor)
  {
    setError(error, error_size, "the component has no audio processor");
    nova_vst3_destroy(plugin);
    return nullptr;
  }
  plugin->controller = U::cast<IEditController>(plugin->component);
  if (!plugin->controller)
  {
    TUID controllerId;
    if (plugin->component->getControllerClassId(controllerId) == kResultTrue)
    {
      plugin->controller = factory.createInstance<IEditController>(VST3::UID::fromTUID(controllerId));
      if (plugin->controller && plugin->controller->initialize(plugin->host) == kResultOk)
      {
        plugin->separateController = true;
        plugin->componentPoint = U::cast<IConnectionPoint>(plugin->component);
        plugin->controllerPoint = U::cast<IConnectionPoint>(plugin->controller);
        if (plugin->componentPoint && plugin->controllerPoint)
        {
          plugin->componentPoint->connect(plugin->controllerPoint);
          plugin->controllerPoint->connect(plugin->componentPoint);
        }
      }
      else
      {
        plugin->controller = nullptr;
      }
    }
  }
  if (!plugin->controller)
  {
    setError(error, error_size, "the plugin has no edit controller");
    nova_vst3_destroy(plugin);
    return nullptr;
  }
  plugin->controller->setComponentHandler(plugin->handler);
  for (int media = 0; media < 2; ++media)
    for (int direction = 0; direction < 2; ++direction)
      plugin->busActive[media][direction].assign(
          static_cast<size_t>(plugin->component->getBusCount(media == 0 ? kAudio : kEvent,
                                                             direction == 0 ? kInput : kOutput)),
          true);
  if (plugin->separateController)
  {
    // The controller learns the component's state, as at load.
    MemoryStream stream;
    if (plugin->component->getState(&stream) == kResultOk)
    {
      stream.seek(0, IBStream::kIBSeekSet, nullptr);
      plugin->controller->setComponentState(&stream);
    }
  }
  return plugin;
}

void nova_vst3_destroy(NovaVst3Plugin *plugin) noexcept
{
  if (!plugin) return;
  if (plugin->view)
  {
    plugin->view->setFrame(nullptr);
    plugin->view->removed();
    plugin->view = nullptr;
  }
  if (plugin->active)
  {
    if (plugin->processing) plugin->processor->setProcessing(false);
    plugin->component->setActive(false);
  }
  if (plugin->handler) plugin->handler->popupMenu = nullptr; // breaks the menu's cycle
  if (plugin->controller) plugin->controller->setComponentHandler(nullptr);
  if (plugin->componentPoint && plugin->controllerPoint)
  {
    plugin->componentPoint->disconnect(plugin->controllerPoint);
    plugin->controllerPoint->disconnect(plugin->componentPoint);
  }
  if (plugin->separateController && plugin->controller) plugin->controller->terminate();
  plugin->controller = nullptr;
  plugin->processor = nullptr;
  if (plugin->component) plugin->component->terminate();
  plugin->component = nullptr;
  delete plugin;
}

int32_t nova_vst3_bus_count(NovaVst3Plugin *plugin, int32_t media, int32_t direction) noexcept
{
  return plugin->component->getBusCount(media == 0 ? kAudio : kEvent, direction == 0 ? kInput : kOutput);
}

bool nova_vst3_bus_info(NovaVst3Plugin *plugin, int32_t media, int32_t direction, int32_t index, NovaVst3BusInfo *out) noexcept
{
  BusInfo info{};
  if (plugin->component->getBusInfo(media == 0 ? kAudio : kEvent, direction == 0 ? kInput : kOutput, index, info) !=
      kResultOk)
    return false;
  out->channels = info.channelCount;
  copyOut(out->name, info.name);
  out->is_main = info.busType == kMain;
  out->default_active = (info.flags & BusInfo::kDefaultActive) != 0;
  const auto &active = plugin->busActive[media == 0 ? 0 : 1][direction == 0 ? 0 : 1];
  out->active = index >= 0 && static_cast<size_t>(index) < active.size() && active[static_cast<size_t>(index)];
  return true;
}

// Switches a bus on or off (while inactive): IComponent::activateBus is how a VST3 host
// leaves a bus out of its layout. Activation and processing follow it.
bool nova_vst3_set_bus_active(NovaVst3Plugin *plugin, int32_t media, int32_t direction, int32_t index, bool active) noexcept
{
  if (plugin->active) return false;
  auto &state = plugin->busActive[media == 0 ? 0 : 1][direction == 0 ? 0 : 1];
  if (index < 0 || static_cast<size_t>(index) >= state.size()) return false;
  state[static_cast<size_t>(index)] = active;
  return true;
}

bool nova_vst3_set_arrangements(NovaVst3Plugin *plugin, const uint64_t *inputs, int32_t input_count,
                                const uint64_t *outputs, int32_t output_count) noexcept
{
  std::vector<SpeakerArrangement> in(inputs, inputs + input_count);
  std::vector<SpeakerArrangement> out(outputs, outputs + output_count);
  return plugin->processor->setBusArrangements(in.data(), input_count, out.data(), output_count) == kResultTrue;
}

bool nova_vst3_get_arrangement(NovaVst3Plugin *plugin, int32_t direction, int32_t index, uint64_t *out) noexcept
{
  SpeakerArrangement arrangement = 0;
  if (plugin->processor->getBusArrangement(direction == 0 ? kInput : kOutput, index, arrangement) != kResultTrue)
    return false;
  *out = arrangement;
  return true;
}

int32_t nova_vst3_param_count(NovaVst3Plugin *plugin) noexcept
{
  return plugin->controller->getParameterCount();
}

bool nova_vst3_param_info(NovaVst3Plugin *plugin, int32_t index, NovaVst3ParamInfo *out) noexcept
{
  ParameterInfo info{};
  if (plugin->controller->getParameterInfo(index, info) != kResultOk) return false;
  out->id = info.id;
  copyOut(out->title, info.title);
  copyOut(out->short_title, info.shortTitle);
  copyOut(out->units, info.units);
  out->step_count = info.stepCount;
  out->default_normalized = info.defaultNormalizedValue;
  out->unit_id = info.unitId;
  out->flags = info.flags;
  return true;
}

double nova_vst3_param_get(NovaVst3Plugin *plugin, uint32_t id) noexcept
{
  return plugin->controller->getParamNormalized(id);
}

bool nova_vst3_param_set(NovaVst3Plugin *plugin, uint32_t id, double value) noexcept
{
  return plugin->controller->setParamNormalized(id, value) == kResultOk;
}

bool nova_vst3_param_to_text(NovaVst3Plugin *plugin, uint32_t id, double value, NovaVst3Text out) noexcept
{
  String128 text{};
  if (plugin->controller->getParamStringByValue(id, value, text) != kResultOk) return false;
  copyOut(out, text);
  return true;
}

bool nova_vst3_param_from_text(NovaVst3Plugin *plugin, uint32_t id, const NovaVst3Text text, double *out) noexcept
{
  String128 wide{};
  copyIn(wide, text);
  ParamValue value = 0;
  if (plugin->controller->getParamValueByString(id, wide, value) != kResultOk) return false;
  *out = value;
  return true;
}

double nova_vst3_param_to_plain(NovaVst3Plugin *plugin, uint32_t id, double normalized) noexcept
{
  return plugin->controller->normalizedParamToPlain(id, normalized);
}

double nova_vst3_param_to_normalized(NovaVst3Plugin *plugin, uint32_t id, double plain) noexcept
{
  return plugin->controller->plainParamToNormalized(id, plain);
}

typedef void (*NovaVst3Write)(void *context, const void *data, int64_t size);

static bool writeStream(MemoryStream &stream, NovaVst3Write write, void *context)
{
  int64 size = 0;
  stream.seek(0, IBStream::kIBSeekEnd, &size);
  write(context, stream.getData(), size);
  return true;
}

bool nova_vst3_save_component(NovaVst3Plugin *plugin, NovaVst3Write write, void *context) noexcept
{
  MemoryStream stream;
  if (plugin->component->getState(&stream) != kResultOk) return false;
  return writeStream(stream, write, context);
}

bool nova_vst3_save_controller(NovaVst3Plugin *plugin, NovaVst3Write write, void *context) noexcept
{
  MemoryStream stream;
  if (plugin->controller->getState(&stream) != kResultOk) return false;
  return writeStream(stream, write, context);
}

bool nova_vst3_load(NovaVst3Plugin *plugin, const uint8_t *component, int64_t component_size,
                    const uint8_t *controller, int64_t controller_size) noexcept
{
  MemoryStream componentStream(const_cast<uint8_t *>(component), component_size);
  if (plugin->component->setState(&componentStream) != kResultOk) return false;
  MemoryStream forController(const_cast<uint8_t *>(component), component_size);
  plugin->controller->setComponentState(&forController);
  if (controller && controller_size > 0)
  {
    MemoryStream controllerStream(const_cast<uint8_t *>(controller), controller_size);
    plugin->controller->setState(&controllerStream);
  }
  return true;
}

// A .vstpreset file through the SDK's own reader: the file's class ID must be `cid`, the
// component gets the `Comp` chunk, the controller the component state and then the `Cont`
// chunk when there is one.
bool nova_vst3_load_preset(NovaVst3Plugin *plugin, const uint8_t *cid, const uint8_t *bytes, int64_t size) noexcept
{
  MemoryStream stream(const_cast<uint8_t *>(bytes), size);
  FUID classId = FUID::fromTUID(reinterpret_cast<const char *>(cid));
  return PresetFile::loadPreset(&stream, classId, plugin->component, plugin->controller);
}

bool nova_vst3_supports_double(NovaVst3Plugin *plugin) noexcept
{
  return plugin->processor->canProcessSampleSize(kSample64) == kResultTrue;
}

// `off_bus_buffers`: whether buses switched off get buffers of their own, which is
// nova_plugin_host's quirk `SWITCHED_OFF_BUSES_GET_BUFFERS` (src/quirks.rs). `offline`:
// the process mode `setupProcessing` gets, offline or realtime.
bool nova_vst3_activate(NovaVst3Plugin *plugin, double sample_rate, int32_t max_block, bool double_precision,
                        bool off_bus_buffers, bool offline) noexcept
{
  if (plugin->active) return false;
  plugin->sampleSize = double_precision ? kSample64 : kSample32;
  for (int media = 0; media < 2; ++media)
    for (int direction = 0; direction < 2; ++direction)
    {
      const auto &state = plugin->busActive[media][direction];
      for (size_t i = 0; i < state.size(); ++i)
        plugin->component->activateBus(media == 0 ? kAudio : kEvent, direction == 0 ? kInput : kOutput,
                                       static_cast<int32>(i), state[i]);
    }
  ProcessSetup setup{offline ? kOffline : kRealtime, plugin->sampleSize, max_block, sample_rate};
  if (plugin->processor->setupProcessing(setup) != kResultOk) return false;
  int32 params = plugin->controller->getParameterCount();
  plugin->inputChanges.setMaxParameters(params + 64);
  plugin->outputChanges.setMaxParameters(params + 64);
  plugin->maxBlock = max_block;
  for (int direction = 0; direction < 2; ++direction)
  {
    const auto &state = plugin->busActive[0][direction];
    auto &store = plugin->offStore[direction];
    auto &pointers = plugin->offPointers[direction];
    store.assign(state.size(), {});
    pointers.assign(state.size(), {});
    for (size_t bus = 0; bus < state.size(); ++bus)
    {
      if (state[bus] || !off_bus_buffers) continue;
      BusInfo info{};
      if (plugin->component->getBusInfo(kAudio, direction == 0 ? kInput : kOutput, static_cast<int32>(bus), info) !=
          kResultOk)
        continue;
      // Doubles: room for either sample size.
      store[bus].assign(static_cast<size_t>(std::max<int32>(info.channelCount, 0)),
                        std::vector<double>(static_cast<size_t>(max_block), 0.0));
      for (auto &channel : store[bus]) pointers[bus].push_back(channel.data());
    }
  }
  plugin->inputBuses.assign(static_cast<size_t>(plugin->component->getBusCount(kAudio, kInput)), AudioBusBuffers{});
  plugin->outputBuses.assign(static_cast<size_t>(plugin->component->getBusCount(kAudio, kOutput)), AudioBusBuffers{});
  if (plugin->component->setActive(true) != kResultOk) return false;
  plugin->active = true;
  plugin->context = ProcessContext{};
  plugin->context.sampleRate = sample_rate;
  return true;
}

void nova_vst3_deactivate(NovaVst3Plugin *plugin) noexcept
{
  if (!plugin->active) return;
  if (plugin->processing) plugin->processor->setProcessing(false);
  plugin->processing = false;
  plugin->component->setActive(false);
  plugin->active = false;
}

// Has the plugin drop what it holds over from earlier blocks (tails, voices): processing
// stops and starts again, which VST3 lets the audio thread do between blocks and asks
// plugins to keep light.
void nova_vst3_reset(NovaVst3Plugin *plugin) noexcept
{
  if (!plugin->active || !plugin->processing) return;
  plugin->processor->setProcessing(false);
  plugin->processor->setProcessing(true);
}

uint32_t nova_vst3_latency(NovaVst3Plugin *plugin) noexcept
{
  return plugin->processor->getLatencySamples();
}

uint32_t nova_vst3_tail(NovaVst3Plugin *plugin) noexcept
{
  return plugin->processor->getTailSamples();
}

// A bus's buffers for process: the caller's, or for a bus switched off (no data) its own,
// inputs silenced and flagged silent.
static void setBus(NovaVst3Plugin *plugin, int direction, size_t index, AudioBusBuffers &bus,
                   const NovaVst3Buffer &from, int32 frames)
{
  bus.numChannels = from.channels;
  bus.silenceFlags = 0;
  bus.channelBuffers32 = reinterpret_cast<Sample32 **>(from.data);
  if (from.data || from.channels <= 0) return;
  auto &pointers = plugin->offPointers[direction];
  if (index >= pointers.size() || pointers[index].size() < static_cast<size_t>(from.channels))
  {
    bus.numChannels = 0;
    return;
  }
  bus.channelBuffers32 = reinterpret_cast<Sample32 **>(pointers[index].data());
  if (direction == 0)
  {
    size_t bytes = static_cast<size_t>(std::min(frames, plugin->maxBlock)) *
                   (plugin->sampleSize == kSample64 ? sizeof(double) : sizeof(float));
    for (int32 c = 0; c < from.channels; ++c) std::memset(pointers[index][static_cast<size_t>(c)], 0, bytes);
    bus.silenceFlags = ~uint64(0);
  }
}

int32_t nova_vst3_process(NovaVst3Plugin *plugin, NovaVst3Process *p) noexcept
{
  if (!plugin->active) return kNotInitialized;
  if (!plugin->processing)
  {
    plugin->processor->setProcessing(true);
    plugin->processing = true;
  }
  ProcessData data;
  data.processMode = kRealtime;
  data.symbolicSampleSize = plugin->sampleSize;
  data.numSamples = p->frames;
  size_t inputs = plugin->inputBuses.size() < static_cast<size_t>(p->num_inputs) ? plugin->inputBuses.size()
                                                                                  : static_cast<size_t>(p->num_inputs);
  size_t outputs = plugin->outputBuses.size() < static_cast<size_t>(p->num_outputs)
                       ? plugin->outputBuses.size()
                       : static_cast<size_t>(p->num_outputs);
  for (size_t i = 0; i < inputs; ++i)
  {
    auto &bus = plugin->inputBuses[i];
    setBus(plugin, 0, i, bus, p->inputs[i], p->frames);
  }
  for (size_t i = 0; i < outputs; ++i)
  {
    auto &bus = plugin->outputBuses[i];
    setBus(plugin, 1, i, bus, p->outputs[i], p->frames);
  }
  data.numInputs = static_cast<int32>(inputs);
  data.inputs = inputs ? plugin->inputBuses.data() : nullptr;
  data.numOutputs = static_cast<int32>(outputs);
  data.outputs = outputs ? plugin->outputBuses.data() : nullptr;

  plugin->inputEvents.clear();
  for (int32_t i = 0; i < p->event_count; ++i)
  {
    const auto &in = p->events[i];
    Event e{};
    e.busIndex = in.bus;
    e.sampleOffset = in.offset;
    switch (in.kind)
    {
    case kEventNoteOn:
      e.type = Event::kNoteOnEvent;
      e.noteOn.channel = in.channel;
      e.noteOn.pitch = in.pitch;
      e.noteOn.velocity = in.velocity;
      e.noteOn.noteId = in.note_id;
      break;
    case kEventNoteOff:
      e.type = Event::kNoteOffEvent;
      e.noteOff.channel = in.channel;
      e.noteOff.pitch = in.pitch;
      e.noteOff.velocity = in.velocity;
      e.noteOff.noteId = in.note_id;
      break;
    case kEventPolyPressure:
      e.type = Event::kPolyPressureEvent;
      e.polyPressure.channel = in.channel;
      e.polyPressure.pitch = in.pitch;
      e.polyPressure.pressure = in.velocity;
      e.polyPressure.noteId = in.note_id;
      break;
    case kEventSysEx:
      e.type = Event::kDataEvent;
      e.data.type = DataEvent::kMidiSysEx;
      e.data.bytes = in.bytes;
      e.data.size = in.size;
      break;
    case kEventNoteExpression:
      e.type = Event::kNoteExpressionValueEvent;
      e.noteExpressionValue.typeId = in.expression;
      e.noteExpressionValue.noteId = in.note_id;
      e.noteExpressionValue.value = in.value;
      break;
    default:
      continue;
    }
    plugin->inputEvents.addEvent(e);
  }
  plugin->inputChanges.clearQueue();
  for (int32_t i = 0; i < p->param_count; ++i)
  {
    int32 index = 0;
    if (auto *queue = plugin->inputChanges.addParameterData(p->params[i].id, index))
    {
      int32 point = 0;
      queue->addPoint(p->params[i].offset, p->params[i].value, point);
    }
  }
  plugin->outputEvents.clear();
  plugin->outputChanges.clearQueue();

  auto &context = plugin->context;
  context.sampleRate = p->sample_rate;
  // The song position when the host gives one; frames rendered otherwise.
  context.projectTimeSamples =
      p->transport && (p->transport->valid & kTransportSamples) ? p->transport->project_samples : p->sample_time;
  context.continousTimeSamples = p->sample_time;
  context.state = ProcessContext::kContTimeValid;
  if (const auto *t = p->transport)
  {
    if (t->playing) context.state |= ProcessContext::kPlaying;
    if (t->recording) context.state |= ProcessContext::kRecording;
    if (t->looping) context.state |= ProcessContext::kCycleActive;
    if (t->valid & kTransportTempo)
    {
      context.tempo = t->tempo;
      context.state |= ProcessContext::kTempoValid;
    }
    if (t->valid & kTransportBeats)
    {
      context.projectTimeMusic = t->beats;
      context.state |= ProcessContext::kProjectTimeMusicValid;
    }
    if (t->valid & kTransportTimeSignature)
    {
      context.timeSigNumerator = t->numerator;
      context.timeSigDenominator = t->denominator;
      context.state |= ProcessContext::kTimeSigValid;
    }
    if (t->valid & kTransportBar)
    {
      context.barPositionMusic = t->bar_start;
      context.state |= ProcessContext::kBarPositionValid;
    }
    if (t->valid & kTransportLoop)
    {
      context.cycleStartMusic = t->loop_start;
      context.cycleEndMusic = t->loop_end;
      context.state |= ProcessContext::kCycleValid;
    }
  }
  data.processContext = &context;
  data.inputEvents = &plugin->inputEvents;
  data.outputEvents = &plugin->outputEvents;
  data.inputParameterChanges = &plugin->inputChanges;
  data.outputParameterChanges = &plugin->outputChanges;
  tresult result = plugin->processor->process(data);

  p->out_event_count = 0;
  for (int32 i = 0; i < plugin->outputEvents.getEventCount() && p->out_event_count < p->out_event_capacity; ++i)
  {
    Event e{};
    if (plugin->outputEvents.getEvent(i, e) != kResultOk) continue;
    NovaVst3Event out{};
    out.offset = e.sampleOffset;
    out.bus = e.busIndex;
    switch (e.type)
    {
    case Event::kNoteOnEvent:
      out.kind = kEventNoteOn;
      out.channel = e.noteOn.channel;
      out.pitch = e.noteOn.pitch;
      out.velocity = e.noteOn.velocity;
      out.note_id = e.noteOn.noteId;
      break;
    case Event::kNoteOffEvent:
      out.kind = kEventNoteOff;
      out.channel = e.noteOff.channel;
      out.pitch = e.noteOff.pitch;
      out.velocity = e.noteOff.velocity;
      out.note_id = e.noteOff.noteId;
      break;
    case Event::kPolyPressureEvent:
      out.kind = kEventPolyPressure;
      out.channel = e.polyPressure.channel;
      out.pitch = e.polyPressure.pitch;
      out.velocity = e.polyPressure.pressure;
      out.note_id = e.polyPressure.noteId;
      break;
    case Event::kDataEvent:
      out.kind = kEventSysEx;
      out.bytes = e.data.bytes;
      out.size = e.data.size;
      break;
    case Event::kNoteExpressionValueEvent:
      out.kind = kEventNoteExpression;
      out.expression = e.noteExpressionValue.typeId;
      out.note_id = e.noteExpressionValue.noteId;
      out.value = e.noteExpressionValue.value;
      break;
    case Event::kLegacyMIDICCOutEvent:
    {
      // Controllers, pressure, bend and program changes a plugin sends (VST3 has no
      // other way to), back to MIDI 1.0: the control number is a CC or one of the
      // ControllerNumbers past 127 (ivstmidicontrollers.h).
      const auto &cc = e.midiCCOut;
      const uint32_t channel = static_cast<uint32_t>(cc.channel) & 0x0f;
      const uint32_t value = static_cast<uint32_t>(cc.value) & 0x7f;
      const uint32_t value2 = static_cast<uint32_t>(cc.value2) & 0x7f;
      uint32_t bytes = 0;
      switch (cc.controlNumber)
      {
      case kAfterTouch:
        bytes = (0xD0 | channel) | (value << 8);
        break;
      case kPitchBend:
        bytes = (0xE0 | channel) | (value << 8) | (value2 << 16);
        break;
      case kCtrlProgramChange:
        bytes = (0xC0 | channel) | (value << 8);
        break;
      case kCtrlPolyPressure:
        bytes = (0xA0 | channel) | (value << 8) | (value2 << 16);
        break;
      default:
        if (cc.controlNumber >= 128) continue;
        bytes = (0xB0 | channel) | (static_cast<uint32_t>(cc.controlNumber) << 8) | (value << 16);
      }
      out.kind = kEventLegacyMidi;
      out.channel = static_cast<int16_t>(channel);
      out.note_id = static_cast<int32_t>(bytes);
      break;
    }
    default:
      continue;
    }
    p->out_events[p->out_event_count++] = out;
  }
  p->out_param_count = 0;
  for (int32 i = 0; i < plugin->outputChanges.getParameterCount(); ++i)
  {
    auto *queue = plugin->outputChanges.getParameterData(i);
    if (!queue || queue->getPointCount() <= 0) continue;
    int32 offset = 0;
    ParamValue value = 0;
    if (queue->getPoint(queue->getPointCount() - 1, offset, value) != kResultOk) continue;
    if (p->out_param_count < p->out_param_capacity)
      p->out_params[p->out_param_count++] = {queue->getParameterId(), offset, value};
  }
  return result;
}

int32_t nova_vst3_take_restart_flags(NovaVst3Plugin *plugin) noexcept
{
  return plugin->handler->restartFlags.exchange(0);
}

bool nova_vst3_take_dirty(NovaVst3Plugin *plugin) noexcept
{
  return plugin->handler->dirty.exchange(false);
}

bool nova_vst3_pop_edit(NovaVst3Plugin *plugin, uint32_t *id, double *value, int32_t *kind) noexcept
{
  std::lock_guard<std::mutex> lock(plugin->handler->mutex);
  auto &edits = plugin->handler->edits;
  if (edits.empty()) return false;
  *id = edits.front().id;
  *value = edits.front().value;
  *kind = edits.front().kind;
  edits.erase(edits.begin());
  return true;
}

// The parameter a MIDI controller drives (IMidiMapping): `controller` is a CC number or
// one of the SDK's ControllerNumbers past 127 (kAfterTouch, kPitchBend,
// kCtrlProgramChange).
bool nova_vst3_midi_mapping(NovaVst3Plugin *plugin, int32_t bus, int16_t channel, int16_t controller,
                            uint32_t *id) noexcept
{
  auto mapping = U::cast<IMidiMapping>(plugin->controller);
  if (!mapping) return false;
  ParamID param = kNoParamId;
  if (mapping->getMidiControllerAssignment(bus, channel, static_cast<CtrlNumber>(controller), param) !=
          kResultTrue ||
      param == kNoParamId)
    return false;
  *id = param;
  return true;
}

// Programs of the root unit (presets, as Nova's VST3 builds list them); other program
// lists (per-channel MIDI program changes) are skipped.
int32_t nova_vst3_program_count(NovaVst3Plugin *plugin, int32_t *list_id) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  if (!units) return 0;
  ProgramListID wanted = kNoProgramListId;
  for (int32 i = 0; i < units->getUnitCount(); ++i)
  {
    UnitInfo unit{};
    if (units->getUnitInfo(i, unit) == kResultOk && unit.id == kRootUnitId)
      wanted = unit.programListId;
  }
  if (wanted == kNoProgramListId) return 0;
  for (int32 i = 0; i < units->getProgramListCount(); ++i)
  {
    ProgramListInfo info{};
    if (units->getProgramListInfo(i, info) != kResultOk || info.id != wanted) continue;
    *list_id = info.id;
    return info.programCount;
  }
  return 0;
}

bool nova_vst3_program_name(NovaVst3Plugin *plugin, int32_t list_id, int32_t index, NovaVst3Text out) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  String128 name{};
  if (!units || units->getProgramName(list_id, index, name) != kResultOk) return false;
  copyOut(out, name);
  return true;
}

bool nova_vst3_take_program_list_changed(NovaVst3Plugin *plugin) noexcept
{
  return plugin->handler->programListChanged.exchange(false);
}

// Whether program `program` of list `list_id` names keys (IUnitInfo::hasProgramPitchNames).
bool nova_vst3_has_pitch_names(NovaVst3Plugin *plugin, int32_t list_id, int32_t program) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  return units && units->hasProgramPitchNames(list_id, program) == kResultTrue;
}

// The name program `program` of list `list_id` gives key `pitch` (IUnitInfo::getProgramPitchName).
bool nova_vst3_pitch_name(NovaVst3Plugin *plugin, int32_t list_id, int32_t program, int16_t pitch,
                          NovaVst3Text out) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  String128 name{};
  if (!units || units->getProgramPitchName(list_id, program, pitch, name) != kResultTrue) return false;
  copyOut(out, name);
  return true;
}

// The parameter that selects a program of `list_id` (VST3 names it by the list's ID),
// and its step count.
bool nova_vst3_program_param(NovaVst3Plugin *plugin, int32_t list_id, uint32_t *id, int32_t *steps) noexcept
{
  for (int32 i = 0; i < plugin->controller->getParameterCount(); ++i)
  {
    ParameterInfo info{};
    if (plugin->controller->getParameterInfo(i, info) != kResultOk) continue;
    if ((info.flags & ParameterInfo::kIsProgramChange) && static_cast<int32_t>(info.id) == list_id)
    {
      *id = info.id;
      *steps = info.stepCount;
      return true;
    }
  }
  return false;
}

bool nova_vst3_view_supported(NovaVst3Plugin *plugin, const char *platform) noexcept
{
  IPtr<IPlugView> view = owned(plugin->controller->createView(ViewType::kEditor));
  return view && view->isPlatformTypeSupported(platform) == kResultTrue;
}

// Gives the open view the host's display scale until it has the latest (a plugin may
// move itself to another monitor from inside the call, and the host may give another
// scale then). Returns whether the view takes a scale.
static bool applyScale(NovaVst3Plugin *plugin)
{
  if (!plugin->view || plugin->contentScale <= 0.f || plugin->scaling) return false;
  auto scalable = U::cast<IPlugViewContentScaleSupport>(plugin->view);
  if (!scalable) return false;
  plugin->scaling = true;
  float applied = 0.f;
  tresult result = kResultFalse;
  for (int tries = 0; tries < 4 && applied != plugin->contentScale; ++tries)
  {
    applied = plugin->contentScale;
    result = scalable->setContentScaleFactor(applied);
  }
  plugin->scaling = false;
  return result == kResultTrue;
}

bool nova_vst3_view_open(NovaVst3Plugin *plugin, void *parent, const char *platform, int32_t *width,
                         int32_t *height) noexcept
{
  if (plugin->view) return false;
  plugin->view = owned(plugin->controller->createView(ViewType::kEditor));
  if (!plugin->view || plugin->view->isPlatformTypeSupported(platform) != kResultTrue)
  {
    plugin->view = nullptr;
    return false;
  }
  plugin->view->setFrame(plugin->frame);
  if (plugin->view->attached(parent, platform) != kResultOk)
  {
    plugin->view->setFrame(nullptr);
    plugin->view = nullptr;
    return false;
  }
  applyScale(plugin);
  ViewRect rect{};
  if (plugin->view->getSize(&rect) == kResultOk)
  {
    *width = rect.getWidth();
    *height = rect.getHeight();
  }
  return true;
}

bool nova_vst3_view_set_scale(NovaVst3Plugin *plugin, float scale) noexcept
{
  if (!(scale > 0.f)) return false;
  plugin->contentScale = scale;
  // Inside the view's own scaling the scale is kept, and applied before that returns.
  if (plugin->scaling) return true;
  // Without a view open it is given when one opens.
  if (!plugin->view) return true;
  return applyScale(plugin);
}

#if SMTG_OS_LINUX
void nova_vst3_run_loop(NovaVst3Plugin *plugin) noexcept
{
  plugin->frame->run();
}
#endif

bool nova_vst3_view_size(NovaVst3Plugin *plugin, int32_t *width, int32_t *height) noexcept
{
  ViewRect rect{};
  if (!plugin->view || plugin->view->getSize(&rect) != kResultOk) return false;
  *width = rect.getWidth();
  *height = rect.getHeight();
  return true;
}

bool nova_vst3_view_can_resize(NovaVst3Plugin *plugin) noexcept
{
  return plugin->view && plugin->view->canResize() == kResultTrue;
}

// The size nearest to `width` x `height` the view takes: checkSizeConstraint's adjusted
// rect for a resizable view (whatever it answers: plugins adjust the rect either way), its
// own size for one that isn't.
bool nova_vst3_view_check_size(NovaVst3Plugin *plugin, int32_t *width, int32_t *height) noexcept
{
  if (!plugin->view) return false;
  ViewRect rect{0, 0, *width, *height};
  if (plugin->view->canResize() == kResultTrue)
    plugin->view->checkSizeConstraint(&rect);
  else if (plugin->view->getSize(&rect) != kResultOk)
    return false;
  if (rect.getWidth() <= 0 || rect.getHeight() <= 0) return false;
  *width = rect.getWidth();
  *height = rect.getHeight();
  return true;
}

bool nova_vst3_view_resize(NovaVst3Plugin *plugin, int32_t width, int32_t height) noexcept
{
  if (!plugin->view) return false;
  int32_t w = width, h = height;
  if (!nova_vst3_view_check_size(plugin, &w, &h)) return false;
  return plugin->frame->give(plugin->view, ViewRect{0, 0, w, h}) == kResultOk;
}

bool nova_vst3_take_resize_request(NovaVst3Plugin *plugin, int32_t *width, int32_t *height) noexcept
{
  int64_t request = plugin->frame->request.exchange(-1);
  if (request < 0) return false;
  *width = static_cast<int32_t>(request >> 32);
  *height = static_cast<int32_t>(request & 0xffffffff);
  return true;
}

void nova_vst3_view_close(NovaVst3Plugin *plugin) noexcept
{
  if (!plugin->view) return;
  plugin->view->setFrame(nullptr);
  plugin->view->removed();
  plugin->view = nullptr;
}

// Units (VST3's parameter groups and program owners), as IUnitInfo lists them.
int32_t nova_vst3_unit_count(NovaVst3Plugin *plugin) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  return units ? units->getUnitCount() : 0;
}

bool nova_vst3_unit_info(NovaVst3Plugin *plugin, int32_t index, NovaVst3Unit *out) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  UnitInfo unit{};
  if (!units || units->getUnitInfo(index, unit) != kResultOk) return false;
  out->id = unit.id;
  out->parent = unit.parentUnitId;
  out->program_list = unit.programListId;
  copyOut(out->name, unit.name);
  return true;
}

int32_t nova_vst3_program_list_count(NovaVst3Plugin *plugin) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  return units ? units->getProgramListCount() : 0;
}

bool nova_vst3_program_list_info(NovaVst3Plugin *plugin, int32_t index, NovaVst3ProgramList *out) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  ProgramListInfo info{};
  if (!units || units->getProgramListInfo(index, info) != kResultOk) return false;
  out->id = info.id;
  out->count = info.programCount;
  copyOut(out->name, info.name);
  return true;
}

// The unit a MIDI channel of an event input bus plays (IUnitInfo::getUnitByBus): its
// program list is the one MIDI program changes on that channel select from.
bool nova_vst3_unit_by_bus(NovaVst3Plugin *plugin, int32_t bus, int32_t channel, int32_t *unit) noexcept
{
  auto units = U::cast<IUnitInfo>(plugin->controller);
  UnitID id = kNoParentUnitId;
  if (!units || units->getUnitByBus(kEvent, kInput, bus, channel, id) != kResultTrue) return false;
  *unit = id;
  return true;
}

// The host's own context-menu items, flat as VST3 has them (submenus between group start
// and group end items).
void nova_vst3_set_host_menu(NovaVst3Plugin *plugin, const NovaVst3MenuItem *items, int32_t count) noexcept
{
  auto &host = plugin->handler->hostItems;
  host.clear();
  for (int32_t i = 0; i < count; ++i)
  {
    IContextMenuItem item{};
    copyIn(item.name, items[i].name);
    item.tag = items[i].tag;
    item.flags = items[i].flags;
    host.push_back(item);
  }
}

// The menu a plugin popped up since the last call, and where.
bool nova_vst3_take_menu_popup(NovaVst3Plugin *plugin, bool *has_param, uint32_t *param, int32_t *x, int32_t *y) noexcept
{
  auto &handler = *plugin->handler;
  if (!handler.popupPending) return false;
  handler.popupPending = false;
  *has_param = handler.popupHasParam;
  *param = handler.popupParam;
  *x = handler.popupX;
  *y = handler.popupY;
  return true;
}

int32_t nova_vst3_menu_item_count(NovaVst3Plugin *plugin) noexcept
{
  auto &menu = plugin->handler->popupMenu;
  return menu ? menu->getItemCount() : 0;
}

bool nova_vst3_menu_item(NovaVst3Plugin *plugin, int32_t index, NovaVst3MenuItem *out) noexcept
{
  auto &menu = plugin->handler->popupMenu;
  IContextMenuItem item{};
  if (!menu || menu->getItem(index, item, nullptr) != kResultOk) return false;
  copyOut(out->name, item.name);
  out->tag = item.tag;
  out->flags = item.flags;
  return true;
}

// Runs an item of the popped-up menu (its target's executeMenuItem: the plugin's, or the
// host's, which queues a host action) and closes the menu.
bool nova_vst3_menu_perform(NovaVst3Plugin *plugin, int32_t index) noexcept
{
  IPtr<HostMenu> menu = plugin->handler->popupMenu;
  if (!menu || index < 0 || index >= static_cast<int32_t>(menu->entries.size())) return false;
  plugin->handler->popupMenu = nullptr;
  const auto &entry = menu->entries[static_cast<size_t>(index)];
  return entry.target && entry.target->executeMenuItem(entry.item.tag) == kResultTrue;
}

void nova_vst3_menu_close(NovaVst3Plugin *plugin) noexcept
{
  plugin->handler->popupMenu = nullptr;
}

bool nova_vst3_take_menu_action(NovaVst3Plugin *plugin, int32_t *tag, bool *has_param, uint32_t *param) noexcept
{
  auto &actions = plugin->handler->menuActions;
  if (actions.empty()) return false;
  *tag = actions.front().tag;
  *has_param = actions.front().hasParam;
  *param = actions.front().param;
  actions.erase(actions.begin());
  return true;
}

// Track info for the plugin (ChannelContext::IInfoListener::setChannelContextInfos):
// 1 taken, 0 refused, -1 the controller has no IInfoListener.
int32_t nova_vst3_set_channel_context(NovaVst3Plugin *plugin, const uint16_t *name, bool has_color, uint32_t argb,
                                      int64_t index) noexcept
{
  auto listener = U::cast<ChannelContext::IInfoListener>(plugin->controller);
  if (!listener) return -1;
  auto list = HostAttributeList::make();
  if (name)
  {
    String128 wide{};
    copyIn(wide, name);
    int64 length = 0;
    while (wide[length] != 0) ++length;
    list->setString(ChannelContext::kChannelNameKey, wide);
    list->setInt(ChannelContext::kChannelNameLengthKey, length);
  }
  if (has_color) list->setInt(ChannelContext::kChannelColorKey, static_cast<int64>(argb));
  if (index >= 0) list->setInt(ChannelContext::kChannelIndexKey, index);
  return listener->setChannelContextInfos(list) == kResultOk ? 1 : 0;
}

#ifdef NOVA_VST3_TEST_SUPPORT
// A plugin's side of IComponentHandler3, for testing the host's menu without a plugin
// that opens one by itself (feature `vst3-test-support`): asks the component handler for
// a menu as a plugin's editor does (VST3's IContextMenuExample), reports how many host
// items it came with, adds one item of its own (tag 42) and pops it up. The item's target
// records the tag it last ran with.
static std::atomic<int32_t> emulatedMenuExecuted{-1};

class EmulatedPluginTarget : public U::Implements<U::Directly<IContextMenuTarget>>
{
public:
  tresult PLUGIN_API executeMenuItem(int32 tag) override
  {
    emulatedMenuExecuted = tag;
    return kResultTrue;
  }
};

int32_t nova_vst3_emulate_plugin_menu(NovaVst3Plugin *plugin, bool has_param, uint32_t param, int32_t x, int32_t y) noexcept
{
  auto handler3 = U::cast<IComponentHandler3>(plugin->handler);
  if (!handler3) return -1;
  ParamID id = param;
  IPtr<IContextMenu> menu = owned(handler3->createContextMenu(nullptr, has_param ? &id : nullptr));
  if (!menu) return -1;
  int32_t hostItems = menu->getItemCount();
  auto target = owned(new EmulatedPluginTarget());
  IContextMenuItem item{};
  static const char16_t kName[] = u"Plugin Item";
  std::memcpy(item.name, kName, sizeof(kName));
  item.tag = 42;
  menu->addItem(item, target);
  menu->popup(x, y);
  return hostItems;
}

int32_t nova_vst3_emulated_plugin_menu_executed() noexcept
{
  return emulatedMenuExecuted.exchange(-1);
}
#endif

} // extern "C"
