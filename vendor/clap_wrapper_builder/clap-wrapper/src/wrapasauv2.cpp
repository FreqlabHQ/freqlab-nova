#include "generated_entrypoints.hxx"
#include "detail/auv2/process.h"
#include "detail/ara/araaudiounit.h"
#include "detail/shared/coreaudio_channellayout.h"
#include "clapwrapper/wrac.h"
#include <set>
#include <limits>
#include <cassert>
#include <cstring>
#include <algorithm>
#include <cmath>
#include <mutex>
#include <utility>
#include <Block.h>

extern bool fillAudioUnitCocoaView(AudioUnitCocoaViewInfo *viewInfo, std::shared_ptr<Clap::Plugin>);

namespace free_audio::auv2_wrapper
{

// Holds the library with plugins. Intentionally never destroyed: at process
// exit dyld finalizes the hosted .clap before this binary, so running
// clap_entry.deinit() from a static destructor reaches into a plugin whose
// own statics are already gone and aborts the host. AUv2 has no
// module-unload hook to release it from, so it is leaked and the OS reclaims
// it. See the same note in wrapasvst3_entry.cpp.
Clap::Library &_library = *new Clap::Library();

#if 0
--- 8< ---
struct ClapHostExtensions
{
  static inline WrapAsAUV2* self(const clap_host_t* host)
  {
    return static_cast<WrapAsAUV2*>(host->host_data);
  }
  static void mark_dirty(const clap_host_t* host)
  {
    self(host)->mark_dirty();
  }
  const clap_host_state_t _state = {mark_dirty};
};
#endif

void pffffrzz()
{
  auto pid = getpid();

  char buf[200];
  snprintf(buf, sizeof(buf), "process %d", pid);
  SInt32 nRes = 0;
  CFUserNotificationRef pDlg = NULL;
  CFStringRef b = CFStringCreateWithCString(NULL, buf, kCFStringEncodingASCII);
  const void *keys[] = {kCFUserNotificationAlertHeaderKey, kCFUserNotificationAlertMessageKey};
  const void *vals[] = {CFSTR("Test Foundation Message Box"), b};

  CFDictionaryRef dict =
      CFDictionaryCreate(0, keys, vals, sizeof(keys) / sizeof(*keys), &kCFTypeDictionaryKeyCallBacks,
                         &kCFTypeDictionaryValueCallBacks);

  pDlg =
      CFUserNotificationCreate(kCFAllocatorDefault, 0, kCFUserNotificationPlainAlertLevel, &nRes, dict);

  (void)pDlg;
  CFRelease(b);
  usleep(20000000);
}

bool WrapAsAUV2::initializeClapDesc()
{
  LOGINFO("[clap-wrapper] auv2: id={} index: {}", _clapid, _idx);

  if (!_library.hasEntryPoint())
  {
    if (_clapname.empty())
    {
      std::cout << "[ERROR] _clapname (" << _clapname << ") empty and no internal entry point"
                << std::endl;
    }

    auto csp = Clap::getValidCLAPSearchPaths();
    auto it = std::find_if(csp.begin(), csp.end(),
                           [this](const auto &cs)
                           {
                             auto fp = cs / (_clapname + ".clap");
                             return fs::is_directory(fp) && _library.load(fp);
                           });

    if (it != csp.end())
    {
      std::cout << "[clap-wrapper] auv2 loaded clap from " << it->u8string() << std::endl;
    }
    else
    {
      std::cout << "[ERROR] cannot load clap" << std::endl;
      return false;
    }
  }

  if (_clapid.empty())
  {
    if (_idx < 0 || _idx >= (int)_library.plugins.size())
    {
      std::cout << "[ERROR] cannot load by index" << std::endl;
      return false;
    }
    _desc = _library.plugins[_idx];
  }
  else
  {
    for (auto *d : _library.plugins)
    {
      if (strcmp(d->id, _clapid.c_str()) == 0)
      {
        _desc = d;
      }
    }
  }

  if (!_desc)
  {
    std::cout << "[ERROR] cannot determine plugin description" << std::endl;
    return false;
  }
  return true;
}

////////////////////////////////////////////////////////////////////////////////
// Which of the four AU types the host instantiated us as. The generated entry
// point used to carry this, decided from the type string the build helper wrote
// into the Info.plist -- which had two problems. It knew only three of the four
// types, so an `aumf` silently became an instrument; and one entry point may now
// answer to more than one type, so there is no single build-time answer to bake.
// The component description is the host's own statement and is always right.
////////////////////////////////////////////////////////////////////////////////

AUV2_Type auv2TypeFromComponentType(OSType const componentType)
{
  switch (componentType)
  {
    case kAudioUnitType_Effect:
      return AUV2_Type::aufx_effect;
    case kAudioUnitType_MusicDevice:
      return AUV2_Type::aumu_musicdevice;
    case kAudioUnitType_MIDIProcessor:
      return AUV2_Type::aumi_noteeffect;
    case kAudioUnitType_MusicEffect:
      return AUV2_Type::aumf_musiceffect;
    default:
      return AUV2_Type::unknown;
  }
}

WrapAsAUV2::WrapAsAUV2(const std::string &clapname, const std::string &clapid, int idx,
                       AudioComponentInstance ci)
  : Base{ci, 0, 0}  // these elements are set correctly in ::PostConstructor
  , Clap::IHost()
  , Clap::IAutomation()
  , os::IPlugObject()
  , _autype(auv2TypeFromComponentType(GetComponentDescription().componentType))
  , _clapname{clapname}
  , _clapid{clapid}
  , _idx{idx}
  , _os_attached([this] { os::attach(this); }, [this] { os::detach(this); })
{
  _uiIsOpened = false;
  // Fail the AudioComponent open before the SDK publishes an unusable unit.
  ausdk::ThrowExceptionIf(!initializeClapDesc(), kAudioUnitErr_FailedInitialization);

  // pffffrzz();  // <- enable this to have a hook to attach a debugger
  _underlying_hostname = os::getHostAppName();
  // Attach in the AU Open/constructor path immediately before CLAP creation.
  // Initialize()/Cleanup() are resource lifecycle callbacks, not the plugin
  // object lifetime that main-thread setup follows. A failed creation throws,
  // and the member's destructor detaches again.
  _mainThreadAttachment.attach(&_library);
  _plugin = Clap::Plugin::createInstance(_library._pluginFactory, _desc->id, this);
  ausdk::ThrowExceptionIf(!_plugin || !_plugin->initialize(), kAudioUnitErr_FailedInitialization);
  setupNovaRenderContextObserver();  // [Freqlab Nova] the system fetches it when the unit opens
  // [Freqlab Nova] the track name, for the plugin's track_info_get
  if (_plugin->_ext._trackinfo)
    AddPropertyListener(kAudioUnitProperty_ContextName, &WrapAsAUV2::novaContextNameChanged, this);
  std::cout << "[clap-wrapper] auv2: Initialized '" << _desc->id << "' / '" << _desc->name << "' / '"
            << _desc->version << "'" << std::endl;

  // Logic may initialize an AU on a worker while its editor and idle timer run.
  // The SDK holds this lock across its complete non-realtime dispatch, including
  // changes to AUBase::IsInitialized() before and after the virtual callbacks.
  SetMutex(_mainThreadMutex.get());
}

WrapAsAUV2::~WrapAsAUV2()
{
  // An editor still open goes first: it is AppKit's, and removing its view on
  // another thread throws there. A host may dispose of an instance from another
  // thread (an out-of-process AU host does when its application quits), so the
  // editor is destroyed on the main thread, before the lock below: the view
  // takes the lock on the main thread, and waiting for the main thread while
  // holding it could deadlock.
  const auto destroyOpenUI = [this]
  {
    if (_uiIsOpened && _uiconn._canary)
    {
      *_uiconn._canary = 0;       // notify the view
      _uiconn._canary = nullptr;  // disable the canary reference

      // close destroy the gui ourselves
      _plugin->_ext._gui->destroy(_plugin->_plugin);
      _uiconn._window = nullptr;
      _uiIsOpened = false;
    }
  };
  // [Freqlab Nova] Only with an editor open: waiting for the main thread is otherwise for
  // nothing, and deadlocks a host that disposes of the instance on a worker while its main
  // thread waits for that worker (Rust's test harness does; a host joining a teardown
  // thread would).
  if (_plugin && _uiIsOpened && !auv2shared_mm_is_main_thread())
  {
    auv2shared_mm_run_on_main_thread(
        [&]
        {
          const ausdk::AUEntryGuard uiGuard(_mainThreadMutex.get());
          destroyOpenUI();
        });
  }

  const std::lock_guard<ausdk::AUMutex> mainThreadGuard(*_mainThreadMutex);
  // The index outlives this instance (it is cached per module) and its crawl
  // thread holds our callback, so it has to be dropped before anything else.
  if (_presetIndex && _presetIndexToken)
  {
    _presetIndex->removeCompletionListener(_presetIndexToken);
    _presetIndexToken = 0;
  }
  _presetIndex.reset();
  for (auto name : _presetNameStrings) CFRelease(name);
  _presetNameStrings.clear();

#if AUSDK_MIDI2_AVAILABLE
  if (auto blk = _midioutput_hosteventlistblock.exchange(nullptr)) Block_release(blk);
  for (auto blk : _retiredEventListBlocks) Block_release(blk);
  _retiredEventListBlocks.clear();
#endif
  if (_plugin)
  {
    destroyOpenUI();

    _os_attached.off();
    releaseNovaRenderContextObserver();  // [Freqlab Nova]
    _plugin->terminate();
    _plugin.reset();
  }
  // AUBase must not retain a pointer to a member-owned lock during base destruction.
  SetMutex(nullptr);
}

// the very very reduced state machine
// this is where AUv2 transitions to render-ready
OSStatus WrapAsAUV2::Initialize()
{
  if (!_desc) return 2;

  // first need to initialize the base to create
  // all elements needed
  auto res = Base::Initialize();
  if (res != noErr) return res;

  // activating the plugin in AU can happen in the Audio Thread (Logic Pro)
  // CLAP does not want it, therefore the wrapper insists on being in the
  // main thread
  auto guarantee_mainthread = _plugin->AlwaysMainThread();
  if (!activateCLAP())
  {
    // A rejected configuration or lifecycle call leaves the CLAP deactivated.
    // Report the failure so the host does not render an unavailable processor.
    return kAudioUnitErr_FailedInitialization;
  }

#if 0
  // get our current numChannels for input and output
  const auto auNumInputs = static_cast<SInt16>(Input(0).GetStreamFormat().mChannelsPerFrame);
  const auto auNumOutputs = static_cast<SInt16>(Output(0).GetStreamFormat().mChannelsPerFrame);

  // does the unit publish specific information about channel configurations?
  const AUChannelInfo* auChannelConfigs = nullptr;
  const UInt32 numIOconfigs = SupportedNumChannels(&auChannelConfigs);

  if ((numIOconfigs > 0) && (auChannelConfigs != nullptr)) {
    bool foundMatch = false;
    for (UInt32 i = 0; (i < numIOconfigs) && !foundMatch; ++i) {
      const SInt16 configNumInputs = auChannelConfigs[i].inChannels;   // NOLINT
      const SInt16 configNumOutputs = auChannelConfigs[i].outChannels; // NOLINT
      if ((configNumInputs < 0) && (configNumOutputs < 0)) {
        // unit accepts any number of channels on input and output
        if (((configNumInputs == -1) && (configNumOutputs == -2)) ||
          ((configNumInputs == -2) &&
            (configNumOutputs == -1))) { // NOLINT repeated branch below
          foundMatch = true;
          // unit accepts any number of channels on input and output IFF they are the same
          // number on both scopes
        } else if (((configNumInputs == -1) && (configNumOutputs == -1)) &&
               (auNumInputs == auNumOutputs)) {
          foundMatch = true;
          // unit has specified a particular number of channels on both scopes
        } else {
          continue;
        }
      } else {
        // the -1 case on either scope is saying that the unit doesn't care about the
        // number of channels on that scope
        const bool inputMatch = (auNumInputs == configNumInputs) || (configNumInputs == -1);
        const bool outputMatch =
          (auNumOutputs == configNumOutputs) || (configNumOutputs == -1);
        if (inputMatch && outputMatch) {
          foundMatch = true;
        }
      }
    }
    if (!foundMatch) {
      return kAudioUnitErr_FormatNotSupported;
    }
  } else {
    // there is no specifically published channel info
    // so for those kinds of effects, the assumption is that the channels (whatever their
    // number) should match on both scopes
    if ((auNumOutputs != auNumInputs) || (auNumOutputs == 0)) {
      return kAudioUnitErr_FormatNotSupported;
    }
  }
#endif
#if 0
  MaintainKernels();

  mMainOutput = &Output(0);
  mMainInput = &Input(0);

  const AudioStreamBasicDescription format = GetStreamFormat(kAudioUnitScope_Output, 0);
  mBytesPerFrame = format.mBytesPerFrame;

  return noErr;
#endif

  return noErr;
}

void WrapAsAUV2::setupWrapperSpecifics(const clap_plugin_t *plugin)
{
  // TODO: if there are AUv2 specific extensions, they can be retrieved here
  // _auv2_specifics = (clap_plugin_as_auv2_t*)plugin->get_extension(plugin, CLAP_PLUGIN_AS_AUV2);
  setupPresets();
}

// ----------------------------------------------------------------------------
// clap.preset-load, published to the host as AU factory presets
// ----------------------------------------------------------------------------
void WrapAsAUV2::setupPresets()
{
  // Nothing to offer if the plugin cannot load a preset it is handed back.
  if (!_plugin || !_plugin->supportsPresetLoad()) return;

  // _desc->id, not _clapid: this wrapper can be built to select its plugin by
  // index instead of by id, and then _clapid is empty. An empty id here is not
  // harmless - it is the value the index matches add_plugin_id() against, so
  // every preset that names its plugin would be filtered out and the list
  // would come back empty.
  const char *pluginId = _desc && _desc->id ? _desc->id : _clapid.c_str();
  _presetIndex = Clap::PresetIndex::forPlugin(&_library, pluginId);
  if (!_presetIndex) return;  // the plugin has no preset-discovery factory

  _presetIndexToken = _presetIndex->addCompletionListener(
      [this]()
      {
        // Crawl thread: only a flag. onIdle() tells the host.
        _presetListChanged.store(true);
      });
}

void WrapAsAUV2::rebuildPresetCache() const
{
  std::lock_guard<std::mutex> lock(_presetCacheMutex);

  _presetCache.clear();
  if (!_presetIndex)
  {
    _presetCacheBuilt = true;
    return;
  }

  // Only a completed crawl is publishable, so stay empty until there is one:
  // the index sorts itself when the crawl finishes, so a host that read a
  // partial list - AU asks early - would show names against numbers that
  // resolve to other presets once the sort lands. The completion tick rebuilds
  // and notifies the host.
  if (!_presetIndex->isComplete()) return;
  _presetCacheBuilt = true;

  const auto presets = _presetIndex->presets();
  _presetCache.reserve(presets.size());
  for (size_t i = 0; i < presets.size(); ++i)
  {
    const auto name = presets[i].displayName();
    auto cfName = CFStringCreateWithCString(kCFAllocatorDefault, name.c_str(), kCFStringEncodingUTF8);
    if (!cfName) continue;
    _presetNameStrings.push_back(cfName);  // see the member's comment on lifetime

    AUPreset preset{};
    // The preset number IS the index in Clap::PresetIndex's ordering. A host
    // stores this number, which is why that ordering is deterministic.
    preset.presetNumber = static_cast<SInt32>(i);
    preset.presetName = cfName;
    _presetCache.push_back(preset);
  }
}

OSStatus WrapAsAUV2::GetPresets(CFArrayRef *outData) const
{
  if (!_presetIndex) return kAudioUnitErr_InvalidProperty;

  // AU asks for this once, synchronously, at load - and a host told
  // kAudioUnitErr_InvalidProperty concludes the unit has no factory presets
  // and is under no obligation to ever ask again. So wait briefly for the
  // crawl rather than answer "none" while it is still running: an embedded
  // container resolves in milliseconds, and a folder crawl that outlasts the
  // wait is still covered by the FactoryPresets notification onIdle() sends.
  _presetIndex->waitUntilComplete(1000);

  if (!_presetCacheBuilt) rebuildPresetCache();

  std::lock_guard<std::mutex> lock(_presetCacheMutex);
  if (_presetCache.empty()) return kAudioUnitErr_InvalidProperty;

  // A null outData is the host asking whether presets exist at all.
  if (outData == nullptr) return noErr;

  auto array =
      CFArrayCreateMutable(kCFAllocatorDefault, static_cast<CFIndex>(_presetCache.size()), nullptr);
  if (!array) return kAudio_MemFullError;
  for (const auto &preset : _presetCache) CFArrayAppendValue(array, &preset);

  *outData = static_cast<CFArrayRef>(array);  // the host releases it
  return noErr;
}

OSStatus WrapAsAUV2::NewFactoryPresetSet(const AUPreset &inNewFactoryPreset)
{
  if (!_presetIndex || !_plugin) return kAudioUnitErr_InvalidPropertyValue;
  if (inNewFactoryPreset.presetNumber < 0) return kAudioUnitErr_InvalidPropertyValue;

  Clap::PresetEntry entry;
  if (!_presetIndex->presetAt(static_cast<size_t>(inNewFactoryPreset.presetNumber), entry))
    return kAudioUnitErr_InvalidPropertyValue;

  auto guarantee_mainthread = _plugin->AlwaysMainThread();
  if (!_plugin->loadPresetFromLocation(entry.locationKind,
                                       entry.location.empty() ? nullptr : entry.location.c_str(),
                                       entry.loadKey.empty() ? nullptr : entry.loadKey.c_str()))
    return kAudioUnitErr_InvalidPropertyValue;

  // Only now is it the current preset. Doing this before the load would leave
  // a host showing a preset the plugin refused.
  SetAFactoryPresetAsCurrent(inNewFactoryPreset);
  return noErr;
}

void WrapAsAUV2::preset_loaded(uint32_t locationKind, const char *location, const char *loadKey)
{
  // The plugin loaded a preset itself (its own UI, or a project restore).
  // Point the host's PresentPreset at the matching slot, if we indexed it.
  if (!_presetIndex) return;

  size_t index = 0;
  if (!_presetIndex->indexOf(locationKind, location, loadKey, index)) return;

  if (!_presetCacheBuilt) rebuildPresetCache();

  AUPreset preset{};
  {
    std::lock_guard<std::mutex> lock(_presetCacheMutex);
    if (index >= _presetCache.size()) return;
    preset = _presetCache[index];
  }

  SetAFactoryPresetAsCurrent(preset);
  PropertyChanged(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
}

void WrapAsAUV2::preset_load_error(uint32_t /*locationKind*/, const char * /*location*/,
                                   const char * /*loadKey*/, int32_t /*osError*/, const char *msg)
{
  // AU has no channel for this either; the plugin has been told and owns the
  // user-facing message.
  LOGINFO("[clap-wrapper] preset load failed: {}", msg ? msg : "(no message)");
}

void WrapAsAUV2::setupAudioBusses(const clap_plugin_t *plugin,
                                  const clap_plugin_audio_ports_t *audioports)
{
  auto numAudioInputs = audioports->count(plugin, true);
  auto numAudioOutputs = audioports->count(plugin, false);

  LOGINFO("[clap-wrapper] Setup Busses: audio in: {}, out: {}", (int)numAudioInputs,
          (int)numAudioOutputs);

  ausdk::AUBase::GetScope(kAudioUnitScope_Input).Initialize(this, kAudioUnitScope_Input, numAudioInputs);

  for (decltype(numAudioInputs) i = 0; i < numAudioInputs; ++i)
  {
    clap_audio_port_info_t info;
    if (audioports->get(plugin, i, true, &info))
    {
      addAudioBusFrom(i, &info, true);
    }
  }

  ausdk::AUBase::GetScope(kAudioUnitScope_Output)
      .Initialize(this, kAudioUnitScope_Output, numAudioOutputs);

  for (decltype(numAudioOutputs) i = 0; i < numAudioOutputs; ++i)
  {
    clap_audio_port_info_t info;
    if (audioports->get(plugin, i, false, &info))
    {
      addAudioBusFrom(i, &info, false);
    }
  }

  ausdk::AUBase::ReallocateBuffers();

}  // called from initialize() to allow the setup of audio ports

void WrapAsAUV2::setupMIDIBusses(const clap_plugin_t *plugin, const clap_plugin_note_ports_t *noteports)
{
  // TODO: figure out if MIDI is is preferred as CLAP or Notes
  if (!noteports) return;
  auto numMIDIInPorts = noteports->count(plugin, true);
  auto numMIDIOutPorts = noteports->count(plugin, false);

  // fprintf(stderr, "\tMIDI in: %d, out: %d\n", (int)numMIDIInPorts, (int)numMIDIOutPorts);
  /*
  std::vector<clap_note_port_info_t> inputs;
  std::vector<clap_note_port_info_t> outputs;

  inputs.resize(numMIDIInPorts);
  outputs.resize(numMIDIOutPorts);
*/
  _midi_wants_midi_input = (numMIDIInPorts > 0);
  // in AU we don't have different MIDI INs, therefore we just use one
  if (numMIDIInPorts > 0)
  {
    clap_note_port_info_t info;
    if (noteports->get(plugin, 0, true, &info))
    {
      _midi_preferred_dialect = info.preferred_dialect;
      _midi_supported_dialects = info.supported_dialects;
      _midi_understands_midi2 = (info.supported_dialects & CLAP_NOTE_DIALECT_MIDI2);
    }
  }
  if (numMIDIOutPorts > 0)
  {
    for (decltype(numMIDIOutPorts) i = 0; i < numMIDIOutPorts; ++i)
    {
      clap_note_port_info_t info;
      if (noteports->get(plugin, i, false, &info))
      {
        _midi_outports.emplace_back(std::make_unique<MIDIOutput>(_midi_outports.size(), info));
      }
    }
  }
}

void WrapAsAUV2::setupParameters(const clap_plugin_t *plugin, const clap_plugin_params_t *params)
{
  auto guarantee_mainthread = _plugin->AlwaysMainThread();
  // creating parameters.

  // Held for the whole rebuild, so that a host reading kAudioUnitProperty_ParameterInfo
  // on its own thread sees the tree either before or after this, never during.
  std::lock_guard<std::mutex> guard(_paramTreeMutex);

  // _clumps is not cleared here, and cannot be -- see the note on the class.
  _orderedParameterList.clear();
  _paramOrderingProvided = false;
  _bypassParamID = CLAP_INVALID_ID;
  auto *p = _plugin->_ext._params;
  if (p)
  {
    uint32_t numparams = p->count(_plugin->_plugin);

    // If the plugin provides a custom AUv2 param ordering, build an indirection array.
    // order[i] is the CLAP param index to use for AUv2 position i.
    std::vector<size_t> orderingStorage;
    const size_t *ordering = nullptr;
    auto *paramOrdering = _plugin->_ext._auv2_param_ordering;
    if (paramOrdering)
    {
      // Pre-fill with an out-of-range sentinel so we can detect untouched slots.
      orderingStorage.assign(numparams, std::numeric_limits<size_t>::max());
      if (paramOrdering->get_param_order(_plugin->_plugin, orderingStorage.data(), numparams))
      {
        // Sanity-check: every index 0..numparams-1 must appear exactly once.
        std::set<size_t> seen;
        bool orderingValid = true;
        for (size_t i = 0; i < numparams; ++i)
        {
          size_t idx = orderingStorage[i];
          if (idx >= numparams)
          {
            std::cout << "CLAP_PLUGIN_AUV2_PARAM_ORDERING: index " << idx << " at position " << i
                      << " is out of range [0, " << numparams << ")" << std::endl;
            orderingValid = false;
          }
          else if (!seen.insert(idx).second)
          {
            std::cout << "CLAP_PLUGIN_AUV2_PARAM_ORDERING: index " << idx << " appears more than once"
                      << std::endl;
            orderingValid = false;
          }
        }
        // Check for any indices that were never used (implies a duplicate stole their slot).
        for (size_t i = 0; i < numparams; ++i)
        {
          if (seen.find(i) == seen.end())
          {
            std::cout << "CLAP_PLUGIN_AUV2_PARAM_ORDERING: index " << i << " was never provided"
                      << std::endl;
            orderingValid = false;
          }
        }
        assert(orderingValid);
        if (orderingValid)
        {
          ordering = orderingStorage.data();
          _paramOrderingProvided = true;
        }
      }
    }

    clap_param_info_t paraminfo;
    for (uint32_t i = 0; i < numparams; ++i)
    {
      uint32_t clapIndex = ordering ? static_cast<uint32_t>(ordering[i]) : i;
      if (p->get_info(_plugin->_plugin, clapIndex, &paraminfo))
      {
        double result;
        if (p->get_value(_plugin->_plugin, paraminfo.id, &result))
        {
          // If the parametre is already created, just restate its info
          auto piter = _parametertree.find(paraminfo.id);
          if (piter == _parametertree.end())
          {
            // creating the mapping object and insert it into the tree
            // this will also create Clumps if necessary
            _parametertree[paraminfo.id] =
                std::make_unique<Clap::AUv2::Parameter>(_plugin->_plugin, p, paraminfo);
          }
          else
          {
            piter->second->updateInfo(_plugin->_plugin, p, paraminfo);
            piter->second->setRetired(false);  // [Freqlab Nova] back from a placeholder
          }
          // [Freqlab Nova] a meta parameter; one generic views leave out in expert mode, as
          // Nova's own AU backend reports it
          if (auto *info = _plugin->_ext._nova_param_info; info && info->get_flags)
          {
            uint32_t novaFlags = 0;
            if (info->get_flags(_plugin->_plugin, paraminfo.id, &novaFlags))
            {
              if (novaFlags & NOVA_PARAM_INFO_META)
                _parametertree[paraminfo.id]->addFlags(kAudioUnitParameterFlag_IsGlobalMeta);
              if ((novaFlags & NOVA_PARAM_INFO_HIDE_IN_GENERIC_UI) ||
                  (paraminfo.flags & CLAP_PARAM_IS_HIDDEN))
                _parametertree[paraminfo.id]->addFlags(kAudioUnitParameterFlag_ExpertMode);
            }
          }
          // [Freqlab Nova] the unit and display curve Nova's own AU backend reports
          if (auto *units = _plugin->_ext._nova_au_param_unit; units && units->get)
          {
            uint32_t unit = kAudioUnitParameterUnit_Generic, display = 0;
            char unitName[CLAP_NAME_SIZE] = {};
            if (units->get(_plugin->_plugin, paraminfo.id, &unit, &display, unitName, sizeof(unitName)))
              _parametertree[paraminfo.id]->setUnit(AudioUnitParameterUnit(unit), display, unitName);
          }
          // Assign the clump id here rather than leaving it to GetParameterInfo,
          // so that the ids follow parameter order and are settled before the
          // host is told there is anything to read.
          if (paraminfo.module[0] != 0)
          {
            _clumps.addClump(paraminfo.module);
          }
          if (paraminfo.flags & CLAP_PARAM_IS_BYPASS)
          {
            _bypassParamID = paraminfo.id;
            _isBypassed = (result >= 0.5 * (paraminfo.min_value + paraminfo.max_value));
          }
          Globals()->SetParameter(paraminfo.id, result);
          _orderedParameterList.push_back(static_cast<AudioUnitParameterID>(paraminfo.id));
        }
      }
    }
    applyNovaReleaseOrder(p);
  }
}

// [Freqlab Nova] Logic and GarageBand store automation by a parameter's position in the list,
// so the list follows the plugin's release order (NOVA_PLUGIN_PARAM_RELEASE_ORDER), as Nova's
// own AU backend lists it: a new parameter comes last, and one the plugin no longer has keeps
// its place as a hidden placeholder that takes values and drops them. Parameters the order
// doesn't name come after it, by ID. Called with _paramTreeMutex held.
void WrapAsAUV2::applyNovaReleaseOrder(const clap_plugin_params_t *params)
{
  auto *order = _plugin->_ext._nova_param_release_order;
  if (!order || !order->get) return;
  std::vector<clap_id> ids(order->get(_plugin->_plugin, nullptr, 0));
  ids.resize(std::min<size_t>(ids.size(), order->get(_plugin->_plugin, ids.data(), (uint32_t)ids.size())));
  if (ids.empty()) return;

  std::set<AudioUnitParameterID> current(_orderedParameterList.begin(), _orderedParameterList.end());
  std::set<AudioUnitParameterID> placed;
  std::vector<AudioUnitParameterID> ordered;
  for (auto id : ids)
  {
    if (!placed.insert(id).second) continue;
    if (!current.count(id))
    {
      auto info = Clap::AUv2::Parameter::retiredInfo(id);
      auto found = _parametertree.find(id);
      if (found == _parametertree.end())
        _parametertree[id] = std::make_unique<Clap::AUv2::Parameter>(_plugin->_plugin, params, info);
      else
        found->second->updateInfo(_plugin->_plugin, params, info);
      _parametertree[id]->addFlags(kAudioUnitParameterFlag_ExpertMode);
      _parametertree[id]->setRetired(true);
      Globals()->SetParameter(id, 0);
    }
    ordered.push_back(id);
  }
  std::vector<AudioUnitParameterID> rest;
  for (auto id : _orderedParameterList)
    if (!placed.count(id)) rest.push_back(id);
  std::sort(rest.begin(), rest.end());
  ordered.insert(ordered.end(), rest.begin(), rest.end());
  _orderedParameterList = std::move(ordered);
  _paramOrderingProvided = true;
}

OSStatus WrapAsAUV2::GetParameterList(AudioUnitScope inScope, AudioUnitParameterID *outParameterList,
                                      UInt32 &outNumParameters)
{
  if (inScope != kAudioUnitScope_Global || !_paramOrderingProvided)
  {
    return AUBase::GetParameterList(inScope, outParameterList, outNumParameters);
  }

  outNumParameters = static_cast<UInt32>(_orderedParameterList.size());
  if (outParameterList)
  {
    for (UInt32 i = 0; i < outNumParameters; ++i) outParameterList[i] = _orderedParameterList[i];
  }
  return noErr;
}

void WrapAsAUV2::param_rescan(clap_param_rescan_flags flags)
{
  // A plugin may ask for a rescan from its own init(), which runs inside
  // Clap::Plugin::createInstance - before _plugin has been assigned. There is
  // nothing to rescan yet: the parameters are set up as soon as
  // createInstance returns.
  if (!_plugin) return;
  const bool wasBypassed = _isBypassed;

  // Re-call setup parameters which will just reset info if the param exists
  setupParameters(_plugin->_plugin, _plugin->_ext._params);

  // Only the values changed (a preset the plugin loaded itself, say): the list
  // and the infos are the ones the host has, so a new ParameterList, ParameterInfo
  // and ClassInfo are the wrong news. Logic Pro takes its time over each of them:
  // a few presets stepped through in the plugin's UI backed its UI up by seconds.
  // What the host needs is a value change per parameter; setupParameters() has
  // already stored the new values. (Whether the state is dirty is mark_dirty's
  // to say, not a rescan's.)
  if ((flags & (CLAP_PARAM_RESCAN_ALL | CLAP_PARAM_RESCAN_INFO | CLAP_PARAM_RESCAN_TEXT)) == 0)
  {
    std::vector<AudioUnitParameterID> ids;
    {
      std::lock_guard<std::mutex> guard(_paramTreeMutex);
      ids = _orderedParameterList;
    }
    for (auto id : ids)
    {
      AudioUnitEvent myEvent;
      myEvent.mEventType = kAudioUnitEvent_ParameterValueChange;
      myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
      myEvent.mArgument.mParameter.mParameterID = id;
      myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
      myEvent.mArgument.mParameter.mElement = 0;
      AUEventListenerNotify(NULL, NULL, &myEvent);
    }
    if (_isBypassed != wasBypassed)
      PropertyChanged(kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0);
    return;
  }

  {
    PropertyChanged(kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0);
    PropertyChanged(kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, 0);
    PropertyChanged(kAudioUnitProperty_ClassInfo, kAudioUnitScope_Global, 0);

    // setupParameters() re-reads the bypass parameter's value and may have
    // flipped _isBypassed with it (a plugin that restored a bypassed state and
    // rescanned, say). Announced here rather than through _bypassChanged:
    // param_rescan is [main-thread], which is where a property change belongs.
    if (_isBypassed != wasBypassed)
      PropertyChanged(kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0);
    return;
  }

  // This code doesn't actually do what we want but leave it hear for the comment
  // above and future investigation
#if 0
  AudioUnitEvent myEvent;
  myEvent.mArgument.mProperty.mAudioUnit = GetComponentInstance();
  myEvent.mArgument.mProperty.mScope = kAudioUnitScope_Global;
  myEvent.mArgument.mProperty.mElement = 0;
  myEvent.mEventType = kAudioUnitEvent_PropertyChange;

  {
    for (auto& i : _parametertree)
    {
      *of << "Considering param" << std::endl;
      if (i.second->info().flags & CLAP_PARAM_IS_AUTOMATABLE)
      {
        *of << "which is automatable" << std::endl;
        myEvent.mArgument.mProperty.mElement = i.second->info().id;

        if (flags & CLAP_PARAM_RESCAN_INFO)
        {
          *of << "rescan info" << std::endl;
          myEvent.mArgument.mProperty.mPropertyID = kAudioUnitProperty_ParameterInfo;
          AUEventListenerNotify(NULL, NULL, &myEvent);
          myEvent.mArgument.mProperty.mPropertyID = kAudioUnitProperty_ParameterIDName;
          AUEventListenerNotify(NULL, NULL, &myEvent);
        }

        if (flags & CLAP_PARAM_RESCAN_TEXT)
        {
          *of << "wrescan text" << std::endl;
          myEvent.mArgument.mProperty.mPropertyID = kAudioUnitProperty_ParameterValueStrings;
          AUEventListenerNotify(NULL, NULL, &myEvent);
        }
      }
    }
  }
#endif
}

// outParameterList may be a null pointer
OSStatus WrapAsAUV2::GetParameterInfo(AudioUnitScope inScope, AudioUnitParameterID inParameterID,
                                      AudioUnitParameterInfo &outParameterInfo)
{
  // const uint64_t stdflag = kAudioUnitParameterFlag_IsReadable | kAudioUnitParameterFlag_IsWritable;
  if (inScope == kAudioUnitScope_Global)
  {
    // A host may ask from any thread while setupParameters() is rebuilding the
    // tree on the main one -- the CFRetain below used to race the CFRelease in
    // Parameter::updateInfo().
    std::lock_guard<std::mutex> guard(_paramTreeMutex);
    auto pi = _parametertree.find(inParameterID);
    if (pi != _parametertree.end())
    {
      auto f = pi->second.get();
      const auto &info = f->info();

      outParameterInfo.flags = f->AudioUnitFlags();
      outParameterInfo.unit = f->AudioUnitUnit();

      // according to the documentation, the name field should be zeroed. In fact, AULab does display anything then.
      // strcpy(outParameterInfo.name, info.name);
      memset(outParameterInfo.name, 0, sizeof(outParameterInfo.name));

      CFRetain(f->CFString());
      outParameterInfo.cfNameString = f->CFString();
      outParameterInfo.unitName = f->CopyUnitName();  // [Freqlab Nova] released by the host too
      outParameterInfo.minValue = info.min_value;
      outParameterInfo.maxValue = info.max_value;
      outParameterInfo.defaultValue = info.default_value;

      // adding the clump information
      if (info.module[0] != 0)
      {
        outParameterInfo.flags |= kAudioUnitParameterFlag_HasClump;
        outParameterInfo.clumpID = _clumps.addClump(info.module);
      }
      return noErr;
    }
  }
  return AUBase::GetParameterInfo(inScope, inParameterID, outParameterInfo);
}

OSStatus WrapAsAUV2::SetParameter(AudioUnitParameterID inID, AudioUnitScope inScope,
                                  AudioUnitElement inElement, AudioUnitParameterValue inValue,
                                  UInt32 inBufferOffsetInFrames)
{
  if (inScope == kAudioUnitScope_Global)
  {
    auto p = _parametertree.find(inID);
    // [Freqlab Nova] a placeholder's value is kept for the host and never sent
    if (p != _parametertree.end() && !p->second->isRetired())
    {
      // Fenced against onIdle(), the other consumer of the adapter's event
      // queue. Render() holding the lock is not enough on its own: AUBase calls
      // this from ScheduleParameter(), i.e. on the render thread but outside the
      // render, so without this the queue would have two writers.
      ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
      auto &param = p->second.get()->info();
      if (_processAdapter)
      {
        _processAdapter->addParameterEvent(param, inValue, inBufferOffsetInFrames);
      }
      else if (auto *flushAdapter = ensureFlushAdapter())
      {
        // The CLAP is deactivated, so there is no process adapter -- but the
        // value is no less real for that. A host restoring a project sets
        // kAudioUnitProperty_BypassEffect (which lands here through
        // SetBypassEffect) and parameter values on the unit *before* it calls
        // Initialize, and nothing re-syncs the AU element values into the
        // plugin afterwards; dropped here, the value is gone for good, with
        // the host UI showing a state the plugin is not in. clap/ext/params.h
        // has exactly this case covered: flush() is [main-thread] while the
        // plugin is inactive. So the event goes to the adapter the
        // deactivated-state flush uses, and is handed over on the next idle
        // tick or at activation, whichever comes first (see activateCLAP()).
        flushAdapter->addParameterEvent(param, inValue, inBufferOffsetInFrames);
      }
    }

    // Nothing may ever render this: on an idle track process() is not coming,
    // and on a deactivated plugin it cannot come; either way onIdle() is the
    // only thing that will hand it to the plugin.
    _requestedFlush = true;

    // A host writing the bypass *parameter* - an automation lane, a generic
    // view, a preset - has moved the bypass, and until now the property knew
    // nothing about it: GetProperty(kAudioUnitProperty_BypassEffect) went on
    // reporting the state before the write, and the host's own bypass button
    // with it. No recursion: SetBypassEffect() sets _isBypassed before it
    // calls this, so its own write is not a change and is not announced.
    noteBypassParameterValue(inID, inValue);
  }
  return AUBase::SetParameter(inID, inScope, inElement, inValue, inBufferOffsetInFrames);
}

void WrapAsAUV2::noteBypassParameterValue(clap_id id, double value)
{
  if (id != _bypassParamID || _bypassParamID == CLAP_INVALID_ID) return;

  // The midpoint, the same test setupParameters() uses. The info lookup is
  // skipped: this runs on the audio thread and the parameter tree is rebuilt
  // under a mutex on the main one. Every bypass parameter is a two-state
  // control and the wrapper already relies on min/max being its two states
  // (SetBypassEffect writes exactly those), so 0.5 of the declared range is
  // knowable without reading the tree - and 0.5 is that for the 0..1 range
  // every CLAP bypass has.
  const bool bypassed = value >= 0.5;
  if (bypassed == _isBypassed) return;

  _isBypassed = bypassed;
  _bypassChanged.store(true);
}

void WrapAsAUV2::SetBypassEffect(bool bypass)
{
  _isBypassed = bypass;
  if (_bypassParamID != CLAP_INVALID_ID)
  {
    // The value is copied out under the lock rather than the call being made
    // under it: SetParameter reaches the process adapter, which must not wait on
    // the main thread's rebuild.
    std::optional<double> value;
    {
      std::lock_guard<std::mutex> guard(_paramTreeMutex);
      auto p = _parametertree.find(_bypassParamID);
      if (p != _parametertree.end())
      {
        const auto &info = p->second->info();
        value = bypass ? info.max_value : info.min_value;
      }
    }
    if (value)
    {
      // The property and parameter are the same control, so parameter listeners
      // must also hear property writes. On macOS 14.8.5, Live 12.4.6 sets the
      // bypass property on then off when inserting an AU. Without this event,
      // Live's parameter display stays On even though the effect is processing
      // (a -20 dBFS input with -24 dB gain produced -44 dBFS in the test).
      if (SetParameter(_bypassParamID, kAudioUnitScope_Global, 0, *value, 0) == noErr)
      {
        AudioUnitEvent event{};
        event.mEventType = kAudioUnitEvent_ParameterValueChange;
        event.mArgument.mParameter = {GetComponentInstance(), _bypassParamID, kAudioUnitScope_Global, 0};
        AUEventListenerNotify(nullptr, nullptr, &event);
      }
    }
  }
}

// as vst3 does for kOffline and auv3 for renderingOffline; logic sets it around a bounce
void WrapAsAUV2::applyRenderMode()
{
  if (!_plugin || !_plugin->_ext._render) return;

  auto *render = _plugin->_ext._render;
  auto *plugin = _plugin->_plugin;

  // render.set is [main-thread], and a host sets the property from wherever it is
  auto guarantee_mainthread = _plugin->AlwaysMainThread();

  auto mode = _offlineRender ? CLAP_RENDER_OFFLINE : CLAP_RENDER_REALTIME;
  if (mode == CLAP_RENDER_OFFLINE && render->has_hard_realtime_requirement(plugin))
  {
    // the property cannot be refused, so the plugin simply stays in real time
    LOGDETAIL("[clap-wrapper] auv2: hard realtime requirement, staying in realtime render");
    mode = CLAP_RENDER_REALTIME;
  }

  if (!render->set(plugin, mode))
  {
    LOGDETAIL("[clap-wrapper] auv2: plugin refused render mode {}", (int)mode);
  }
}

OSStatus WrapAsAUV2::CopyClumpName(AudioUnitScope inScope, UInt32 inClumpID, UInt32 inDesiredNameLength,
                                   CFStringRef *outClumpName)
{
  if (outClumpName == nullptr) return kAudioUnitErr_InvalidParameter;
  if (inScope == kAudioUnitScope_Global)
  {
    // By value: the map this came out of belongs to the main thread and may be
    // rewritten the moment the lock inside getClump() is dropped.
    auto p = _clumps.getClump(inClumpID);
    if (p)
    {
      // A desired length of zero means "no limit", not "the empty string". The
      // SDK clamps kAudioUnitParameterName_Full (-1) to zero on the way in, and
      // that is how a host asks for the untruncated name.
      auto len = p->size();
      if (inDesiredNameLength > 0)
      {
        len = std::min(len, (size_t)inDesiredNameLength);
      }
      auto name =
          CFStringCreateWithBytes(NULL, (const UInt8 *)p->data(), len, kCFStringEncodingUTF8, false);
      // Truncation can land in the middle of a UTF-8 sequence, which fails the
      // conversion; a null here with noErr would be released by the host.
      if (name == nullptr) return kAudioUnitErr_InvalidPropertyValue;
      *outClumpName = name;
      return noErr;
    }
  }
  return kAudioUnitErr_InvalidProperty;
}

OSStatus WrapAsAUV2::Start()
{
  // _plugin->start_processing();
  // activateCLAP();
  return noErr;  // Base::Start();
}

OSStatus WrapAsAUV2::Stop()
{
  // _plugin->stop_processing();
  // deactivateCLAP();
  return noErr;  // Base::Stop();
}
void WrapAsAUV2::Cleanup()
{
  LOGINFO("[clap-wrapper] Cleaning up Plugin uiIsOpened={}", this->_uiIsOpened.load());
  auto guarantee_mainthread = _plugin->AlwaysMainThread();
  // AudioUnit hosts can call Cleanup while the Cocoa editor view is still alive. The NSView
  // dealloc/destructor paths own CLAP GUI teardown; doing it here can leave a live host view with a
  // destroyed child WebView.
  // A plugin may change its ports as it deactivates; audio_ports_rescan keeps that rescan
  // for after the base cleanup.
  _cleaningUp = true;
  deactivateCLAP();
  _cleaningUp = false;
  releaseHostMIDIOutput();
  Base::Cleanup();
  if (std::exchange(_pendingPortRescan, false)) rescanAudioPorts();
}

Float64 WrapAsAUV2::GetLatency()
{
  if (_plugin && _plugin->_ext._latency)
  {
    auto samplerate = this->GetStreamFormat(kAudioUnitScope_Output, 0).mSampleRate;
    auto latency_in_samples = (double)(_plugin->_ext._latency->get(_plugin->_plugin));
    Float64 latencytime = latency_in_samples / samplerate;

    return latencytime;
  }
  return 0.0;
}

Float64 WrapAsAUV2::GetTailTime()
{
  if (_plugin && _plugin->_ext._tail)
  {
    auto samplerate = this->GetStreamFormat(kAudioUnitScope_Output, 0).mSampleRate;
    auto tail = _plugin->_ext._tail->get(_plugin->_plugin);
    // [Freqlab Nova] CLAP's UINT32_MAX is an infinite tail, and a format without a rate yet
    // has no tail to convert.
    if (tail == UINT32_MAX) return std::numeric_limits<Float64>::infinity();
    if (!(samplerate > 0.0)) return 0.0;
    return (double)tail / samplerate;
  }
  return 0.0;
}

OSStatus WrapAsAUV2::GetPropertyInfo(AudioUnitPropertyID inID, AudioUnitScope inScope,
                                     AudioUnitElement inElement, UInt32 &outDataSize, bool &outWritable)
{
  if (inScope == kAudioUnitScope_Global)
  {
    // [Freqlab Nova] detail/auv2/nova_properties.asinclude.cpp
    if (OSStatus status; novaGetPropertyInfo(inID, outDataSize, outWritable, status)) return status;
    switch (inID)
    {
      // Hosts (Logic) send MPE only to a unit that says it takes it, which a CLAP
      // says with the MIDI-MPE dialect on its note input.
      case kAudioUnitProperty_SupportsMPE:
        outWritable = false;
        outDataSize = sizeof(UInt32);
        return noErr;
      case kAudioUnitProperty_AUHostIdentifier:
        // Advertise the writable property so hosts can identify themselves after creation.
        outWritable = true;
        outDataSize = sizeof(AUHostVersionIdentifier);
        return noErr;
      case kAudioUnitProperty_ParameterStringFromValue:
        if (inScope == kAudioUnitScope_Global)
        {
          outDataSize = sizeof(AudioUnitParameterStringFromValue);
          outWritable = true;
          return noErr;
        }
        break;
      case kMusicDeviceProperty_InstrumentCount:
        outDataSize = sizeof(UInt32);
        outWritable = false;
        return noErr;
        break;
      case kAudioUnitProperty_BypassEffect:
        // case kAudioUnitProperty_InPlaceProcessing:
        //
        // Only when the plugin can actually do it. Render() has no bypass
        // branch - the CLAP is processed whatever the property says - so the
        // whole of the wrapper's bypass is SetBypassEffect() writing the
        // plugin's bypass parameter. A CLAP that declares none cannot be
        // bypassed at all, and advertising the property anyway leaves the host
        // showing a bypassed effect that is still processing. Refusing it
        // sends the host to its own way of bypassing an insert.
        if (_bypassParamID == CLAP_INVALID_ID) return kAudioUnitErr_InvalidProperty;
        outWritable = true;
        outDataSize = sizeof(UInt32);
        return noErr;
      case kAudioUnitProperty_OfflineRender:
        outWritable = true;
        outDataSize = sizeof(UInt32);
        return noErr;
#ifdef DUAL_SCHEDULING_ENABLED
      case kMusicDeviceProperty_DualSchedulingMode:
        outWritable = true;
        outDataSize = sizeof(UInt32);
        return noErr;
        break;
#endif
      case kMusicDeviceProperty_SupportsStartStopNote:
        outWritable = true;
        outDataSize = sizeof(UInt32);
        return noErr;
        break;

      // ARA is only advertised when the CLAP has the ARA extension
      case kAudioUnitProperty_ARAFactory:
        if (!_plugin || !_plugin->_ext._ara) return kAudioUnitErr_InvalidProperty;
        outWritable = false;
        outDataSize = sizeof(ARAAudioUnitFactory);
        return noErr;
      case kAudioUnitProperty_ARAPlugInExtensionBindingWithRoles:
        if (!_plugin || !_plugin->_ext._ara) return kAudioUnitErr_InvalidProperty;
        outWritable = false;
        outDataSize = sizeof(ARAAudioUnitPlugInExtensionBinding);
        return noErr;
      case kAudioUnitProperty_ARAPlugInExtensionBinding:
        if (!_plugin || !_plugin->_ext._ara) return kAudioUnitErr_InvalidProperty;
        outWritable = false;
        // ARA 1 hosts pass the struct without the role fields
        outDataSize = offsetof(ARAAudioUnitPlugInExtensionBinding, knownRoles);
        return noErr;

      case kAudioUnitProperty_CocoaUI:
        if (!_plugin->_ext._gui) return kAudioUnitErr_InvalidProperty;
        if (!_plugin->_ext._gui->is_api_supported(_plugin->_plugin, CLAP_WINDOW_API_COCOA, false))
          return kAudioUnitErr_InvalidProperty;
        outWritable = false;
        outDataSize = sizeof(struct AudioUnitCocoaViewInfo);
        return noErr;
        break;

      case kAudioUnitProperty_MIDIOutputCallbackInfo:
        outDataSize = sizeof(CFArrayRef);
        outWritable = false;
        return noErr;
        break;
      case kAudioUnitProperty_MIDIOutputCallback:
        outWritable = true;
        outDataSize = sizeof(AUMIDIOutputCallbackStruct);
        return noErr;
        break;
#if AUSDK_MIDI2_AVAILABLE
      case kAudioUnitProperty_AudioUnitMIDIProtocol:
        outWritable = false;
        outDataSize = sizeof(SInt32);
        return noErr;
        break;
      case kAudioUnitProperty_MIDIOutputEventListCallback:
        outWritable = true;
        outDataSize = sizeof(AUMIDIEventListBlock);
        return noErr;
        break;
      case kAudioUnitProperty_HostMIDIProtocol:
        outWritable = true;
        outDataSize = sizeof(SInt32);
        return noErr;
        break;
#endif

        // custom
      case kAudioUnitProperty_ClapWrapper_UIConnection_id:
        outWritable = false;
        outDataSize = sizeof(free_audio::auv2_wrapper::ui_connection);
        return noErr;
        break;
      default:
        break;
    }
  }
  return Base::GetPropertyInfo(inID, inScope, inElement, outDataSize, outWritable);
}

OSStatus WrapAsAUV2::GetProperty(AudioUnitPropertyID inID, AudioUnitScope inScope,
                                 AudioUnitElement inElement, void *outData)
{
  if (inScope == kAudioUnitScope_Global)
  {
    // [Freqlab Nova] detail/auv2/nova_properties.asinclude.cpp
    if (OSStatus status; novaGetProperty(inID, outData, status)) return status;
    switch (inID)
    {
      case kAudioUnitProperty_SupportsMPE:
        *static_cast<UInt32 *>(outData) =
            (_midi_supported_dialects & CLAP_NOTE_DIALECT_MIDI_MPE) ? 1 : 0;
        return noErr;
      case kAudioUnitProperty_ParameterStringFromValue:
      {
        //         _plugin->_ext._params->value_to_text(
        auto guarantee_mainthread = _plugin->AlwaysMainThread();

        char buf[200];
        auto p = (AudioUnitParameterStringFromValue *)(outData);
        double value = *p->inValue;
        if (_plugin->_ext._params->value_to_text(_plugin->_plugin, p->inParamID, value, buf, 200))
        {
          p->outString = CFStringCreateWithCString(NULL, buf, kCFStringEncodingUTF8);
          return noErr;
        }
        return kAudioUnitErr_InvalidProperty;
      }
      break;
      case kMusicDeviceProperty_InstrumentCount:
        if (inScope != kAudioUnitScope_Global)
        {
          return kAudioUnitErr_InvalidScope;
        }
        // For a MusicDevice that doesn't support separate instruments (ie. is mono-timbral)
        // then this call should return an instrument count of zero and noErr
        *static_cast<UInt32 *>(outData) = 0;
        if (_autype == AUV2_Type::aumu_musicdevice) return noErr;
        return kAudioUnitErr_InvalidProperty;
        // return  GetInstrumentCount(*static_cast<UInt32*>(outData));

      case kAudioUnitProperty_BypassEffect:
        LOGDETAIL("[clap-wrapper] auv2: host read BypassEffect={}", IsBypassEffect() ? 1 : 0);
        *static_cast<UInt32 *>(outData) = (IsBypassEffect() ? 1 : 0);  // NOLINT
        return noErr;
      case kAudioUnitProperty_OfflineRender:
        *static_cast<UInt32 *>(outData) = (_offlineRender ? 1 : 0);
        return noErr;
        //    case kAudioUnitProperty_InPlaceProcessing:
        //      *static_cast<UInt32*>(outData) = (mProcessesInPlace ? 1 : 0); // NOLINT
        //      return noErr;
      case kAudioUnitProperty_ClapWrapper_UIConnection_id:
        _uiconn._plugin = _plugin.get();
        _uiconn._mainThreadMutex = _mainThreadMutex;
        _uiconn._window = nullptr;
        _uiconn._registerWindow = [this](auto *x, auto *y)
        {
          this->_uiconn._window = x;
          this->_uiconn._canary = y;
        };
        _uiconn._createWindow = [this]
        {
          // A host may replace the Cocoa view after a transient detach. The CLAP GUI remains alive
          // across that detach so the new view should reparent it, not create a second GUI instance.
          if (this->_uiIsOpened)
          {
            LOGINFO("[clap-wrapper] AUv2 reusing CLAP GUI for replacement Cocoa view");
            return;
          }
          this->_uiIsOpened = true;
          _plugin->_ext._gui->create(_plugin->_plugin, CLAP_WINDOW_API_COCOA, false);
        };
        _uiconn._destroyWindow = [this](clap_window_t *window, uint32_t *canary, const char *reason)
        {
          if (this->_uiconn._window != window || this->_uiconn._canary != canary)
          {
            LOGINFO("[clap-wrapper] AUv2 ignoring stale CLAP GUI destroy: reason={}",
                    reason ? reason : "unknown");
            return false;
          }

          LOGINFO("[clap-wrapper] AUv2 destroying CLAP GUI: reason={}", reason ? reason : "unknown");
          // this must exist
          _plugin->_ext._gui->destroy(_plugin->_plugin);

          // Nothing may message the view after this point: onIdle() services
          // parked resize requests through it, and the view is on its way out.
          this->_uiconn._window = nullptr;
          this->_uiIsOpened = false;
          if (this->_uiconn._canary)
          {
            *(this->_uiconn._canary) = 0;
            this->_uiconn._canary = nullptr;
          }
          return true;
        };
        // [Freqlab Nova] for the view to show and hide the GUI only while it is the GUI's.
        _uiconn._ownsWindow = [this](clap_window_t *window, uint32_t *canary)
        { return this->_uiconn._window == window && this->_uiconn._canary == canary; };
        *static_cast<ui_connection *>(outData) = _uiconn;
        return noErr;

      // ARA: the host passes the struct in with the magic number set and reads the result
      // from the same struct (like AudioUnitParameterStringFromValue)
      case kAudioUnitProperty_ARAFactory:
      {
        if (!_plugin || !_plugin->_ext._ara) return kAudioUnitErr_InvalidProperty;
        auto *p = static_cast<ARAAudioUnitFactory *>(outData);
        if (p->inOutMagicNumber != kARAAudioUnitMagic) return kAudioUnitErr_InvalidPropertyValue;
        auto guarantee_mainthread = _plugin->AlwaysMainThread();
        p->outFactory = _plugin->_ext._ara->get_factory(_plugin->_plugin);
        if (!p->outFactory) return kAudioUnitErr_InvalidProperty;
        return noErr;
      }
      case kAudioUnitProperty_ARAPlugInExtensionBindingWithRoles:
      case kAudioUnitProperty_ARAPlugInExtensionBinding:
      {
        if (!_plugin || !_plugin->_ext._ara) return kAudioUnitErr_InvalidProperty;
        auto *p = static_cast<ARAAudioUnitPlugInExtensionBinding *>(outData);
        if (p->inOutMagicNumber != kARAAudioUnitMagic) return kAudioUnitErr_InvalidPropertyValue;
        // binding is allowed once, before the unit is initialized - also when the plugin
        // refused the first attempt, the CLAP has been called already
        if (IsInitialized() || _araBound) return kAudioUnitErr_Initialized;
        _araBound = true;
        // the ARA 1 struct has no role fields, ARA 1 hosts use all three roles
        constexpr ARAPlugInInstanceRoleFlags allRoles =
            kARAPlaybackRendererRole | kARAEditorRendererRole | kARAEditorViewRole;
        const bool withRoles = (inID == kAudioUnitProperty_ARAPlugInExtensionBindingWithRoles);
        auto guarantee_mainthread = _plugin->AlwaysMainThread();
        p->outPlugInExtension = _plugin->_ext._ara->bind_to_document_controller(
            _plugin->_plugin, p->inDocumentControllerRef, withRoles ? p->knownRoles : allRoles,
            withRoles ? p->assignedRoles : allRoles);
        if (!p->outPlugInExtension) return kAudioUnitErr_InvalidPropertyValue;
        return noErr;
      }

      case kAudioUnitProperty_CocoaUI:
        LOGINFO("[clap-wrapper] Property: kAudioUnitProperty_CocoaUI {}",
                (_plugin) ? "plugin" : "no plugin");
        if (_plugin && _plugin->_ext._gui &&
            (_plugin->_ext._gui->is_api_supported(_plugin->_plugin, CLAP_WINDOW_API_COCOA, false)))
        {
          fillAudioUnitCocoaView(((AudioUnitCocoaViewInfo *)outData), _plugin);
          LOGINFO("[clap-wrapper] kAudioUnitProperty_CocoaUI complete");
          return noErr;  // sizeof(AudioUnitCocoaViewInfo);
        }
        else
        {
          LOGINFO("[clap-wrapper] Mysterious: kAudioUnitProperty_CocoaUI although now plugin ext");
          fillAudioUnitCocoaView(((AudioUnitCocoaViewInfo *)outData), _plugin);
          return noErr;
        }
        return kAudioUnitErr_InvalidProperty;
        break;
      case kAudioUnitProperty_MIDIOutputCallbackInfo:
        if (_midi_outports.size() > 0)
        {
          CFMutableArrayRef callbackArray =
              CFArrayCreateMutable(NULL, _midi_outports.size(), &kCFTypeArrayCallBacks);

          for (const auto &portinfo : _midi_outports)
          {
            CFStringRef str =
                CFStringCreateWithCString(NULL, portinfo->_info.name, kCFStringEncodingUTF8);
            CFArrayAppendValue(callbackArray, str);
          }

          CFArrayRef array = CFArrayCreateCopy(NULL, callbackArray);

          *(CFArrayRef *)outData = array;

          CFRelease(callbackArray);

          return noErr;
        }
        return kAudioUnitErr_InvalidProperty;
        break;
#ifdef DUAL_SCHEDULING_ENABLED
      case kMusicDeviceProperty_DualSchedulingMode:
        // yes we do
        // *static_cast<UInt32*>(outData) = 1;
        return noErr;
        break;
#endif
      case kMusicDeviceProperty_SupportsStartStopNote:
        // TODO: change this when figured out how the NoteParamsControlValue actually do work.
        *static_cast<UInt32 *>(outData) = 1;
        return noErr;
        break;
#if AUSDK_MIDI2_AVAILABLE
      case kAudioUnitProperty_AudioUnitMIDIProtocol:
        // the protocol we want our MIDI input delivered in: MIDI 2.0 only when
        // the hosted plugin actually prefers the MIDI2 note dialect, otherwise
        // MIDI 1.0 so everything flows through the (richer) MIDI1 translation.
        *static_cast<SInt32 *>(outData) =
            (_midi_preferred_dialect == CLAP_NOTE_DIALECT_MIDI2) ? kMIDIProtocol_2_0 : kMIDIProtocol_1_0;
        return noErr;
        break;
#endif
      default:
        break;
    }
  }
  return Base::GetProperty(inID, inScope, inElement, outData);
}
OSStatus WrapAsAUV2::SetProperty(AudioUnitPropertyID inID, AudioUnitScope inScope,
                                 AudioUnitElement inElement, const void *inData, UInt32 inDataSize)
{
  if (inScope == kAudioUnitScope_Global)
  {
    // [Freqlab Nova] detail/auv2/nova_properties.asinclude.cpp
    if (OSStatus status; novaSetProperty(inID, inData, inDataSize, status)) return status;
    switch (inID)
    {
      case kAudioUnitProperty_AUHostIdentifier:
      {
        if (!inData || inDataSize < sizeof(AUHostVersionIdentifier))
          return kAudioUnitErr_InvalidPropertyValue;
        // The adapter copies the CFString during this call; the host retains ownership.
        if (_plugin && _plugin->_plugin && _plugin->_plugin->get_extension)
        {
          const auto *plugin = _plugin->_plugin;
          const auto *extension = static_cast<const wrac_au_host_identifier_t *>(
              plugin->get_extension(plugin, WRAC_AU_HOST_IDENTIFIER));
          if (extension &&
              !extension->set(plugin, static_cast<const AUHostVersionIdentifier *>(inData)->hostName))
            return kAudioUnitErr_InvalidPropertyValue;
        }
        return noErr;
      }
      case kAudioUnitProperty_BypassEffect:
      {
        if (inDataSize < sizeof(UInt32))
        {
          return kAudioUnitErr_InvalidPropertyValue;
        }

        const bool tempNewSetting = *static_cast<const UInt32 *>(inData) != 0;
        LOGDETAIL("[clap-wrapper] auv2: host set BypassEffect={} (was {})", tempNewSetting ? 1 : 0,
                  IsBypassEffect() ? 1 : 0);
        // we're changing the state of bypass
        if (tempNewSetting != IsBypassEffect())
        {
          if (!tempNewSetting && IsBypassEffect() && IsInitialized())
          {  // turning bypass off and we're initialized
            // Reset the CLAP processor's audio history before resuming from bypass.
            Reset(kAudioUnitScope_Global, 0);
          }
          SetBypassEffect(tempNewSetting);
        }
        return noErr;
      }
      //    case kAudioUnitProperty_InPlaceProcessing:
      //      mProcessesInPlace = *static_cast<const UInt32*>(inData) != 0;
      //      return noErr;
      break;
      case kAudioUnitProperty_OfflineRender:
      {
        if (inDataSize < sizeof(UInt32)) return kAudioUnitErr_InvalidPropertyValue;
        const bool offline = *static_cast<const UInt32 *>(inData) != 0;
        LOGDETAIL("[clap-wrapper] auv2: host set OfflineRender={} (was {})", offline ? 1 : 0,
                  _offlineRender ? 1 : 0);
        if (offline != _offlineRender)
        {
          _offlineRender = offline;
          applyRenderMode();
        }
        return noErr;
      }
      case kAudioUnitProperty_MIDIOutputCallbackInfo:
        // this is actually read only
        return noErr;
        break;
#if AUSDK_MIDI2_AVAILABLE
      case kAudioUnitProperty_MIDIOutputEventListCallback:
      {
        if (inDataSize < sizeof(AUMIDIEventListBlock)) return kAudioUnitErr_InvalidPropertyValue;
        AUMIDIEventListBlock newblk = nullptr;
        if (inData)
        {
          auto blk = *static_cast<const AUMIDIEventListBlock *>(inData);
          if (blk) newblk = Block_copy(blk);
        }
        // Render may be invoking the current block on the audio thread right now:
        // swap atomically and retire the old block instead of releasing it here.
        // Retired blocks are released in deactivateCLAP()/~WrapAsAUV2.
        auto oldblk = _midioutput_hosteventlistblock.exchange(newblk);
        if (oldblk) _retiredEventListBlocks.push_back(oldblk);
        return noErr;
      }
      case kAudioUnitProperty_HostMIDIProtocol:
        if (inDataSize < sizeof(SInt32)) return kAudioUnitErr_InvalidPropertyValue;
        _host_midi_protocol = static_cast<MIDIProtocolID>(*static_cast<const SInt32 *>(inData));
        return noErr;
        break;
#else
      case kAudioUnitProperty_MIDIOutputEventListCallback:
        break;
#endif
      case kAudioUnitProperty_MIDIOutputCallback:
        if (inDataSize < sizeof(AUMIDIOutputCallbackStruct)) return kAudioUnitErr_InvalidPropertyValue;

        if (inData)
        {
          _midioutput_hostcallback = *static_cast<const AUMIDIOutputCallbackStruct *>(inData);
        }
        else
        {
          _midioutput_hostcallback.midiOutputCallback = nullptr;
          _midioutput_hostcallback.userData = nullptr;
        }
        return noErr;
        break;

#ifdef DUAL_SCHEDULING_ENABLED

      case kMusicDeviceProperty_DualSchedulingMode:
      {
        auto x = *static_cast<const UInt32 *>(inData);
        if (x > 0) LOGINFO("Host supports DualSchedulung Mode");
        _midi_dualscheduling_mode = (x != 0);
        return noErr;
      }
      break;
#endif
      case kMusicDeviceProperty_SupportsStartStopNote:
      {
        // TODO: we probably want to use start/stop note
        auto x = *static_cast<const UInt32 *>(inData);
        (void)x;
        return noErr;
      }
      break;

      default:
        break;
    }
  }
  auto xxx = Base::SetProperty(inID, inScope, inElement, inData, inDataSize);
  if (xxx == kAudioUnitErr_InvalidElement)
  {
    ;
  }
  return xxx;
}

OSStatus WrapAsAUV2::SetRenderNotification(AURenderCallback inProc, void *inRefCon)
{
  // activateCLAP();

  return Base::SetRenderNotification(inProc, inRefCon);
}

OSStatus WrapAsAUV2::RemoveRenderNotification(AURenderCallback inProc, void *inRefCon)
{
  // deactivateCLAP();
  return Base::RemoveRenderNotification(inProc, inRefCon);
}

void WrapAsAUV2::latency_changed()
{
  PropertyChanged(kAudioUnitProperty_Latency, kAudioUnitScope_Global, 0);
}

void WrapAsAUV2::tail_changed()
{
  // [audio-thread] in CLAP; PropertyChanged notifies the host's listeners
  // synchronously, so onIdle() sends it
  _tailChanged = true;
}

void WrapAsAUV2::addAudioBusFrom(int bus, const clap_audio_port_info_t *info, bool is_input)
{
  // add/set audio bus configuration from info to appropriate scope
  LOGINFO("[clap-wrapper]     - add bus {} : {}", bus, is_input ? "In" : "Out");
  if (is_input)
  {
    addInputBus(bus, info);
  }
  else
  {
    addOutputBus(bus, info);
  }
}

void WrapAsAUV2::addInputBus(int bus, const clap_audio_port_info_t *info)
{
  auto &busref = Input(bus);

  CFStringRef busNameString = CFStringCreateWithCString(NULL, info->name, kCFStringEncodingUTF8);
  busref.SetName(busNameString);
  CFRelease(busNameString);

  auto sf = busref.GetStreamFormat();
  sf.mChannelsPerFrame = info->channel_count;
  busref.SetStreamFormat(sf);
}
void WrapAsAUV2::addOutputBus(int bus, const clap_audio_port_info_t *info)
{
  auto &busref = Output(bus);

  CFStringRef busNameString = CFStringCreateWithCString(NULL, info->name, kCFStringEncodingUTF8);
  busref.SetName(busNameString);
  CFRelease(busNameString);

  auto sf = busref.GetStreamFormat();
  sf.mChannelsPerFrame = info->channel_count;
  busref.SetStreamFormat(sf);
}

std::vector<clap_audio_port_configuration_request_t> WrapAsAUV2::mainBusConfigurationRequests(
    uint32_t mainInChannels, uint32_t mainOutChannels, uint32_t nonMainChannels) const
{
  // One request per port, mirroring the VST3 wrapper's setBusArrangements
  // (wrapasvst3.cpp): main ports get the given counts, non-main ports keep
  // their current ones -- or, when nonMainChannels is non-zero, move to that.
  std::vector<clap_audio_port_configuration_request_t> requests;
  auto addRequest = [&requests](bool isInput, uint32_t port, uint32_t channels)
  {
    clap_audio_port_configuration_request_t request{};
    request.is_input = isInput;
    request.port_index = port;
    request.channel_count = channels;
    request.port_type =
        (channels == 1) ? CLAP_PORT_MONO : ((channels == 2) ? CLAP_PORT_STEREO : nullptr);
    request.port_details = nullptr;
    requests.push_back(request);
  };

  auto const nonMain = [nonMainChannels](uint32_t current)
  { return nonMainChannels ? nonMainChannels : current; };

  for (size_t i = 0; i < _inputPortCache.size(); ++i)
    addRequest(true, static_cast<uint32_t>(i),
               _inputPortCache[i].isLead ? mainInChannels : nonMain(_inputPortCache[i].channelCount));
  for (size_t i = 0; i < _outputPortCache.size(); ++i)
    addRequest(false, static_cast<uint32_t>(i),
               _outputPortCache[i].isLead ? mainOutChannels : nonMain(_outputPortCache[i].channelCount));

  return requests;
}

void WrapAsAUV2::recordBusChannelCounts(ChannelCapsCache &caps) const
{
  auto ap = _plugin->_ext._audioports;
  auto pl = _plugin->_plugin;
  caps.inputBusChannels.clear();
  caps.outputBusChannels.clear();
  caps.inputBusLayouts.clear();
  caps.outputBusLayouts.clear();
  for (bool isInput : {true, false})
  {
    const auto count = ap->count(pl, isInput);
    for (uint32_t i = 0; i < count; ++i)
    {
      clap_audio_port_info inf;
      ap->get(pl, i, isInput, &inf);
      (isInput ? caps.inputBusChannels : caps.outputBusChannels).push_back(inf.channel_count);
      (isInput ? caps.inputBusLayouts : caps.outputBusLayouts).push_back(readBusLayout(isInput, i, inf));
    }
  }
}

// Ports past the AU element counts (set by scanAudioPorts) are cached but
// get no bus; the process adapter clamps to the element counts the same way.
void WrapAsAUV2::refreshPortCachesAndBusses()
{
  auto ap = _plugin->_ext._audioports;
  auto pl = _plugin->_plugin;
  const size_t numInputElements = Inputs().GetNumberOfElements();
  const size_t numOutputElements = Outputs().GetNumberOfElements();

  _inputPortCache.clear();
  const auto numAudioInputs = ap->count(pl, true);
  for (uint32_t i = 0; i < numAudioInputs; ++i)
  {
    clap_audio_port_info inf;
    ap->get(pl, i, true, &inf);
    _inputPortCache.push_back({inf.channel_count, (inf.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0});
    _inputPortCache.back().layout = readBusLayout(true, i, inf);
    if (i < numInputElements) addInputBus(static_cast<int>(i), &inf);
  }
  markLeadPort(_inputPortCache);

  _outputPortCache.clear();
  const auto numAudioOutputs = ap->count(pl, false);
  for (uint32_t i = 0; i < numAudioOutputs; ++i)
  {
    clap_audio_port_info inf;
    ap->get(pl, i, false, &inf);
    _outputPortCache.push_back({inf.channel_count, (inf.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0});
    _outputPortCache.back().layout = readBusLayout(false, i, inf);
    if (i < numOutputElements) addOutputBus(static_cast<int>(i), &inf);
  }
  markLeadPort(_outputPortCache);
}

bool WrapAsAUV2::applyConfigurationFromBusFormats()
{
  // Nothing to reconcile unless the PostConstructor probe found alternate
  // layouts: without them ValidFormat pinned every bus to its port's count.
  if (_channelCapsCache.empty() || !_plugin->_ext._audioports ||
      !_plugin->_ext._configurable_audio_ports)
    return true;

  // What the host settled on, every bus of it. AU elements map 1:1 to the CLAP
  // ports scanned at PostConstructor, but a plugin that changes its port *count*
  // in apply_configuration can leave the caches longer than the element scopes,
  // and ausdk's Input()/Output() throw on an element that does not exist - so
  // never look past the element counts.
  //
  //   Every bus and not the main ones alone. ValidFormat vets one scope at a
  // time, because that is how a host sets formats, so it can only ask whether
  // *some* probed layout gives *that* bus that width - and a host can therefore
  // legally land on a combination no single layout has. Asking the plugin for
  // exactly what the host set is what turns that into a refusal here rather
  // than into an AU element whose channel count the active plugin's port does
  // not share, which the render path would then write past.
  bool mismatch = false;
  // only the diagnostic below reads these, and that compiles away at
  // CLAP_WRAPPER_LOGLEVEL=0
  [[maybe_unused]] uint32_t mainInChannels = 0, mainOutChannels = 0;

  const size_t numInputElements = Inputs().GetNumberOfElements();
  const size_t numOutputElements = Outputs().GetNumberOfElements();

  std::vector<clap_audio_port_configuration_request_t> requests;
  // \p layout is the probed layout the bus's AU channel layout tag stands for, when there
  // is one: the request then names it (surround channel map, ambisonic config), so a
  // plugin that has two layouts of one width - 7.1 and 5.1.2 - is told which.
  auto addRequest = [&requests](bool isInput, size_t port, uint32_t channels, const BusLayout *layout)
  {
    clap_audio_port_configuration_request_t request{};
    request.is_input = isInput;
    request.port_index = static_cast<uint32_t>(port);
    request.channel_count = channels;
    request.port_type =
        (channels == 1) ? CLAP_PORT_MONO : ((channels == 2) ? CLAP_PORT_STEREO : nullptr);
    request.port_details = nullptr;
    if (layout && layout->channels == channels && layout->portType)
    {
      if (!strcmp(layout->portType, CLAP_PORT_SURROUND) && layout->map.size() == channels)
      {
        request.port_type = CLAP_PORT_SURROUND;
        request.port_details = layout->map.data();
      }
      else if (!strcmp(layout->portType, CLAP_PORT_AMBISONIC))
      {
        request.port_type = CLAP_PORT_AMBISONIC;
        request.port_details = &layout->ambisonic;
      }
    }
    requests.push_back(request);
  };

  for (bool isInput : {true, false})
  {
    const auto &cache = isInput ? _inputPortCache : _outputPortCache;
    const size_t numElements = isInput ? numInputElements : numOutputElements;
    for (size_t i = 0; i < cache.size() && i < numElements; ++i)
    {
      const auto element = static_cast<AudioUnitElement>(i);
      const uint32_t channels = (isInput ? static_cast<ausdk::AUIOElement &>(Input(element))
                                         : static_cast<ausdk::AUIOElement &>(Output(element)))
                                    .GetStreamFormat()
                                    .mChannelsPerFrame;
      // A tag of the same width can still be another layout (7.1 vs 5.1.2).
      const auto tag = effectiveLayoutTag(isInput, element);
      const BusLayout *wanted = tag ? layoutForTag(isInput, element, tag, channels) : nullptr;
      mismatch |= (channels != cache[i].channelCount) || (wanted && !cache[i].layout.hasTag(tag));
      if (cache[i].isLead) (isInput ? mainInChannels : mainOutChannels) = channels;
      addRequest(isInput, i, channels, wanted);
    }
  }

  if (!mismatch) return true;

  const bool applied = _plugin->_ext._configurable_audio_ports->apply_configuration(
      _plugin->_plugin, requests.data(), static_cast<uint32_t>(requests.size()));

  if (!applied)
  {
    LOGINFO("[clap-wrapper] could not apply an audio port configuration for {}/{} channels",
            mainInChannels, mainOutChannels);
    return false;
  }

  // The port layout changed: refresh the snapshots and the bus names/formats
  // from the rescanned ports. The plugin is still deactivated here, so the
  // scan is legal.
  refreshPortCachesAndBusses();

  LOGINFO("[clap-wrapper] applied audio port configuration for {}/{} channels", mainInChannels,
          mainOutChannels);
  return true;
}

bool WrapAsAUV2::activateCLAP()
{
  if (_plugin)
  {
    assert(!_clapActive);
    // Reconcile the host-chosen bus formats with the plugin's port layout
    // before anything reads the ports: main thread, plugin deactivated. A
    // failure here must fail the activation: ValidFormat can only vet each
    // scope on its own (AU hosts set formats one SetProperty at a time), so
    // the host can legally land on an input/output *pair* the plugin
    // rejects - and activating anyway would size the AU render buffers
    // differently from the plugin's ports, which is a heap overrun in the
    // render path.
    if (!applyConfigurationFromBusFormats())
    {
      return false;
    }

    auto maxSampleFrames = Base::GetMaxFramesPerSlice();
    auto minSampleFrames = (maxSampleFrames >= 16) ? 16 : 1;
    _plugin->setBlockSizes(minSampleFrames, maxSampleFrames);
    _plugin->setSampleRate(Output(0).GetStreamFormat().mSampleRate);

    // set whenever the host changes it; once more here for a plugin that only reads it at activation
    applyRenderMode();

    // How long onIdle() waits before it decides the host has stopped rendering.
    // A fixed number of ticks cannot work: at 4096 frames and 44.1kHz a block is
    // 93ms, so a host that is rendering perfectly normally leaves gaps longer
    // than any small constant, and the idle tick would flush inside every one of
    // them -- stealing the scheduled automation SetParameter queues, offsets and
    // all. Three blocks is a gap no rendering host produces.
    const double sampleRate = std::max(Output(0).GetStreamFormat().mSampleRate, 1.0);
    const double blockMs = 1000.0 * static_cast<double>(maxSampleFrames) / sampleRate;
    const auto ticks = static_cast<uint32_t>(std::ceil(3.0 * blockMs / kIdleTickMs));
    _idleTicksBeforeFlush = std::max(kMinIdleTicksBeforeFlush, ticks);

    // the plugin's actually-declared audio port counts (0 when it has no
    // audio-ports extension); these may be fewer than the AU element counts
    uint32_t clapAudioInputs = 0, clapAudioOutputs = 0;
    if (_plugin->_ext._audioports)
    {
      clapAudioInputs = _plugin->_ext._audioports->count(_plugin->_plugin, true);
      clapAudioOutputs = _plugin->_ext._audioports->count(_plugin->_plugin, false);
    }

    {
      // Built and configured under the lock: every other path that queues onto
      // the adapter checks the pointer under it, and must not find one that is
      // half set up (setupProcessing clears the event queue as it goes).
      ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);

      // Whatever the host set while the plugin was deactivated is queued on the
      // flush adapter (see SetParameter), and the idle tick may not have had a
      // chance to deliver it: a host restoring a project sets
      // kAudioUnitProperty_BypassEffect and then calls Initialize right behind
      // it, with no idle tick in between. Deliver it now, while the plugin is
      // still inactive and clap_plugin_params.flush() is therefore
      // [main-thread] -- the thread every caller of this function guarantees
      // (Initialize(), and the restart and request_process paths in onIdle()).
      // Nothing else can be inside the plugin: _initialized is false, so
      // Render() returns before touching it, and the idle flush is the caller
      // or holds this same lock. Ordered before activate() on purpose: the
      // plugin then activates already holding the value, instead of being
      // handed it in its first process() cycle.
      if (_flushAdapter)
      {
        auto guarantee_mainthread = _plugin->AlwaysMainThread();
        _flushAdapter->flush();
      }

      if (!_processAdapter) _processAdapter = std::make_unique<Clap::AUv2::ProcessAdapter>();
      _processAdapter->setupProcessing(Inputs(), Outputs(), _plugin->_plugin, _plugin->_ext._params,
                                       this, &_parametertree, this, maxSampleFrames,
                                       _midi_preferred_dialect, _midi_supported_dialects,
                                       clapAudioInputs, clapAudioOutputs);
      // the plugin's channels in its own order, whatever the AU tag's is
      applyChannelOrder();
      // The deactivated-state flush adapter has no further use: its parameter
      // events have just been delivered, and the gestures it was tracking belong
      // to the real one now.
      _flushAdapter.reset();
    }

    if (!_plugin->activate())
    {
      // Take the process adapter built above back down: with no active plugin
      // behind it, nothing would ever drain what SetParameter queues on it.
      deactivateCLAP();
      return false;
    }
    _clapActive = true;

    _clapProcessing = _plugin->start_processing();
    if (!_clapProcessing)
    {
      deactivateCLAP();
      return false;
    }
    _initialized = true;
    return true;
  }
  return false;
}

void WrapAsAUV2::deactivateCLAP()
{
  if (_plugin)
  {
    {
      // Under the lock: SetParameter and the MIDI entry points test this
      // pointer and then use it, and the idle tick may be inside a flush on it.
      ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
      _initialized = false;

      // Stand the deactivated-state adapter up here, on the main thread, rather
      // than leaving SetParameter to build it on demand. AUBase calls
      // SetParameter from ScheduleParameter(), which is the render thread, and
      // between this reset and the matching activateCLAP() there is no process
      // adapter for it to queue on -- a window as long as the plugin takes to
      // rebuild its DSP. A render thread that had to allocate the replacement
      // would be allocating inside a real-time callback; finding one already
      // here makes it a queue push and nothing more.
      //
      // It is also where the process adapter's own backlog goes. Whatever the
      // host set since the last render or flush is still queued there, and
      // dropping the adapter would drop it: the host was told the value took,
      // and the plugin would never hear it. This is the same loss SetParameter
      // avoids while the CLAP is deactivated, at the other end of the window --
      // the moment the adapter goes away rather than the span when there is
      // none. Delivery is the deactivated path's job from here: the next idle
      // tick, or activateCLAP() ahead of clap_plugin.activate(), whichever
      // comes first, both on the main thread with the plugin inactive, which is
      // where clap_plugin_params.flush() is legal. Nothing is handed to the
      // plugin here -- it is still active until the deactivate() below, and a
      // flush at this point would have to claim the audio thread during
      // teardown.
      if (auto *flushAdapter = ensureFlushAdapter())
      {
        if (_processAdapter && _processAdapter->transferPendingParametersTo(*flushAdapter) > 0)
        {
          // Nothing else would ask: the transfer is not a SetParameter, and the
          // idle tick only flushes when something has asked it to.
          _requestedFlush = true;
        }
      }

      _processAdapter.reset();
    }
    if (_clapProcessing)
    {
      _plugin->stop_processing();
      _clapProcessing = false;
    }
    if (_clapActive)
    {
      _plugin->deactivate();
      _clapActive = false;
    }
  }
}

// Only when the AU itself is going away. A restart the plugin asked for cycles
// the CLAP underneath a still-initialized AU, and the host does not reinstall
// what it handed us through SetProperty -- so dropping these there would lose
// MIDI output for the rest of the session.
void WrapAsAUV2::releaseHostMIDIOutput()
{
  _midioutput_hostcallback = {nullptr, nullptr};
#if AUSDK_MIDI2_AVAILABLE
  // No render can run once the AU is uninitialized: drop the event-list block
  // too (a stale block would shadow a legacy callback installed on the next
  // initialization) and release everything retired by SetProperty swaps.
  if (auto blk = _midioutput_hosteventlistblock.exchange(nullptr)) Block_release(blk);
  for (auto blk : _retiredEventListBlocks) Block_release(blk);
  _retiredEventListBlocks.clear();
#endif
}

OSStatus WrapAsAUV2::Reset(AudioUnitScope scope, AudioUnitElement element)
{
  ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
  const auto result = Base::Reset(scope, element);
  if (result != noErr) return result;
  if (_processAdapter) _processAdapter->reset();
  if (_flushAdapter) _flushAdapter->reset();
  if (_initialized) _plugin->reset();
  return noErr;
}

OSStatus WrapAsAUV2::Render(AudioUnitRenderActionFlags &inFlags, const AudioTimeStamp &inTimeStamp,
                            UInt32 inFrames)
{
  // None of the flags a host may set on the way in mean "do not process":
  // DoNotCheckRenderArgs only tells AUBase to skip its argument checks, and an
  // input the upstream unit marked silent still has to reach a plugin that may
  // have a tail. Only the offline phases that are not a render pass are refused,
  // and this is not an offline unit, so they should never arrive at all.
  constexpr AudioUnitRenderActionFlags cannotProcess =
      kAudioOfflineUnitRenderAction_Preflight | kAudioOfflineUnitRenderAction_Complete;

  // try_lock, not lock: onIdle() can hold this across clap_plugin_params.flush(),
  // which is plugin code of unbounded duration. A block the render thread would
  // have had to wait for is a block it renders silent instead.
  std::unique_lock<ClapWrapper::detail::shared::SpinLock> processGuard(_processLock, std::try_to_lock);
  if (processGuard.owns_lock() && _initialized && !(inFlags & cannotProcess))
  {
    // do the render dance
    // The adapter hands these to PullInput, which ORs in whatever the upstream
    // unit reports -- including its own OutputIsSilence. Ours is set below, on
    // purpose; inheriting it would tell the host this plugin rendered silence.
    AudioUnitRenderActionFlags pullFlags = inFlags;
    Clap::AUv2::ProcessData data{pullFlags, inTimeStamp, inFrames, this};

    // retrieve musical information for this render block

    auto hcb = GetHostCallbackInfo();
    if (hcb.transportStateProc2)
    {
      data._AUtransportValid =
          (noErr == (hcb.transportStateProc2)(hcb.hostUserData, &data._isPlaying, &data._isRecording,
                                              &data._transportChanged, &data._currentSongPosInSeconds,
                                              &data._isLooping, &data._cycleStart, &data._cycleEnd));
    }
    else
    {
      data._isRecording = FALSE;

      data._AUtransportValid =
          (noErr == CallHostTransportState(&data._isPlaying, &data._transportChanged,
                                           &data._currentSongPosInSeconds, &data._isLooping,
                                           &data._cycleStart, &data._cycleEnd));
    }

    data._currentSongPosInSeconds /= std::max(_plugin->getSampleRate(), 1.0);  // just in case
    data._AUbeatAndTempoValid = (noErr == CallHostBeatAndTempo(&data._beat, &data._tempo));
    data._AUmusicalTimeValid =
        (noErr == CallHostMusicalTimeLocation(&data._offsetToNextBeat, &data._musicalNumerator,
                                              &data._musicalDenominator, &data._currentDownBeat));
    // Get output buffer list and extract the i/o buffer pointers.
    // The loop is done so that an arbitrary number of output busses
    // with an arbitrary number of output channels is mapped onto a
    // continuous array of float buffers for the VST process function

    auto it_is = _plugin->AlwaysAudioThread();

    _processAdapter->process(data);

    // This render carried whatever was queued in either direction, so the next
    // idle tick has nothing to make up for. See onIdle().
    _renderedSinceIdle = true;

    {
      for (auto &i : _midi_outports)
      {
        if (i->hasEvents())
        {
#if AUSDK_MIDI2_AVAILABLE
          // prefer the modern UMP/EventList path when the host provided one
          // (load once: SetProperty may swap the block concurrently)
          if (auto evtblock = _midioutput_hosteventlistblock.load())
          {
            auto evtlist = i->getMIDIEventList();
            [[maybe_unused]] OSStatus result =
                evtblock(static_cast<AUEventSampleTime>(inTimeStamp.mSampleTime),
                         static_cast<uint8_t>(i->_auport), evtlist);
            assert(result == noErr);
          }
          else
#endif
              if (_midioutput_hostcallback.midiOutputCallback)
          {
            auto userd = _midioutput_hostcallback.userData;
            auto pktlist = i->getMIDIPacketList();
            auto fn = _midioutput_hostcallback.midiOutputCallback;
            [[maybe_unused]] OSStatus result = (*fn)(userd, &inTimeStamp, i->_auport, pktlist);
            assert(result == noErr);
          }
        }
        i->clear();
      }
    }
    // currently, the output events a     re processed directly
    //    _processAdapter->foreachOutputEvent([this]
    //                                        ()
    //                                        {}
    //                                        );

    // The plugin rendered: whatever silence the host or an upstream unit
    // claimed on the way in does not describe this output.
    inFlags &= static_cast<AudioUnitRenderActionFlags>(~kAudioUnitRenderAction_OutputIsSilence);
  }
  else
  {
    // Nothing rendered this cycle (the CLAP is down while onIdle() cycles it for
    // a restart, or that tick still holds the process lock), and AUBase will not
    // silence anything for us: the AU stays initialized throughout, so
    // DoRenderBus copies the output element's cache into the host's buffer after
    // every noErr Render and returning without writing replays the last block.
    // Zero every output element, not just the bus being rendered - RenderBus
    // answers the others from their caches - and the silence flag on top is only
    // a hint. _renderedSinceIdle is left alone: the idle tick's flush still has
    // to make up for this block.
    const auto numOutputs = Outputs().GetNumberOfElements();
    for (UInt32 i = 0; i < numOutputs; ++i)
    {
      AudioBufferList &buffers = Output(i).PrepareBuffer(inFrames);
      for (UInt32 j = 0; j < buffers.mNumberBuffers; ++j)
      {
        std::memset(buffers.mBuffers[j].mData, 0, buffers.mBuffers[j].mDataByteSize);
      }
    }
    inFlags |= kAudioUnitRenderAction_OutputIsSilence;
  }
  return noErr;
}

#define NOTIFYDIRECT

/*
 NOTIFYDIRECT defined means that we send the events within the AUDIO thread.
 This works now fine in all hosts. The actualy strategy to pass it to the UI thread
 and automate it from there does not work. Investigation is needed.
 */

void WrapAsAUV2::onBeginEdit(clap_id id)
{
  _openGestures.fetch_add(1, std::memory_order_relaxed);

#ifdef NOTIFYDIRECT
  AudioUnitEvent myEvent;
  myEvent.mEventType = kAudioUnitEvent_BeginParameterChangeGesture;
  myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
  myEvent.mArgument.mParameter.mParameterID = (AudioUnitParameterID)id;
  myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
  myEvent.mArgument.mParameter.mElement = 0;
  AUEventListenerNotify(NULL, NULL, &myEvent);

#else
  _queueToUI.push(BeginEvent(id));
#endif
}

void WrapAsAUV2::onPerformEdit(const clap_event_param_value_t *value)
{
#ifdef NOTIFYDIRECT
  // A read-only parameter is a meter the plugin may write every block, and no host
  // records it. AUEventListenerNotify allocates inside AudioToolbox, so its values
  // take the idle-drained queue instead of the direct path.
  {
    auto p = _parametertree.find(value->param_id);
    if (p != _parametertree.end() && (p->second->info().flags & CLAP_PARAM_IS_READONLY))
    {
      _queueToUI.push(ValueEvent(value));
      return;
    }
  }
  Globals()->SetParameter(value->param_id, value->value);

  // A plugin that moves its own bypass - restoring a project, or a bypass
  // control in its own UI - has to move the host's bypass button with it, and
  // a parameter value change is not that: the button is a property. The queued
  // branch below has carried this since the bypass parameter was supported,
  // but NOTIFYDIRECT means that branch never runs.
  noteBypassParameterValue(value->param_id, value->value);
  AudioUnitEvent myEvent;
  myEvent.mEventType = kAudioUnitEvent_ParameterValueChange;
  myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
  myEvent.mArgument.mParameter.mParameterID = (AudioUnitParameterID)value->param_id;
  myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
  myEvent.mArgument.mParameter.mElement = 0;
  AUEventListenerNotify(NULL, NULL, &myEvent);
#else

  _queueToUI.push(ValueEvent(value));
#endif
}

void WrapAsAUV2::onEndEdit(clap_id id)
{
  // Never below zero: an end without a begin must not make a later gesture
  // look closed while it is still open.
  auto open = _openGestures.load(std::memory_order_relaxed);
  while (open > 0 && !_openGestures.compare_exchange_weak(open, open - 1, std::memory_order_relaxed))
  {
  }

#ifdef NOTIFYDIRECT
  AudioUnitEvent myEvent;
  myEvent.mEventType = kAudioUnitEvent_EndParameterChangeGesture;
  myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
  myEvent.mArgument.mParameter.mParameterID = (AudioUnitParameterID)id;
  myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
  myEvent.mArgument.mParameter.mElement = 0;
  AUEventListenerNotify(NULL, NULL, &myEvent);
#else
  _queueToUI.push(EndEvent(id));
#endif
}

void WrapAsAUV2::pushQueuedEventsToHost()
{
  queueEvent e;
  while (this->_queueToUI.pop(e))
  {
    switch (e._type)
    {
      case queueEvent::type::editstart:
      {
        AudioUnitEvent myEvent;
        myEvent.mEventType = kAudioUnitEvent_BeginParameterChangeGesture;
        myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
        myEvent.mArgument.mParameter.mParameterID = (AudioUnitParameterID)e._data._id;
        myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
        myEvent.mArgument.mParameter.mElement = 0;
        AUEventListenerNotify(NULL, NULL, &myEvent);
      }
      break;
      case queueEvent::type::editend:
      {
        AudioUnitEvent myEvent;
        myEvent.mEventType = kAudioUnitEvent_EndParameterChangeGesture;
        myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
        myEvent.mArgument.mParameter.mParameterID = (AudioUnitParameterID)e._data._id;
        myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
        myEvent.mArgument.mParameter.mElement = 0;
        AUEventListenerNotify(NULL, NULL, &myEvent);
      }
      break;
      case queueEvent::type::editvalue:
      {
        // `_data._id` is the wrong member here and always has been: a
        // ValueEvent fills `_data._value`, and `_id` aliases the event
        // header's `size` field, so every parameter in this branch was
        // addressed as 32. The two other wrappers read `_value.param_id`.
        const auto paramId = (AudioUnitParameterID)e._data._value.param_id;

        Globals()->SetParameter(paramId, e._data._value.value);
        noteBypassParameterValue(e._data._value.param_id, e._data._value.value);

        AudioUnitEvent myEvent;
        myEvent.mEventType = kAudioUnitEvent_ParameterValueChange;
        myEvent.mArgument.mParameter.mAudioUnit = GetComponentInstance();
        myEvent.mArgument.mParameter.mParameterID = paramId;
        myEvent.mArgument.mParameter.mScope = kAudioUnitScope_Global;
        myEvent.mArgument.mParameter.mElement = 0;
        AUEventListenerNotify(NULL, NULL, &myEvent);
      }
      break;
    }
  }
}

void WrapAsAUV2::onIdle()
{
  // Preserve pending work when a host lifecycle call owns the CLAP main-thread state.
  // Waiting here could block the real UI thread while host initialization waits for it.
  const std::unique_lock<ausdk::AUMutex> mainThreadGuard(*_mainThreadMutex, std::try_to_lock);
  if (!mainThreadGuard.owns_lock()) return;
  if (!_plugin) return;

  pushQueuedEventsToHost();

  if (_tailChanged.exchange(false))
  {
    PropertyChanged(kAudioUnitProperty_TailTime, kAudioUnitScope_Global, 0);
  }

  if (_presetListChanged.exchange(false))
  {
    // The crawl finished (or found more). Rebuild and tell the host to
    // re-read; PropertyChanged is main-thread work, which is why the crawl
    // thread only set a flag.
    {
      std::lock_guard<std::mutex> lock(_presetCacheMutex);
      _presetCacheBuilt = false;
    }
    rebuildPresetCache();
    PropertyChanged(kAudioUnitProperty_FactoryPresets, kAudioUnitScope_Global, 0);
  }

  if (_bypassChanged.exchange(false))
  {
    // The bypass moved from the plugin's side (see noteBypassParameterValue).
    // The host's own bypass button follows this property and nothing else, so
    // without it the button and the audio disagree until something else
    // happens to refresh it.
    LOGINFO("[clap-wrapper] auv2: bypass now {} (announced from the plugin side)",
            _isBypassed ? "on" : "off");
    PropertyChanged(kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0);
  }

  // Not while the plugin is in a parameter gesture. Logic records none of the
  // parameter changes of a gesture that the PresentPreset notification below
  // arrives in, as if it were a preset load - in Latch and Write the lane
  // keeps the value from before the touch. A plugin can easily get there:
  // the change that a gesture reports is often a change to its state as well,
  // and a mark_dirty() for it reaches onIdle() before the gesture has ended.
  // Once every gesture has ended the host has recorded what it needed, and the
  // notification goes out on the next idle tick.
  bool holdMarkDirty = false;
  if (_requestMarkDirty && _openGestures.load(std::memory_order_relaxed) > 0)
  {
    const auto now = std::chrono::steady_clock::now();
    if (!_markDirtyHeldSince) _markDirtyHeldSince = now;
    holdMarkDirty = now - *_markDirtyHeldSince < kMaxMarkDirtyHold;
  }

  if (!holdMarkDirty && _requestMarkDirty.exchange(false))
  {
    _markDirtyHeldSince.reset();

    // The plugin's state no longer matches what the host last read. Apple's
    // v2->v3 bridge turns this into a KVO notification on the AUAudioUnit's
    // fullState, so v3 hosts hear it too.
    PropertyChanged(kAudioUnitProperty_ClassInfo, kAudioUnitScope_Global, 0);
    // Logic Pro does not listen to ClassInfo: a plugin whose state is not
    // (only) its parameters changed, called mark_dirty, and Logic's Compare
    // button stayed dark. What Logic does hear is the preset changing, so that
    // is announced as well. The preset itself is unchanged, and a host that
    // reads it gets the same answer as before.
    PropertyChanged(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
  }

  if (_requestUICallback)
  {
    _requestUICallback = false;
    if (_plugin)
    {
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      _plugin->_plugin->on_main_thread(_plugin->_plugin);
    }
  }

  // A resize the plugin asked for off the main thread, parked by
  // gui_request_resize(). The exchange also drops a request whose editor has gone
  // away in the meantime.
  if (const auto packedSize = _requestedUISize.exchange(0); packedSize != 0 && _uiconn._window)
  {
    auto guarantee_mainthread = _plugin->AlwaysMainThread();
    auv2shared_mm_request_resize(_uiconn._window, packedSize >> 16, packedSize & 0xffff);
  }

  if (_requestRestart.exchange(false) && _plugin)
  {
    // AU has no host-facing "reinitialize me", but it needs none: the wrapper
    // owns the CLAP's activate/deactivate itself, so it can cycle it underneath
    // a still-initialized AU. The standalone does the same thing.
    auto guarantee_mainthread = _plugin->AlwaysMainThread();

    // The lock is held only long enough to close the door, not across the
    // rebuild. Render holds it for its whole body, so once it is acquired no
    // render is inside the process adapter; clearing _initialized under it
    // keeps the ones that follow out while the plugin is torn down and stood
    // back up. The AU stays initialized throughout, so those renders still
    // reach Render(), which zeroes the output (see the else branch there).
    bool wasInitialized;
    {
      ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
      wasInitialized = _initialized.exchange(false);
    }

    if (wasInitialized)
    {
      deactivateCLAP();
      // Cannot fail for the format-pair reason Initialize guards against:
      // the formats have not changed since the last successful activation.
      // If it fails anyway, _initialized stays false and renders are silent
      // until request_process() below or the host's next Initialize recovers.
      if (!activateCLAP())
      {
        LOGINFO("[clap-wrapper] restart: could not reactivate the plugin");
      }
    }
  }

  // After the restart branch on purpose: a restart asked for in the same tick
  // ends with the plugin activated and processing, which is what a wake would
  // have been asking for anyway.
  if (_requestProcess.exchange(false) && _plugin)
  {
    auto guarantee_mainthread = _plugin->AlwaysMainThread();

    // AU offers a plugin nothing like this: there is no way to make the host
    // start pulling Render(). What the wrapper does own is the CLAP's own
    // activate/start_processing pair, which it drives from AU Initialize() --
    // so if the AU is initialized and the CLAP is not running underneath it,
    // stand it back up. No lock is needed to decide that: activateCLAP()
    // publishes _initialized last, and a render that reads it false outputs
    // silence without touching the plugin.
    if (IsInitialized() && !_initialized)
    {
      activateCLAP();
    }

    // Whatever parameter traffic the request was really about is the flush
    // below's problem, in either direction: ask for one.
    _requestedFlush = true;
  }

  // The parameter flush.
  //
  // In CLAP a plugin can only push an output event -- a value its own editor
  // changed, the gesture around it -- from inside process() or flush(), and the
  // host's own parameter sets only reach the plugin the same way (SetParameter
  // queues them on the process adapter while the plugin is active, and on the
  // flush adapter while it is not). Both directions therefore stop dead
  // whenever the host stops rendering, and AU hosts do stop: Logic will not run
  // a track it knows carries no signal, and an initialized unit can sit there
  // for minutes without a single Render() call. The VST3 SDK's AU wrapper and
  // JUCE's never meet this because neither routes automation through the audio
  // cycle at all -- they call AUParameterSet/AUEventListenerNotify straight from
  // the editor callback. A CLAP has no equivalent to call, so the wrapper has to
  // do the pulling.
  //
  // _requestedFlush says there is something to pull. The plugin sets it through
  // param_request_flush(), which it may call at any moment and in any state --
  // it is not a statement about processing, just "I have parameter events" --
  // and SetParameter sets it for the other direction. What is left to decide
  // here is only whether a render is going to do the job first.
  //
  // One empty tick is not proof the host has stopped, and guessing wrong costs
  // something: the host schedules automation through SetParameter with a buffer
  // offset, so a flush that beat the next render to the queue would deliver
  // those values stripped of their offsets. How long to wait cannot be a
  // constant either - at 4096 frames and 44.1kHz a block is 93ms, so a host
  // rendering perfectly normally leaves gaps longer than any small number of
  // 10ms ticks. activateCLAP() sizes the wait at three blocks, which no
  // rendering host produces; once one really has stopped, the counter stays
  // saturated and a request is served on the very next tick.
  if (_renderedSinceIdle.exchange(false))
  {
    _idleTicksSinceRender = 0;
  }
  else if (_idleTicksSinceRender < _idleTicksBeforeFlush)
  {
    ++_idleTicksSinceRender;
  }

  if (_requestedFlush && _idleTicksSinceRender >= _idleTicksBeforeFlush)
  {
    // Fences against Render() and against SetParameter, the queue's other
    // writer. While the plugin is active clap_plugin_params.flush() is
    // [audio-thread]; the lock is what makes the idle thread stand in for it.
    // It also keeps the single producer _queueToUI expects, since the output
    // events this flush pulls out go down the same path a render's would.
    ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);

    // Cleared before the work, not after: a request that arrives while the
    // plugin is inside flush() is about events this flush cannot have seen, and
    // has to survive into the next tick.
    _requestedFlush = false;

    if (_initialized && _processAdapter)
    {
      auto guarantee_audiothread = _plugin->AlwaysAudioThread();
      _processAdapter->flush();
    }
    else
    {
      // Deactivated: the real adapter does not exist, and flush() is
      // [main-thread] here. This is also the path that carries the host's
      // parameter sets on an uninitialized unit -- SetParameter queues them on
      // the flush adapter -- so it is a real delivery, not a courtesy call.
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      flushParameters();
    }
  }

  // Announce anything the flush just produced in this tick rather than the next.
  pushQueuedEventsToHost();
}

// The process adapter for the deactivated case: the real one lives between
// activateCLAP() and deactivateCLAP(), and this one is what SetParameter queues
// onto and flushParameters() flushes while the CLAP is inactive. Built on first
// use, and kept between flushes rather than built per call, the way the VST3
// wrapper builds its throwaway: a gesture the plugin opens in one deactivated
// flush and closes in the next has to find the same adapter, because that is
// where the open was recorded -- a close arriving at a fresh one is dropped, and
// the host stays armed on the parameter. activateCLAP() flushes and releases
// it. No audio is involved: a zero numMaxSamples skips the silent-stream
// buffers, and the plugin is handed no audio ports.
// Callers hold _processLock. Null when the plugin has no params extension,
// in which case there is nothing to queue and nothing to flush.
//
// Allocates on first use, so it must not be reached first from a render thread.
// It cannot be: deactivateCLAP() builds it as it drops the process adapter, so
// the restart window always has one ready, and the only other moment without a
// process adapter is before the first Initialize -- where the host is setting
// properties on an uninitialized unit from the main thread and no render exists
// to call ScheduleParameter at all.
Clap::AUv2::ProcessAdapter *WrapAsAUV2::ensureFlushAdapter()
{
  if (!_plugin || !_plugin->_ext._params) return nullptr;

  if (!_flushAdapter)
  {
    _flushAdapter = std::make_unique<Clap::AUv2::ProcessAdapter>();
    _flushAdapter->setupProcessing(Inputs(), Outputs(), _plugin->_plugin, _plugin->_ext._params, this,
                                   &_parametertree, this, 0, _midi_preferred_dialect,
                                   _midi_supported_dialects, 0, 0);
  }
  return _flushAdapter.get();
}

// Flushes the deactivated-case adapter: clap_plugin_params.flush() is
// [main-thread] exactly while the plugin is inactive. Callers check
// _initialized under _processLock.
void WrapAsAUV2::flushParameters()
{
  if (auto *flushAdapter = ensureFlushAdapter())
  {
    flushAdapter->flush();
  }
}

OSStatus WrapAsAUV2::SaveState(CFPropertyListRef *ptPList)
{
  if (!ptPList) return kAudioUnitErr_InvalidParameter;

  if (!_plugin) return kAudioUnitErr_Uninitialized;

  auto guarantee_mainthread = _plugin->AlwaysMainThread();

  if (!_plugin->_ext._state)
  {
    return AUBase::SaveState(ptPList);
  }
  else
  {
    Clap::StateMemento chunk;
    _plugin->_ext._state->save(_plugin->_plugin, chunk);

#if DICTIONARY_STREAM_FORMAT_JUCE
    auto err = ausdk::AUBase::SaveState(ptPList);
    if (err != noErr) return err;

    CFDataRef tData = CFDataCreate(0, (UInt8 *)chunk.data(), chunk.size());
    CFMutableDictionaryRef dict = (CFMutableDictionaryRef)*ptPList;

    CFDictionarySetValue(dict, CFSTR("jucePluginState"), tData);
    CFRelease(tData);
    chunk.clear();
#else
    CFDataRef tData = CFDataCreate(0, (UInt8 *)chunk.data(), chunk.size());
    const AudioComponentDescription desc = GetComponentDescription();

    auto dict = ausdk::Owned<CFMutableDictionaryRef>::from_create(CFDictionaryCreateMutable(
        nullptr, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks));

    // first step -> save the version to the data ref
    SInt32 value = 0;  // kCurrentSavedStateVersion;

    AddNumToDictionary(*dict, CFSTR(kAUPresetVersionKey), value);

    // second step -> save the component type, subtype, manu to the data ref
    value = static_cast<SInt32>(desc.componentType);
    AddNumToDictionary(*dict, CFSTR(kAUPresetTypeKey), value);

    value = static_cast<SInt32>(desc.componentSubType);
    AddNumToDictionary(*dict, CFSTR(kAUPresetSubtypeKey), value);

    value = static_cast<SInt32>(desc.componentManufacturer);
    AddNumToDictionary(*dict, CFSTR(kAUPresetManufacturerKey), value);

    CFDictionarySetValue(*dict, CFSTR(kAUPresetDataKey), tData);
    CFRelease(tData);
    chunk.clear();

    // The name is the present preset's, as AUBase::SaveState writes it: the
    // factory preset the host or the plugin chose last, or the name of the
    // state restored last.
    AUPreset present{};
    if (DispatchGetProperty(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0, &present) ==
            noErr &&
        present.presetName)
    {
      CFDictionarySetValue(*dict, CFSTR(kAUPresetNameKey), present.presetName);
      CFRelease(present.presetName);  // retained for the caller
    }

    *ptPList = static_cast<CFPropertyListRef>(dict.release());  // transfer ownership
#endif
  }

  return noErr;
}

OSStatus WrapAsAUV2::RestoreState(CFPropertyListRef plist)
{
  if (!plist) return kAudioUnitErr_InvalidParameter;

  if (!_plugin) return kAudioUnitErr_Uninitialized;

  auto guarantee_mainthread = _plugin->AlwaysMainThread();

  if (!_plugin->_ext._state)
  {
    return AUBase::RestoreState(plist);
  }

  auto restoreClapState = [this](Clap::StateMemento &chunk) -> OSStatus
  {
    // The adapter owns the recall boundary so parsing and host callbacks run
    // outside the process lock, while failed loads retain pending host edits.
    // [Freqlab Nova] An inactive plugin's edits wait on the flush adapter, so the
    // boundary is drawn there too. Loaded straight, the state could meet an idle
    // flush on the main thread handing the plugin edits made before the load,
    // and whichever wrote a value last kept it.
    Clap::AUv2::ProcessAdapter *adapter = _processAdapter.get();
    if (!adapter)
    {
      ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
      adapter = ensureFlushAdapter();
    }
    const bool loaded = adapter ? adapter->restoreState(*_plugin->_ext._state, chunk, _processLock)
                                : _plugin->_ext._state->load(_plugin->_plugin, chunk);
    // An idle flush during load may have held edits back and consumed its
    // request. Re-arm it so retained edits also reach plugins that do not render.
    _requestedFlush = true;
    if (!loaded) return kAudioUnitErr_InvalidPropertyValue;
    return noErr;
  };

  CFDictionaryRef tDict = CFDictionaryRef(plist);

  // Find 'data' key
  const void *pData = CFDictionaryGetValue(tDict, CFSTR(kAUPresetDataKey));
  if (!pData || CFGetTypeID(CFTypeRef(pData)) != CFDataGetTypeID())
  {
    return -1;
  }

  // The saved name becomes the present preset, as in AUBase::RestoreState, so
  // the next SaveState writes it again. Set before the state loads: a preset
  // the plugin reports as loaded from it takes its place.
  const void *pName = CFDictionaryGetValue(tDict, CFSTR(kAUPresetNameKey));
  const bool hasName = pName && CFGetTypeID(CFTypeRef(pName)) == CFStringGetTypeID();
  const CFStringRef restoredName = hasName ? static_cast<CFStringRef>(pName) : CFSTR("Untitled");

  // [Freqlab Nova] A restore announces the present preset only when it changes
  // it, and after the load, as AUBase::RestoreState announces it after restoring
  // the parameters. pluginval's AU host answers the announcement on its main
  // thread by reading every parameter and notifying the values it read; they
  // reach its parameter cache later, when the events are delivered. A host that
  // restores state from another thread and sets a parameter before each restore
  // (pluginval's state restoration tests) got the sweep from one restore while
  // it set the next value, and the sweep overwrote the next restore's values.
  // The host that set ClassInfo knows it did; a new name is still announced,
  // for its display.
  bool presetChanged = true;
  AUPreset present{};
  if (DispatchGetProperty(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0, &present) ==
      noErr)
  {
    presetChanged = present.presetNumber != -1 || !present.presetName ||
                    CFStringCompare(present.presetName, restoredName, 0) != kCFCompareEqualTo;
    if (present.presetName) CFRelease(present.presetName);  // retained for the caller
  }
  NewCustomPresetSet(AUPreset{-1, restoredName});
  auto announced = [this, presetChanged](OSStatus status)
  {
    if (presetChanged) PropertyChanged(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
    return status;
  };

  // [Freqlab Nova] An .aupreset that names one of the plugin's user presets by its file
  // ("nova-preset", with empty data) has the plugin load that file, as Nova's own AU backend
  // does.
  const void *presetFile = CFDictionaryGetValue(tDict, CFSTR("nova-preset"));
  if (presetFile && CFGetTypeID(CFTypeRef(presetFile)) == CFStringGetTypeID())
    return announced(loadNovaUserPreset(static_cast<CFStringRef>(presetFile)));

  /*
   * In the read side I fall through to default, whereas in the write
   * side I use an 'else' on the set of stream formats. This means
   * you at least try in case saved with an older wrapper version
   */
#if DICTIONARY_STREAM_FORMAT_JUCE
  /*
   * In the case when migrating from a JUCE AUv2 to a
   * clap-wrapper one, if you want to preserve state
   * you want to read the juce key from the dictionary.
   */
  CFDataRef juceData{nullptr};
  CFStringRef juceKey(
      CFStringCreateWithCString(kCFAllocatorDefault, "jucePluginState", kCFStringEncodingUTF8));
  bool valuePresent = CFDictionaryGetValueIfPresent(tDict, juceKey, (const void **)&juceData);
  CFRelease(juceKey);
  if (valuePresent && juceData)
  {
    LOGINFO("[clap-wrapper] Restoring from JUCE block");
    const int numBytes = (int)CFDataGetLength(juceData);
    if (numBytes > 0)
    {
      Clap::StateMemento chunk;
      UInt8 *streamData = (UInt8 *)(CFDataGetBytePtr(juceData));

      chunk.setData(streamData, numBytes);
      return announced(restoreClapState(chunk));
    }
    return announced(noErr);
  }
#endif

  CFDataRef tData = CFDataRef(pData);

  if (tData)
  {
    // Get length and ptr
    const long lLen = CFDataGetLength(tData);
    UInt8 *pData = (UInt8 *)(CFDataGetBytePtr(tData));
    if (lLen > 0 && pData)
    {
      Clap::StateMemento chunk;
      chunk.setData(pData, lLen);
      return announced(restoreClapState(chunk));
    }
  }
  return announced(noErr);
}

bool WrapAsAUV2::isEffectFacade()
{
  // Both scopes are placeholder-only (no CLAP audio ports behind them, yet an AU
  // element exists). PostConstructor only adds a placeholder input bus for effect
  // component types, so this identifies an effect (aufx) facade for a plugin that
  // declares no audio ports at all.
  return _inputPortCache.empty() && _outputPortCache.empty() && Inputs().GetNumberOfElements() > 0 &&
         Outputs().GetNumberOfElements() > 0;
}

bool WrapAsAUV2::ValidFormat(AudioUnitScope inScope, AudioUnitElement inElement,
                             const AudioStreamBasicDescription &inNewFormat)
{
  // Validate against the audio-port layout snapshotted at PostConstructor. We
  // must NOT scan the CLAP audio-ports extension here: hosts (e.g. Logic, auval)
  // call ValidFormat while the plugin is active, and CLAP only permits port
  // scanning while deactivated.
  if (inScope == kAudioUnitScope_Global)
  {
    return true;
  }

  // [Freqlab Nova] Float32 only, as AUBase::ValidFormat checks: the plugin is handed
  // data32 pointers, so a Float64 stream would be read and written as floats.
  if (!AUBase::ValidFormat(inScope, inElement, inNewFormat)) return false;

  const auto &cache = (inScope == kAudioUnitScope_Input) ? _inputPortCache : _outputPortCache;
  if (inElement >= cache.size())
  {
    // A placeholder silent bus (input or output) added in PostConstructor has no
    // CLAP port behind it. Only element 0 of a scope with no CLAP ports exists.
    if (!(cache.empty() && inElement == 0)) return false;

    // When BOTH scopes are placeholders the unit is an effect facade for a
    // plugin that declares no audio ports at all (see PostConstructor). Advertise
    // a fixed stereo layout and reject other channel counts, so auval / hosts
    // treat it as a plain stereo unit and don't init it into inconsistent
    // configurations. For a note device's lone silent output placeholder we stay
    // permissive so hosts may freely set the sample rate / channel count on that
    // unused bus (the channel count is all we gate here).
    if (isEffectFacade())
    {
      return inNewFormat.mChannelsPerFrame == kPlaceholderFacadeChannels;
    }
    return true;
  }

  if (inNewFormat.mChannelsPerFrame == cache[inElement].channelCount) return true;

  // Any bus additionally accepts a channel count that one of the probed
  // configurable-audio-ports layouts gives *that bus* — still validated against
  // the PostConstructor snapshots, never a live port scan. The matching
  // configuration is pushed into the plugin in activateCLAP
  // (applyConfigurationFromBusFormats), before it activates.
  //
  // Per bus, and not main busses only: a layout may move a sidechain along with
  // the main bus it belongs to, and a host configuring a track sets every bus.
  // Vetting the main ones alone meant advertising a mono layout and then
  // refusing mono on the sidechain that same layout had just moved.
  {
    // An alternate layout is accepted here on the promise that activateCLAP()
    // pushes it into the plugin before anything renders, and CLAP only allows
    // ports to be reconfigured while the plugin is deactivated. So once the AU
    // is initialized that promise cannot be kept: the only channel count still
    // valid is the one the ports actually have, which the equality above
    // already let through. A host wanting another layout has to uninitialize
    // first, which is the AU convention regardless.
    //
    // Accepting one anyway would be worse than refusing it. The AU element
    // would report a channel count the active plugin's port does not have, and
    // the process adapter - whose per-port pointer arrays were sized at
    // setupProcessing - would write past them on the next render. It is also
    // what auval tests: from an initialized 2/2 it sets the output to 1 and the
    // input to 3, and expects both to be turned away rather than to leave the
    // unit in a pair the plugin never advertised.
    if (IsInitialized()) return false;

    const bool isInput = (inScope == kAudioUnitScope_Input);
    for (const auto &caps : _channelCapsCache)
    {
      const auto &busses = isInput ? caps.inputBusChannels : caps.outputBusChannels;
      if (inElement < busses.size() && busses[inElement] == inNewFormat.mChannelsPerFrame) return true;
    }
  }
  return false;
}

OSStatus WrapAsAUV2::ChangeStreamFormat(AudioUnitScope inScope, AudioUnitElement inElement,
                                        const AudioStreamBasicDescription &inPrevFormat,
                                        const AudioStreamBasicDescription &inNewFormat)
{
  // LOGINFO("ChangedStreamFormat called {} {}", inScope, inNewFormat.mChannelsPerFrame);
  auto res = ausdk::AUBase::ChangeStreamFormat(inScope, inElement, inPrevFormat, inNewFormat);

  return res;
}

UInt32 WrapAsAUV2::SupportedNumChannels(const AUChannelInfo **outInfo)
{
  // Built from the PostConstructor snapshot rather than a live port scan (see
  // ValidFormat) so this is safe to call while the plugin is active.
  if (cinfo.empty() && !_channelCapsCache.empty())
  {
    // The PostConstructor probe found the plugin's accepted main-bus layouts
    // through clap.configurable-audio-ports: advertise exactly those (the
    // matching one is applied in activateCLAP once the host settles on it).
    // One entry per main-bus pair. The probe records a layout per *shape* it
    // got accepted, so the same pair can appear twice -- once with the non-main
    // busses left alone and once with them moved along -- and AUChannelInfo has
    // no way to say that, nor any need to: it describes main busses only.
    for (const auto &caps : _channelCapsCache)
    {
      auto const already =
          std::any_of(cinfo.begin(), cinfo.end(),
                      [&caps](const AUChannelInfo &seen)
                      {
                        return seen.inChannels == static_cast<SInt16>(caps.inputChannels) &&
                               seen.outChannels == static_cast<SInt16>(caps.outputChannels);
                      });
      if (already) continue;

      cinfo.emplace_back();
      cinfo.back().inChannels = static_cast<SInt16>(caps.inputChannels);
      cinfo.back().outChannels = static_cast<SInt16>(caps.outputChannels);
    }
  }
  else if (cinfo.empty() && isEffectFacade())
  {
    // No CLAP audio ports at all: advertise the fixed stereo in/out layout of the
    // placeholder busses so auval / hosts treat this as a plain stereo unit.
    cinfo.emplace_back();
    cinfo.back().inChannels = kPlaceholderFacadeChannels;
    cinfo.back().outChannels = kPlaceholderFacadeChannels;
  }
  else if (cinfo.empty() && !_outputPortCache.empty())
  {
    std::set<int> inSets, outSets;

    // AUChannelInfo describes the element-zero pair: the lead ports (the main ones, or with
    // none the first). Including other bus channel counts advertises configurations that
    // ValidFormat correctly rejects for element zero.
    bool hasInLead{false};
    for (const auto &p : _inputPortCache)
    {
      if (p.isLead)
      {
        inSets.insert(p.channelCount);
        hasInLead = true;
      }
    }
    if (!hasInLead) inSets.insert(0);

    bool hasOutLead{false};
    for (const auto &p : _outputPortCache)
    {
      if (p.isLead)
      {
        outSets.insert(p.channelCount);
        hasOutLead = true;
      }
    }
    if (!hasOutLead) outSets.insert(0);

    cinfo.clear();

    for (auto &iv : inSets)
    {
      for (auto &ov : outSets)
      {
        cinfo.emplace_back();
        cinfo.back().inChannels = iv;
        cinfo.back().outChannels = ov;
      }
    }
  }

  if (!outInfo) return (UInt32)cinfo.size();

  *outInfo = cinfo.data();
  return (UInt32)cinfo.size();
}

// Reads the plugin's ports into the element scopes and the port caches, and probes its
// alternate main-bus layouts. [main-thread & !initialized]
void WrapAsAUV2::scanAudioPorts()
{
  // the probe below applies configurations, and a plugin may announce each as a rescan
  _scanningPorts = true;
  _inputPortCache.clear();
  _outputPortCache.clear();
  _channelCapsCache.clear();
  cinfo.clear();  // SupportedNumChannels rebuilds it from the caches

  if (_plugin->_ext._audioports)
  {
    auto ap = _plugin->_ext._audioports;
    auto pl = _plugin->_plugin;

    auto numAudioInputs = ap->count(pl, true);
    auto numAudioOutputs = ap->count(pl, false);

    SetNumberOfElements(kAudioUnitScope_Input, numAudioInputs);
    Inputs().SetNumberOfElements(numAudioInputs);
    for (int i = 0; i < numAudioInputs; ++i)
    {
      clap_audio_port_info inf;
      ap->get(pl, i, true, &inf);
      _inputPortCache.push_back({inf.channel_count, (inf.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0});
      _inputPortCache.back().layout = readBusLayout(true, i, inf);
      // SetNumberOfElements resets the bus, reapply the configuration.
      addInputBus(i, &inf);

      /*
      AudioChannelLayout layout;
      layout.mNumberChannelDescriptions = 1;
      layout.mChannelLayoutTag = kAudioChannelLayoutTag_Stereo;
      memset(&layout, 0, sizeof(layout));
      Inputs().GetIOElement(i)->SetAudioChannelLayout(layout);
      */
    }

    markLeadPort(_inputPortCache);
    SetNumberOfElements(kAudioUnitScope_Output, numAudioOutputs);
    Outputs().SetNumberOfElements(numAudioOutputs);
    for (int i = 0; i < numAudioOutputs; ++i)
    {
      clap_audio_port_info inf;
      ap->get(pl, i, false, &inf);
      _outputPortCache.push_back({inf.channel_count, (inf.flags & CLAP_AUDIO_PORT_IS_MAIN) != 0});
      _outputPortCache.back().layout = readBusLayout(false, i, inf);
      // SetNumberOfElements resets the bus, reapply the configuration.
      addOutputBus(i, &inf);

      /*
      AudioChannelLayout layout;
      memset(&layout, 0, sizeof(layout));
      layout.mNumberChannelDescriptions = 1;
      layout.mChannelLayoutTag = kAudioChannelLayoutTag_Stereo;
      Outputs().GetIOElement(i)->SetAudioChannelLayout(layout);
      */
    }
    markLeadPort(_outputPortCache);
    LOGINFO("[clap-wrapper] PostConstructor: Ins={} Outs={}", numAudioInputs, numAudioOutputs);
  }

  // Probe the plugin's alternate main-bus layouts through
  // clap.configurable-audio-ports — the wrapper's only source of alternate
  // layouts, mirroring the VST3 wrapper's setBusArrangements. The plugin is
  // deactivated here, which is the state can_apply_configuration requires;
  // like the port scan above, the result is snapshotted and never queried
  // live afterwards. Every accepted pair is advertised through
  // SupportedNumChannels, accepted by ValidFormat, and applied in
  // activateCLAP once the host has settled on formats.
  // Gated on having output ports like the port-derived cross-product in
  // SupportedNumChannels: an input-only plugin renders through the
  // placeholder output element, and a probed pair would contradict that by
  // advertising 0 output channels.
  if (_plugin->_ext._configurable_audio_ports && !_outputPortCache.empty())
  {
    // The lead ports (the main ones, or with none the first, as AU's element 0 is) are
    // varied and described; a scope without ports contributes the fixed count 0.
    uint32_t currentIn = 0, currentOut = 0;
    for (const auto &port : _inputPortCache)
      if (port.isLead)
      {
        currentIn = port.channelCount;
        break;
      }
    for (const auto &port : _outputPortCache)
      if (port.isLead)
      {
        currentOut = port.channelCount;
        break;
      }

    // a zero-channel output leaves nothing to vary
    if (currentOut > 0)
    {
      // In the same-width probes a main input widens with the output; an input that only
      // stands for element 0 (an instrument's audio input) keeps its width.
      bool mainInput = false;
      for (const auto &port : _inputPortCache) mainInput |= port.isMain;
      auto wideInput = [&](uint32_t width) -> uint32_t
      { return currentIn == 0 ? 0 : (mainInput ? width : currentIn); };

      // The active layout is advertised unconditionally, whatever its
      // width: the grid below only *adds* alternates, so kMaxProbedChannels
      // never hides the plugin's own configuration (a 16-channel main
      // output stays advertised even though the grid stops at 8).
      _channelCapsCache.push_back({currentIn, currentOut});
      recordBusChannelCounts(_channelCapsCache.back());

      // A scope without any ports contributes the fixed count 0.
      const uint32_t minIn = currentIn ? 1 : 0, maxIn = currentIn ? kMaxProbedChannels : 0;
      const uint32_t minOut = currentOut ? 1 : 0, maxOut = currentOut ? kMaxProbedChannels : 0;

      // Each candidate is applied rather than merely asked about: only
      // apply_configuration says what the ports became, and ValidFormat has to
      // know that for every bus, not just the main ones. The plugin is put
      // back afterwards.
      bool moved = false;
      auto tryPair = [&](uint32_t in, uint32_t out)
      {
        if (in == currentIn && out == currentOut) return;  // seeded above

        // Two shapes per candidate, because a plugin may accept both and a
        // host will ask for either. The first leaves every non-main port
        // where it is, which is what a host that only moves the main busses
        // sends; the second takes them along, which is what a host
        // configuring a whole track sends. A plugin whose side chain must
        // match its main bus accepts only the second, one whose side chain is
        // fixed only the first, and one that can do both gets both recorded
        // -- ValidFormat admits a bus width that *any* recorded layout gives
        // that bus, so offering only one of the two is what makes a host's
        // perfectly reasonable request come back as
        // kAudioUnitErr_FormatNotSupported.
        for (uint32_t nonMain : {uint32_t{0}, in})
        {
          auto requests = mainBusConfigurationRequests(in, out, nonMain);
          const auto size = static_cast<uint32_t>(requests.size());
          auto *cap = _plugin->_ext._configurable_audio_ports;
          if (!cap->can_apply_configuration(_plugin->_plugin, requests.data(), size)) continue;
          if (!cap->apply_configuration(_plugin->_plugin, requests.data(), size)) continue;

          moved = true;
          _channelCapsCache.push_back({in, out});
          recordBusChannelCounts(_channelCapsCache.back());
        }
      };
      for (uint32_t in = minIn; in <= maxIn; ++in)
        for (uint32_t out = minOut; out <= maxOut; ++out) tryPair(in, out);

      // Wider layouts than the grid, 9 to 64 channels: 7.1.2 to 7.1.6, the ambisonic orders
      // 2 to 7 and discrete widths. Tried as same-width pairs (effects) or output only
      // (instruments): the whole grid at these widths would be thousands of applies, and
      // these are the shapes wide plugins take.
      for (uint32_t wide = kMaxProbedChannels + 1; wide <= kMaxWideProbedChannels; ++wide)
      {
        tryPair(wideInput(wide), currentOut ? wide : 0);
      }

      // Surround layouts by their speakers. The probes above ask by channel count, which
      // finds one layout per width; a plugin with two of a width (7.1 and 5.1.2, 7.1.2
      // and 5.1.4) answers with one of them. Each AU surround layout not found yet is
      // asked for once more as a CLAP_PORT_SURROUND request naming its positions, on the
      // main busses (same-width pairs, or output only); the non-main ports stay as they
      // are.
      if (_plugin->_ext._surround)
      {
        auto found = [this](AudioChannelLayoutTag tag)
        {
          for (const auto &caps : _channelCapsCache)
            for (const auto *layouts : {&caps.inputBusLayouts, &caps.outputBusLayouts})
              for (const auto &layout : *layouts)
                if (layout.hasTag(tag)) return true;
          return false;
        };
        for (const auto &set : Clap::AUv2Channels::speakerSetsToProbe())
        {
          if (found(set.tag)) continue;

          const auto n = static_cast<uint32_t>(set.positions.size());
          auto requests = mainBusConfigurationRequests(wideInput(n), currentOut ? n : 0);
          for (auto &request : requests)
          {
            const auto &cache = request.is_input ? _inputPortCache : _outputPortCache;
            if (!cache[request.port_index].isLead || (request.is_input && !mainInput)) continue;
            request.port_type = CLAP_PORT_SURROUND;
            request.port_details = set.positions.data();
          }
          const auto size = static_cast<uint32_t>(requests.size());
          auto *cap = _plugin->_ext._configurable_audio_ports;
          if (!cap->can_apply_configuration(_plugin->_plugin, requests.data(), size)) continue;
          if (!cap->apply_configuration(_plugin->_plugin, requests.data(), size)) continue;

          moved = true;
          _channelCapsCache.push_back({wideInput(n), currentOut ? n : 0});
          recordBusChannelCounts(_channelCapsCache.back());
        }
      }

      if (moved)
      {
        // mainBusConfigurationRequests reads the port caches, which the probe
        // does not touch, so this is the request set that produced the active
        // layout. If it will not go back the caches have to be made to
        // describe whatever the ports now are -- they are the wrapper's only
        // record of the live layout, and one that lied about it would make
        // every format the host set look like it already matched, so nothing
        // would ever be pushed.
        //
        // The counts alone do not say which layout of a width the plugin had - the
        // probes by speakers above may have left it in 5.1.2 where it started in 7.1 - so
        // the restore names each port's layout where the cache knows it, and only falls
        // back to the counts (and a rescan) for a plugin that turns that down.
        auto restore = mainBusConfigurationRequests(currentIn, currentOut);
        auto described = restore;
        for (auto &request : described)
        {
          const auto &cache = request.is_input ? _inputPortCache : _outputPortCache;
          const auto &layout = cache[request.port_index].layout;
          if (!layout.portType || layout.channels != request.channel_count) continue;
          if (!strcmp(layout.portType, CLAP_PORT_SURROUND) && layout.map.size() == layout.channels)
          {
            request.port_type = CLAP_PORT_SURROUND;
            request.port_details = layout.map.data();
          }
          else if (!strcmp(layout.portType, CLAP_PORT_AMBISONIC))
          {
            request.port_type = CLAP_PORT_AMBISONIC;
            request.port_details = &layout.ambisonic;
          }
        }
        auto *cap = _plugin->_ext._configurable_audio_ports;
        if (!cap->apply_configuration(_plugin->_plugin, described.data(),
                                      static_cast<uint32_t>(described.size())))
        {
          if (!cap->apply_configuration(_plugin->_plugin, restore.data(),
                                        static_cast<uint32_t>(restore.size())))
          {
            LOGINFO("[clap-wrapper] PostConstructor: could not restore the {}/{} layout", currentIn,
                    currentOut);
          }
          refreshPortCachesAndBusses();
        }
      }
      LOGINFO("[clap-wrapper] PostConstructor: {} probed channel layouts", _channelCapsCache.size());
    }
    else
    {
      LOGINFO(
          "[clap-wrapper] PostConstructor: not probing channel layouts, a scope has ports but no "
          "main port");
    }
  }
  _scanningPorts = false;
}

// [main-thread & !initialized]
void WrapAsAUV2::addPlaceholderBusses()
{
  // A plugin can legitimately declare no audio output ports (a note effect such
  // as an arpeggiator, or a plugin with no audio-ports extension at all). The AU
  // model — and auval / Logic — still require at least one audio output element
  // to exist, otherwise Initialize fails with kAudioUnitErr_InvalidElement.
  // Present a placeholder silent output bus in that case; the CLAP is still told
  // its true (zero) audio-port count during processing, so no buffers are handed
  // to the plugin that it did not declare.
  if (Outputs().GetNumberOfElements() == 0)
  {
    SetNumberOfElements(kAudioUnitScope_Output, 1);
    Outputs().SetNumberOfElements(1);
    Outputs().GetElement(0)->SetName(CFSTR("Output"));
    LOGINFO("[clap-wrapper] PostConstructor: added placeholder silent output bus");
  }

  // Symmetric case for inputs: an effect with no audio input ports is not a valid
  // AudioUnit — auval / Logic require an input element on which a format can be
  // set, and reject the unit otherwise (e.g. a utility plugin that declares
  // clap.audio-ports but reports zero ports in both directions). Present a
  // placeholder silent input bus in that case. This must only be done for effect
  // component types (aufx / aumf): instruments and generators (aumu) and note
  // effects (aumi) legitimately have no audio input, and the AU type — not the
  // presence of note ports — is what hosts key on (a generator has neither audio
  // nor note input). As with the output, the CLAP is still told its true (zero)
  // input-port count during processing, so no input buffers are handed to a
  // plugin that did not declare them.
  const auto auType = GetComponentDescription().componentType;
  const bool isEffectType = (auType == kAudioUnitType_Effect) || (auType == kAudioUnitType_MusicEffect);
  if (isEffectType && Inputs().GetNumberOfElements() == 0)
  {
    SetNumberOfElements(kAudioUnitScope_Input, 1);
    Inputs().SetNumberOfElements(1);
    Inputs().GetElement(0)->SetName(CFSTR("Input"));
    LOGINFO("[clap-wrapper] PostConstructor: added placeholder silent input bus");
  }
}

void WrapAsAUV2::PostConstructor()
{
  Base::PostConstructor();

  scanAudioPorts();
  addPlaceholderBusses();

  // The timer must not enter the CLAP while its initial port configuration is being queried.
  _os_attached.on();
}

bool WrapAsAUV2::BusCountWritable(AudioUnitScope inScope)
{
  if (inScope != kAudioUnitScope_Input && inScope != kAudioUnitScope_Output) return false;
  auto *config = _plugin ? _plugin->_ext._audio_ports_config : nullptr;
  if (!config || !config->count || !config->get || !config->select || !_plugin->_ext._audioports)
    return false;
  auto guarantee_mainthread = _plugin->AlwaysMainThread();

  // Writable when the plugin can add or remove a bus in that direction: when two of its bus
  // sets have a different number of ports in it.
  const bool isInput = inScope == kAudioUnitScope_Input;
  const auto count = config->count(_plugin->_plugin);
  bool seen = false;
  uint32_t first = 0;
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_audio_ports_config_t entry;
    if (!config->get(_plugin->_plugin, i, &entry)) continue;
    const auto ports = isInput ? entry.input_port_count : entry.output_port_count;
    if (seen && ports != first) return true;
    seen = true;
    first = ports;
  }
  return false;
}

OSStatus WrapAsAUV2::SetBusCount(AudioUnitScope inScope, UInt32 inCount)
{
  AUSDK_Require(!IsInitialized(), kAudioUnitErr_Initialized);
  AUSDK_Require(inScope == kAudioUnitScope_Input || inScope == kAudioUnitScope_Output,
                kAudioUnitErr_InvalidScope);
  auto *ap = _plugin->_ext._audioports;
  auto *config = _plugin->_ext._audio_ports_config;
  AUSDK_Require(ap && config && config->count && config->get && config->select,
                kAudioUnitErr_PropertyNotWritable);
  auto guarantee_mainthread = _plugin->AlwaysMainThread();
  const auto plugin = _plugin->_plugin;
  const bool isInput = inScope == kAudioUnitScope_Input;
  if (inCount == ap->count(plugin, isInput)) return noErr;

  // The plugin's sets with that many ports in the scope. Of several, the one that changes
  // the least of the rest: first the other scope's port count, then the main busses (their
  // presence and channel counts), the plugin's first on a tie.
  const auto other = ap->count(plugin, !isInput);
  auto mainOf = [](const std::vector<AudioPortCache> &cache, bool &has) -> uint32_t
  {
    for (const auto &port : cache)
      if (port.isMain)
      {
        has = true;
        return port.channelCount;
      }
    has = false;
    return 0;
  };
  bool hasMainIn, hasMainOut;
  const auto mainIn = mainOf(_inputPortCache, hasMainIn);
  const auto mainOut = mainOf(_outputPortCache, hasMainOut);

  clap_id chosen = CLAP_INVALID_ID;
  int chosenScore = -1;
  const auto count = config->count(plugin);
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_audio_ports_config_t entry;
    if (!config->get(plugin, i, &entry)) continue;
    if ((isInput ? entry.input_port_count : entry.output_port_count) != inCount) continue;
    int score = 0;
    if ((isInput ? entry.output_port_count : entry.input_port_count) == other) score += 2;
    if (entry.has_main_input == hasMainIn && entry.has_main_output == hasMainOut &&
        (!hasMainIn || entry.main_input_channel_count == mainIn) &&
        (!hasMainOut || entry.main_output_channel_count == mainOut))
      score += 1;
    if (score > chosenScore)
    {
      chosen = entry.id;
      chosenScore = score;
    }
  }
  // A bus count no bus set has is refused.
  AUSDK_Require(chosen != CLAP_INVALID_ID, kAudioUnitErr_FormatNotSupported);
  _scanningPorts = true;  // the rescan below is what the plugin may ask for in select()
  const bool selected = config->select(plugin, chosen);
  _scanningPorts = false;
  AUSDK_Require(selected, kAudioUnitErr_FormatNotSupported);
  LOGINFO("[clap-wrapper] SetBusCount: {} {} busses, bus set {}", inCount, isInput ? "input" : "output",
          chosen);

  if (ap->count(plugin, isInput) != inCount)
  {
    // The set said one thing and the plugin did another: describe what it did, element count
    // included, and refuse what the host asked for.
    LOGINFO("[clap-wrapper] SetBusCount: bus set {} has {} ports, not {}", chosen,
            ap->count(plugin, isInput), inCount);
    rescanAudioPorts();
    return kAudioUnitErr_FormatNotSupported;
  }
  // AUBase notifies kAudioUnitProperty_ElementCount for this scope.
  rescanAudioPorts(inScope);
  return noErr;
}

void WrapAsAUV2::rescanAudioPorts(AudioUnitScope notifiedScope)
{
  const auto inputsBefore = Inputs().GetNumberOfElements();
  const auto outputsBefore = Outputs().GetNumberOfElements();
  {
    auto guarantee_mainthread = _plugin->AlwaysMainThread();
    scanAudioPorts();
    addPlaceholderBusses();
  }
  // No buffers to reallocate: an uninitialized unit has none it renders with, and
  // Initialize() allocates them for the elements there are then.
  if (Inputs().GetNumberOfElements() != inputsBefore && notifiedScope != kAudioUnitScope_Input)
    PropertyChanged(kAudioUnitProperty_ElementCount, kAudioUnitScope_Input, 0);
  if (Outputs().GetNumberOfElements() != outputsBefore && notifiedScope != kAudioUnitScope_Output)
    PropertyChanged(kAudioUnitProperty_ElementCount, kAudioUnitScope_Output, 0);
  for (auto scope : {kAudioUnitScope_Input, kAudioUnitScope_Output})
  {
    const auto elements = GetScope(scope).GetNumberOfElements();
    for (UInt32 i = 0; i < elements; ++i)
    {
      PropertyChanged(kAudioUnitProperty_StreamFormat, scope, i);
      PropertyChanged(kAudioUnitProperty_AudioChannelLayout, scope, i);
    }
  }
  PropertyChanged(kAudioUnitProperty_SupportedNumChannels, kAudioUnitScope_Global, 0);
}

bool WrapAsAUV2::audio_ports_is_rescan_flag_supported(uint32_t flag)
{
  constexpr uint32_t supported = CLAP_AUDIO_PORTS_RESCAN_NAMES | CLAP_AUDIO_PORTS_RESCAN_FLAGS |
                                 CLAP_AUDIO_PORTS_RESCAN_CHANNEL_COUNT |
                                 CLAP_AUDIO_PORTS_RESCAN_PORT_TYPE |
                                 CLAP_AUDIO_PORTS_RESCAN_IN_PLACE_PAIR | CLAP_AUDIO_PORTS_RESCAN_LIST;
  if (flag == 0 || (flag & ~supported) != 0) return false;
  // Names take effect at once. The element counts and formats of an initialized unit are
  // fixed until the host uninitializes it, and a restart the plugin asks for cycles the
  // CLAP underneath a unit that stays initialized (see onIdle), so the rest can only be
  // honoured while uninitialized, or from the deactivate() that Cleanup() calls.
  // HasBegunInitializing() rather than IsInitialized(): inside Initialize() the unit is not
  // initialized yet, but its element counts are settled.
  return flag == CLAP_AUDIO_PORTS_RESCAN_NAMES || !HasBegunInitializing() || _cleaningUp;
}

void WrapAsAUV2::audio_ports_rescan(uint32_t flags)
{
  auto *ap = _plugin ? _plugin->_ext._audioports : nullptr;
  if (!ap || flags == 0) return;

  if (flags & ~CLAP_AUDIO_PORTS_RESCAN_NAMES)
  {
    if (_scanningPorts)
    {
      // from inside a configuration the wrapper applies: it reads the ports itself
      return;
    }
    if (_cleaningUp)
    {
      // from inside Cleanup()'s deactivate: applied once Cleanup() is done
      _pendingPortRescan = true;
      return;
    }
    if (!HasBegunInitializing())
    {
      rescanAudioPorts();  // names included
      return;
    }
    LOGINFO("[clap-wrapper] audio_ports.rescan({}) ignored while initialized, apart from names", flags);
    if (!(flags & CLAP_AUDIO_PORTS_RESCAN_NAMES)) return;
  }

  // Names may change at any time: rename the busses in place.
  for (bool isInput : {true, false})
  {
    auto &scope = isInput ? Inputs() : Outputs();
    const auto ports = ap->count(_plugin->_plugin, isInput);
    for (uint32_t i = 0; i < ports && i < scope.GetNumberOfElements(); ++i)
    {
      clap_audio_port_info_t info;
      if (!ap->get(_plugin->_plugin, i, isInput, &info)) continue;
      if (auto name = CFStringCreateWithCString(nullptr, info.name, kCFStringEncodingUTF8))
      {
        scope.GetElement(i)->SetName(name);
        CFRelease(name);
      }
      PropertyChanged(kAudioUnitProperty_ElementName,
                      isInput ? kAudioUnitScope_Input : kAudioUnitScope_Output, i);
    }
  }
}

// AU channel layouts: see the declarations in auv2_base_classes.h, and
// detail/auv2/channellayouts.h for the tags and the channel order they need.
WrapAsAUV2::BusLayout WrapAsAUV2::readBusLayout(bool isInput, uint32_t index,
                                                const clap_audio_port_info_t &info) const
{
  BusLayout layout;
  layout.channels = info.channel_count;
  const char *type = info.port_type;
  if (layout.channels == 0) return layout;

  if (type && !strcmp(type, CLAP_PORT_SURROUND) && _plugin->_ext._surround)
  {
    std::vector<uint8_t> map(layout.channels);
    const auto mapped = _plugin->_ext._surround->get_channel_map(_plugin->_plugin, isInput, index,
                                                                 map.data(), layout.channels);
    if (mapped == layout.channels)
    {
      layout.portType = CLAP_PORT_SURROUND;
      layout.map = std::move(map);
      layout.tags = Clap::AUv2Channels::tagsForChannelMap(layout.map.data(), layout.channels);
    }
  }
  else if (type && !strcmp(type, CLAP_PORT_AMBISONIC) && _plugin->_ext._ambisonic)
  {
    if (_plugin->_ext._ambisonic->get_config(_plugin->_plugin, isInput, index, &layout.ambisonic))
    {
      layout.portType = CLAP_PORT_AMBISONIC;
      if (const auto tag =
              Clap::CoreAudioChannels::tagForAmbisonicConfig(layout.ambisonic, layout.channels))
        layout.tags.push_back(tag);
    }
  }
  else if (layout.channels == 1 && (!type || !strcmp(type, CLAP_PORT_MONO)))
  {
    layout.portType = CLAP_PORT_MONO;
    layout.tags.push_back(kAudioChannelLayoutTag_Mono);
  }
  else if (layout.channels == 2 && (!type || !strcmp(type, CLAP_PORT_STEREO)))
  {
    layout.portType = CLAP_PORT_STEREO;
    layout.tags.push_back(kAudioChannelLayoutTag_Stereo);
  }

  // Nothing more specific: the channels in order, which is what the wrapper hands over
  // for this tag.
  if (layout.tags.empty())
    layout.tags.push_back(kAudioChannelLayoutTag_DiscreteInOrder | layout.channels);
  return layout;
}

AudioChannelLayoutTag WrapAsAUV2::effectiveLayoutTag(bool isInput, AudioUnitElement element)
{
  const auto &cache = isInput ? _inputPortCache : _outputPortCache;
  if (element >= cache.size()) return 0;
  auto &io = IOElement(isInput ? kAudioUnitScope_Input : kAudioUnitScope_Output, element);
  const uint32_t channels = io.GetStreamFormat().mChannelsPerFrame;

  // The SDK drops a stored layout whose width no longer matches the stream format.
  const auto &stored = io.ChannelLayout();
  if (stored.IsValid() && stored.NumberChannels() == channels)
  {
    const auto tag = Clap::AUv2Channels::tagOf(stored.Layout());
    if (tag && layoutForTag(isInput, element, tag, channels)) return tag;
  }

  if (cache[element].layout.channels == channels && !cache[element].layout.tags.empty())
    return cache[element].layout.tags.front();
  for (const auto &caps : _channelCapsCache)
  {
    const auto &layouts = isInput ? caps.inputBusLayouts : caps.outputBusLayouts;
    if (element < layouts.size() && layouts[element].channels == channels &&
        !layouts[element].tags.empty())
      return layouts[element].tags.front();
  }
  return 0;
}

const WrapAsAUV2::BusLayout *WrapAsAUV2::layoutForTag(bool isInput, AudioUnitElement element,
                                                      AudioChannelLayoutTag tag, uint32_t channels) const
{
  const auto &cache = isInput ? _inputPortCache : _outputPortCache;
  if (element >= cache.size()) return nullptr;
  const auto carries = [tag, channels](const BusLayout &layout)
  { return layout.channels == channels && layout.hasTag(tag); };

  if (carries(cache[element].layout)) return &cache[element].layout;
  for (const auto &caps : _channelCapsCache)
  {
    const auto &layouts = isInput ? caps.inputBusLayouts : caps.outputBusLayouts;
    if (element < layouts.size() && carries(layouts[element])) return &layouts[element];
  }
  return nullptr;
}

void WrapAsAUV2::applyChannelOrder()
{
  if (!_processAdapter) return;
  for (bool isInput : {true, false})
  {
    const auto &cache = isInput ? _inputPortCache : _outputPortCache;
    const auto scope = isInput ? kAudioUnitScope_Input : kAudioUnitScope_Output;
    const auto elements = GetScope(scope).GetNumberOfElements();
    for (uint32_t i = 0; i < cache.size() && i < elements; ++i)
    {
      const auto &layout = cache[i].layout;
      const uint32_t channels = IOElement(scope, i).GetStreamFormat().mChannelsPerFrame;
      std::vector<uint32_t> order(channels);
      for (uint32_t j = 0; j < channels; ++j) order[j] = j;
      // Only a surround tag reorders anything; every other tag - mono, stereo, ambisonic,
      // DiscreteInOrder - is the plugin's own order.
      if (layout.channels == channels && layout.map.size() == channels)
        Clap::AUv2Channels::channelOrder(effectiveLayoutTag(isInput, i), layout.map.data(), channels,
                                         order.data());
      _processAdapter->setChannelOrder(isInput, i, order.data(), channels);
    }
  }
}

UInt32 WrapAsAUV2::GetAudioChannelLayout(AudioUnitScope scope, AudioUnitElement element,
                                         AudioChannelLayout *outLayoutPtr, bool &outWritable)
{
  const bool isInput = (scope == kAudioUnitScope_Input);
  if (!isInput && scope != kAudioUnitScope_Output)
    return Base::GetAudioChannelLayout(scope, element, outLayoutPtr, outWritable);
  const auto tag = effectiveLayoutTag(isInput, element);
  if (!tag) return Base::GetAudioChannelLayout(scope, element, outLayoutPtr, outWritable);

  // Reported as the tag alone, even when the host set it as channel descriptions.
  const ausdk::AUChannelLayout layout(tag);
  outWritable = true;
  if (outLayoutPtr) std::memcpy(outLayoutPtr, layout.LayoutPtr(), layout.Size());
  return layout.Size();
}

std::vector<AudioChannelLayoutTag> WrapAsAUV2::GetChannelLayoutTags(AudioUnitScope scope,
                                                                    AudioUnitElement element)
{
  const bool isInput = (scope == kAudioUnitScope_Input);
  if (!isInput && scope != kAudioUnitScope_Output) return Base::GetChannelLayoutTags(scope, element);
  const auto &cache = isInput ? _inputPortCache : _outputPortCache;
  if (element >= cache.size()) return Base::GetChannelLayoutTags(scope, element);

  std::vector<AudioChannelLayoutTag> tags;
  auto add = [&tags](const BusLayout &layout)
  {
    for (auto tag : layout.tags)
      if (std::find(tags.begin(), tags.end(), tag) == tags.end()) tags.push_back(tag);
  };
  add(cache[element].layout);
  for (const auto &caps : _channelCapsCache)
  {
    const auto &layouts = isInput ? caps.inputBusLayouts : caps.outputBusLayouts;
    if (element < layouts.size()) add(layouts[element]);
  }
  return tags;
}

OSStatus WrapAsAUV2::SetAudioChannelLayout(AudioUnitScope scope, AudioUnitElement element,
                                           const AudioChannelLayout *inLayout)
{
  const bool isInput = (scope == kAudioUnitScope_Input);
  if (!isInput && scope != kAudioUnitScope_Output)
    return Base::SetAudioChannelLayout(scope, element, inLayout);
  const auto &cache = isInput ? _inputPortCache : _outputPortCache;
  if (element >= cache.size()) return Base::SetAudioChannelLayout(scope, element, inLayout);
  if (!inLayout) return kAudioUnitErr_InvalidPropertyValue;

  // A layout given as channel descriptions or a bitmap counts as the tag of exactly those
  // channels in that order; one with no tag can't be told apart from the plugin's own order.
  const auto tag = Clap::AUv2Channels::tagOf(*inLayout);
  if (!tag) return kAudioUnitErr_InvalidPropertyValue;
  auto &io = IOElement(scope, element);
  const uint32_t channels = io.GetStreamFormat().mChannelsPerFrame;
  if (AudioChannelLayoutTag_GetNumberOfChannels(tag) != channels)
    return kAudioUnitErr_InvalidPropertyValue;
  if (!layoutForTag(isInput, element, tag, channels)) return kAudioUnitErr_InvalidPropertyValue;

  // Once initialized, the plugin's ports can't be reconfigured, the same rule ValidFormat
  // keeps for the width: a tag the live port carries is fine (only the channel order
  // changes), any other layout waits for the host to uninitialize.
  if (IsInitialized() && !cache[element].layout.hasTag(tag)) return kAudioUnitErr_Initialized;

  const auto result = io.SetAudioChannelLayout(ausdk::AUChannelLayout(tag).Layout());
  LOGINFO("[clap-wrapper] host set channel layout 0x{:X} on {} bus {}", tag,
          isInput ? "input" : "output", element);
  if (result == noErr && IsInitialized())
  {
    ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
    applyChannelOrder();
  }
  return result;
}

OSStatus WrapAsAUV2::RemoveAudioChannelLayout(AudioUnitScope scope, AudioUnitElement element)
{
  const auto result = Base::RemoveAudioChannelLayout(scope, element);
  // back to the default tag, and so possibly to another order
  if (result == noErr && IsInitialized() &&
      (scope == kAudioUnitScope_Input || scope == kAudioUnitScope_Output))
  {
    ClapWrapper::detail::shared::SpinLockGuard processGuard(_processLock);
    applyChannelOrder();
  }
  return result;
}

void WrapAsAUV2::send(const Clap::AUv2::clap_multi_event_t &event)
{
  // A CLAP event names its note port by index (port_index), and _midi_outports is
  // in index order. The port's id is something else: comparing the two sent nothing
  // for a plugin whose output port id is not its index.
  auto output = [this](int32_t portIndex) -> MIDIOutput *
  {
    if (portIndex < 0 || static_cast<size_t>(portIndex) >= _midi_outports.size()) return nullptr;
    return _midi_outports[static_cast<size_t>(portIndex)].get();
  };
  const auto time = event.header.time;
  switch (event.header.type)
  {
    case CLAP_EVENT_NOTE_ON:
      if (auto *i = output(event.note.port_index))
        i->addNoteOn(event.note.channel, event.note.key, event.note.velocity * 127.f, time);
      break;
    case CLAP_EVENT_NOTE_OFF:
      if (auto *i = output(event.note.port_index))
        i->addNoteOff(event.note.channel, event.note.key, event.note.velocity * 127.f, time);
      break;
    case CLAP_EVENT_MIDI:
      if (auto *i = output(event.midi.port_index)) i->addMIDI3Byte(event.midi.data, time);
      break;
    case CLAP_EVENT_NOTE_EXPRESSION:
    {
      // Pressure maps to poly/channel aftertouch and tuning to pitch bend;
      // expressions MIDI 1.0 cannot represent (volume/pan/vibrato/…) are dropped.
      uint8_t bytes[3];
      if (ClapWrapper::detail::shared::noteExpressionToMidi1(event.noteexpression, bytes) > 0)
        if (auto *i = output(event.noteexpression.port_index)) i->addMIDI3Byte(bytes, time);
    }
    break;
    case CLAP_EVENT_MIDI_SYSEX:
      if (auto *i = output(event.sysex.port_index))
        i->addSysEx(event.sysex.buffer, event.sysex.size, time);
      break;
    case CLAP_EVENT_MIDI2:
    {
      // A plugin emitting raw UMP is rare. Down-convert MIDI 2.0 channel-voice
      // to MIDI 1.0 and route through the normal output; this works for both the
      // legacy callback and the UMP EventList path (which the framework then
      // up-converts to the host's negotiated protocol).
      uint8_t bytes[3];
      if (ClapWrapper::detail::shared::midi2ChannelVoiceToMidi1(event.midi2.data, bytes) > 0)
        if (auto *i = output(event.midi2.port_index)) i->addMIDI3Byte(bytes, time);
    }
    break;
  }
}

}  // namespace free_audio::auv2_wrapper

// [Freqlab Nova] AU properties answered from Nova's plugin extensions
#include "detail/auv2/nova_properties.asinclude.cpp"
