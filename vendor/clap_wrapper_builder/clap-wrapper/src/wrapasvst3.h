#pragma once

/*
    CLAP as VST3

    Copyright (c) 2022 Timo Kaluza (defiantnerd)

    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.
    
    This VST3 opens a CLAP plugin and matches all corresponding VST3 calls to it.
    For the VST3 Host it is a VST3 plugin, for the CLAP plugin it is a CLAP host.

*/

#include "clap_proxy.h"

#ifdef __GNUC__
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wextra"
#endif

#include <pluginterfaces/vst/ivstmidicontrollers.h>
#include <pluginterfaces/vst/ivstnoteexpression.h>
#include <pluginterfaces/vst/ivstchannelcontextinfo.h>
#include <pluginterfaces/vst/ivstcontextmenu.h>
#include <pluginterfaces/vst/ivstattributes.h>
#include <pluginterfaces/vst/ivstprefetchablesupport.h>
// [Freqlab Nova] VST3 interfaces answered from Nova's plugin extensions.
#include <pluginterfaces/vst/ivstautomationstate.h>
#include <pluginterfaces/vst/ivstparameterfunctionname.h>
#include <pluginterfaces/vst/ivstremapparamid.h>
#include <pluginterfaces/vst/ivstmidilearn.h>
#include <pluginterfaces/vst/ivstrepresentation.h>
#include <public.sdk/source/vst/vstsinglecomponenteffect.h>
#include <public.sdk/source/vst/vstnoteexpressiontypes.h>

#include <presonus-plugin-extensions/ipslgainreduction.h>

#ifdef __GNUC__
#pragma GCC diagnostic pop
#endif

#include "detail/os/osutil.h"
#include "detail/vst3/plugview.h"
#include "detail/clap/automation.h"
#include "detail/clap/preset_discovery.h"
#include "detail/shared/fixedqueue.h"
#include "detail/ara/ara.h"
#include "detail/vst3/aravst3.h"
#include "detail/shared/spinlock.h"
#include <mutex>
#include <thread>
#include <atomic>
#include <map>

using namespace Steinberg;

namespace Clap
{
class ProcessAdapter;
}
class Vst3Parameter;

class queueEvent
{
 public:
  typedef enum class type
  {
    editstart,
    editvalue,
    editend,
  } type_t;
  type_t _type;
  union
  {
    clap_id _id;
    clap_event_param_value_t _value;
  } _data;
};

class beginEvent : public queueEvent
{
 public:
  beginEvent(clap_id id) : queueEvent()
  {
    this->_type = type::editstart;
    _data._id = id;
  }
};

class endEvent : public queueEvent
{
 public:
  endEvent(clap_id id) : queueEvent()
  {
    this->_type = type::editend;
    _data._id = id;
  }
};

class valueEvent : public queueEvent
{
 public:
  valueEvent(const clap_event_param_value_t *value) : queueEvent()
  {
    _type = type::editvalue;
    _data._value = *value;
  }
};

struct wrapper_context_menu_item
{
  Vst::IContextMenuItem vst3item;
  Vst::IContextMenuTarget *vst3target;
  clap_context_menu_item_kind_t kind;
  union _entry
  {
    clap_context_menu_entry_t entry;
    clap_context_menu_check_entry_t menu_check_entry;
    clap_context_menu_item_title_t menu_item_title;
    clap_context_menu_submenu_t submenu;
  } clap;
  std::unique_ptr<std::string> name;
  void vst3_to_clap(clap_id action_id);
};

class ClapAsVst3 : public Steinberg::Vst::SingleComponentEffect,
                   public Steinberg::Vst::IMidiMapping,
                   public Steinberg::Vst::INoteExpressionController,
                   public Steinberg::Vst::IContextMenuTarget,
                   public Steinberg::Vst::ChannelContext::IInfoListener,
                   public Steinberg::Vst::IPrefetchableSupport,
                   public Steinberg::Vst::IParameterFunctionName,  // [Freqlab Nova]
                   public Steinberg::Vst::IAutomationState,        // [Freqlab Nova]
                   public Steinberg::Vst::IRemapParamID,           // [Freqlab Nova]
                   public Steinberg::Vst::IMidiLearn,              // [Freqlab Nova]
                   public Steinberg::Vst::IKeyswitchController,    // [Freqlab Nova]
                   public Steinberg::Vst::IXmlRepresentationController,  // [Freqlab Nova]
                   public ARA::IPlugInEntryPoint,
                   public ARA::IPlugInEntryPoint2,
                   public Presonus::IGainReductionInfo,
                   public Clap::IHost,
                   public Clap::IAutomation,
                   public os::IPlugObject
{
 public:
  using super = Steinberg::Vst::SingleComponentEffect;

  static FUnknown *createInstance(void *context);

  ClapAsVst3(Clap::Library *lib, int number, void *context)
    : super()
    , Steinberg::Vst::IMidiMapping()
    , Steinberg::Vst::INoteExpressionController()
    , Steinberg::Vst::ChannelContext::IInfoListener()
    , Steinberg::Vst::IPrefetchableSupport()
    , ARA::IPlugInEntryPoint()
    , ARA::IPlugInEntryPoint2()
    , Presonus::IGainReductionInfo()
    , _library(lib)
    , _libraryIndex(number)
    , _creationcontext(context)
    , _os_attached([this] { os::attach(this); }, [this] { os::detach(this); })
  {
  }

  //---from IComponent-----------------------
  tresult PLUGIN_API initialize(FUnknown *context) override;
  tresult PLUGIN_API terminate() override;
  tresult PLUGIN_API setActive(TBool state) override;
  tresult PLUGIN_API process(Vst::ProcessData &data) override;
  tresult PLUGIN_API canProcessSampleSize(int32 symbolicSampleSize) override;
  tresult PLUGIN_API setState(IBStream *state) override;
  tresult PLUGIN_API getState(IBStream *state) override;
  uint32 PLUGIN_API getLatencySamples() override;
  uint32 PLUGIN_API getTailSamples() override;
  tresult PLUGIN_API setupProcessing(Vst::ProcessSetup &newSetup) override;
  tresult PLUGIN_API setProcessing(TBool state) override;
  tresult PLUGIN_API setBusArrangements(Vst::SpeakerArrangement *inputs, int32 numIns,
                                        Vst::SpeakerArrangement *outputs, int32 numOuts) override;
  tresult PLUGIN_API getBusArrangement(Vst::BusDirection dir, int32 index,
                                       Vst::SpeakerArrangement &arr) override;
  tresult PLUGIN_API getBusInfo(Vst::MediaType type, Vst::BusDirection dir, int32 index,
                                Vst::BusInfo &bus) override;
  tresult PLUGIN_API activateBus(Vst::MediaType type, Vst::BusDirection dir, int32 index,
                                 TBool state) override;

  tresult PLUGIN_API setIoMode(Vst::IoMode mode) override;

  // from IProcessContextRequirements: SingleComponentEffect answers 0, which tells a
  // host that honours it that the plugin needs no tempo or transport at all
  uint32 PLUGIN_API getProcessContextRequirements() override;

  // [Freqlab Nova] from IParameterFunctionName: answered from the plugin's
  // NOVA_PLUGIN_PARAM_ROLES; the interface is offered only when the plugin has it.
  tresult PLUGIN_API getParameterIDFromFunctionName(Vst::UnitID unitID, FIDString functionName,
                                                    Vst::ParamID &paramID) override;

  // [Freqlab Nova] from IAutomationState. CLAP has no host-wide automation mode: the wrapper
  // keeps the state and hands it to a plugin with NOVA_PLUGIN_AUTOMATION_STATE.
  tresult PLUGIN_API setAutomationState(int32 state) override;

  // [Freqlab Nova] from IRemapParamID: answered from the plugin's NOVA_PLUGIN_VST3_PARAM_REMAP;
  // offered only when the plugin has it.
  tresult PLUGIN_API getCompatibleParamID(const TUID pluginToReplaceUID, Vst::ParamID oldParamID,
                                          Vst::ParamID &newParamID) override;

  // from IEditController
  tresult PLUGIN_API setComponentState(IBStream *state) override;
  tresult PLUGIN_API setEditorState(IBStream *state) override;
  tresult PLUGIN_API getEditorState(IBStream *state) override;
  tresult PLUGIN_API setComponentHandler(Vst::IComponentHandler *handler) override;

  //----from IEditControllerEx1--------------------------------
  IPlugView *PLUGIN_API createView(FIDString name) override;
  /** Gets for a given paramID and normalized value its associated string representation. */
  tresult PLUGIN_API getParamStringByValue(Vst::ParamID id, Vst::ParamValue valueNormalized /*in*/,
                                           Vst::String128 string /*out*/) override;
  /** Gets for a given paramID and string its normalized value. */
  tresult PLUGIN_API getParamValueByString(Vst::ParamID id, Vst::TChar *string /*in*/,
                                           Vst::ParamValue &valueNormalized /*out*/) override;

  //----from IMidiMapping--------------------------------------
  tresult PLUGIN_API getMidiControllerAssignment(int32 busIndex, int16 channel,
                                                 Vst::CtrlNumber midiControllerNumber,
                                                 Vst::ParamID &id /*out*/) override;

  //----from IInfoListener--------------------------------------
  tresult PLUGIN_API setChannelContextInfos(Vst::IAttributeList *list /*in*/) override;

  //----from IPrefetchableSupport--------------------------------
  tresult PLUGIN_API getPrefetchableSupport(Vst::PrefetchableSupport &prefetchable /*out*/) override;

  //----from INoteExpressionController-------------------------
  /** Returns number of supported note change types for event bus index and channel. */
  int32 PLUGIN_API getNoteExpressionCount(int32 busIndex, int16 channel) override;

  /** Returns note change type info. */
  tresult PLUGIN_API getNoteExpressionInfo(int32 busIndex, int16 channel, int32 noteExpressionIndex,
                                           Vst::NoteExpressionTypeInfo &info /*out*/) override;

  /** Gets a user readable representation of the normalized note change value. */
  tresult PLUGIN_API getNoteExpressionStringByValue(int32 busIndex, int16 channel,
                                                    Vst::NoteExpressionTypeID id,
                                                    Vst::NoteExpressionValue valueNormalized /*in*/,
                                                    Vst::String128 string /*out*/) override;

  /** Converts the user readable representation to the normalized note change value. */
  tresult PLUGIN_API getNoteExpressionValueByString(
      int32 busIndex, int16 channel, Vst::NoteExpressionTypeID id, const Vst::TChar *string /*in*/,
      Vst::NoteExpressionValue &valueNormalized /*out*/) override;

  //---IUnitInfo--------------------------------------------------------------------------

  tresult PLUGIN_API getUnitByBus(Vst::MediaType /*type*/, Vst::BusDirection /*dir*/, int32 /*busIndex*/,
                                  int32 /*channel*/, Vst::UnitID & /*unitId*/ /*out*/) SMTG_OVERRIDE;

  // units selection --------------------
  Vst::UnitID PLUGIN_API getSelectedUnit() SMTG_OVERRIDE
  {
    return selectedUnit;
  }
  tresult PLUGIN_API selectUnit(Vst::UnitID unitId) SMTG_OVERRIDE
  {
    selectedUnit = unitId;
    return kResultTrue;
  }

  //---IContextMenuTarget ----------------------------------------------------------------
  tresult PLUGIN_API executeMenuItem(int32 tag) override;

  //----from ARA::IPlugInEntryPoint
  ARAFactoryPtr PLUGIN_API getFactory() override;
  ARAPlugInExtensionInstancePtr PLUGIN_API
  bindToDocumentController(ARADocumentControllerRef documentControllerRef) override;

  //----from ARA::IPlugInEntryPoint2---------------------------
  ARAPlugInExtensionInstancePtr PLUGIN_API bindToDocumentControllerWithRoles(
      ARADocumentControllerRef documentControllerRef, ARAPlugInInstanceRoleFlags knownRoles,
      ARAPlugInInstanceRoleFlags assignedRoles) override;

  //----from Presonus::GainReduction---------------------------
  double PLUGIN_API getGainReductionValueInDb() override;

  //---[Freqlab Nova] answered from Nova's plugin extensions (detail/vst3/nova_controller.cpp)
  tresult PLUGIN_API onLiveMIDIControllerInput(int32 busIndex, int16 channel,
                                               Vst::CtrlNumber midiCC) override;
  int32 PLUGIN_API getKeyswitchCount(int32 busIndex, int16 channel) override;
  tresult PLUGIN_API getKeyswitchInfo(int32 busIndex, int16 channel, int32 keySwitchIndex,
                                      Vst::KeyswitchInfo &info /*out*/) override;
  tresult PLUGIN_API getXmlRepresentationStream(Vst::RepresentationInfo &info /*in*/,
                                                IBStream *stream /*inout*/) override;
  tresult PLUGIN_API hasProgramPitchNames(Vst::ProgramListID listId, int32 programIndex) override;
  tresult PLUGIN_API getProgramPitchName(Vst::ProgramListID listId, int32 programIndex, int16 midiPitch,
                                         Vst::String128 name /*out*/) override;
  // the plugin's own controller map (NOVA_PLUGIN_MIDI_MAPPING), before the MIDI proxies
  bool novaMidiControllerAssignment(int32 busIndex, int16 channel, Vst::CtrlNumber number,
                                    Vst::ParamID &id);
  void nova_midi_mapping_changed() override;
  void nova_note_names_changed() override;
  // this class's ID, for the XML representation; set at creation
  TUID _novaClassId = {};
  // the MIDI channel of each program-change list, for its pitch names
  std::map<Vst::ProgramListID, int16> _novaProgramListChannel;

  //---Interface--------------------------------------------------------------------------
  OBJ_METHODS(ClapAsVst3, SingleComponentEffect)
  DEFINE_INTERFACES
  // dynamic interfaces
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, IMidiMapping::iid))
  {
    // when queried for the IMididMapping interface, check if the CLAP supports MIDI dialect on the MIDI Input busses and only return IMidiMapping then
    // [Freqlab Nova] or when the plugin maps controllers itself
    if (_useIMidiMapping || (_plugin && _plugin->_ext._nova_midi_mapping))
    {
      DEF_INTERFACE(IMidiMapping)
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, IContextMenuTarget::iid))
  {
    if (_plugin && _plugin->_ext._contextmenu)
    {
      DEF_INTERFACE(IContextMenuTarget);
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, IPlugInEntryPoint::iid))
  {
    if (_plugin && _plugin->_ext._ara)
    {
      DEF_INTERFACE(IPlugInEntryPoint)
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, IPlugInEntryPoint2::iid))
  {
    if (_plugin && _plugin->_ext._ara)
    {
      DEF_INTERFACE(IPlugInEntryPoint2)
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Presonus::IGainReductionInfo::iid))
  {
    if (_plugin && _plugin->_ext._gainreduc)
    {
      DEF_INTERFACE(Presonus::IGainReductionInfo);
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::ChannelContext::IInfoListener::iid))
  {
    if (_plugin && _plugin->_ext._trackinfo)
    {
      DEF_INTERFACE(Steinberg::Vst::ChannelContext::IInfoListener);
    }
  }

  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IPrefetchableSupport::iid))
  {
    if (_plugin && _plugin->_ext._render)
    {
      DEF_INTERFACE(Steinberg::Vst::IPrefetchableSupport);
    }
  }

  // [Freqlab Nova]
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IParameterFunctionName::iid))
  {
    if (_plugin && _plugin->_ext._nova_param_roles)
    {
      DEF_INTERFACE(Steinberg::Vst::IParameterFunctionName);
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IRemapParamID::iid))
  {
    if (_plugin && _plugin->_ext._nova_vst3_param_remap)
    {
      DEF_INTERFACE(Steinberg::Vst::IRemapParamID);
    }
  }
  DEF_INTERFACE(Steinberg::Vst::IAutomationState)
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IMidiLearn::iid))
  {
    if (_plugin && _plugin->_ext._nova_midi_learn)
    {
      DEF_INTERFACE(Steinberg::Vst::IMidiLearn);
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IKeyswitchController::iid))
  {
    if (_plugin && _plugin->_ext._nova_keyswitches)
    {
      DEF_INTERFACE(Steinberg::Vst::IKeyswitchController);
    }
  }
  if (::Steinberg::FUnknownPrivate::iidEqual(iid, Steinberg::Vst::IXmlRepresentationController::iid))
  {
    if (_plugin && _plugin->_ext._remote_controls)
    {
      DEF_INTERFACE(Steinberg::Vst::IXmlRepresentationController);
    }
  }

  // add any other interfaces here:
  //if (::Steinberg::FUnknownPrivate::iidEqual(iid, IExampleSomething::iid))
  //{
  //  DEF_INTERFACE(IExampleSomething)
  //}

  DEF_INTERFACE(INoteExpressionController)
  // tresult PLUGIN_API queryInterface(const TUID iid, void** obj) override;
  END_DEFINE_INTERFACES(SingleComponentEffect)
  REFCOUNT_METHODS(SingleComponentEffect);

  IPtr<Steinberg::Vst::IComponentHandler3> componentHandler3 = nullptr;
  IPtr<Steinberg::Vst::IContextMenu> vst3ContextMenu = nullptr;
  IPtr<Steinberg::Vst::IHostApplication> vst3HostApplication = nullptr;
  std::string wrapper_hostname = "CLAP-As-VST3-Wrapper";
  std::string underlying_hostname;
  std::vector<wrapper_context_menu_item> contextmenuitems;
  uint32_t vst3ContextMenuParamID = 0;

  void clearContextMenu();

  // [Freqlab Nova] Writes the plugin's short name (NOVA_PLUGIN_PARAM_SHORT_NAMES) into the
  // parameter's shortTitle; without one, the shortTitle stays the full name.
  void applyShortTitle(Vst3Parameter *param, const clap_param_info_t &info);

  //---Clap::IHost------------------------------------------------------------------------

  void setupWrapperSpecifics(const clap_plugin_t *plugin) override;

  void setupAudioBusses(const clap_plugin_t *plugin,
                        const clap_plugin_audio_ports_t *audioports) override;
  void setupMIDIBusses(const clap_plugin_t *plugin, const clap_plugin_note_ports_t *noteports) override;
  void setupParameters(const clap_plugin_t *plugin, const clap_plugin_params_t *params) override;

  void param_rescan(clap_param_rescan_flags flags) override;
  void param_clear(clap_id param, clap_param_clear_flags flags) override;
  void param_request_flush() override;

  bool gui_can_resize() override;
  bool gui_request_resize(uint32_t width, uint32_t height) override;
  bool gui_request_show() override;
  bool gui_request_hide() override;

  void latency_changed() override;

  // clap.audio-ports, host side: names change in place (kIoTitlesChanged), anything else
  // rebuilds the busses while the plugin is deactivated (kIoChanged)
  bool audio_ports_is_rescan_flag_supported(uint32_t flag) override;
  void audio_ports_rescan(uint32_t flags) override;

  void tail_changed() override;

  void mark_dirty() override;

  void restartPlugin() override;

  // [Freqlab Nova] componentHandler->restartComponent(flags), or from the next idle tick when
  // asked from inside setActive() or the idle tick's own work. A host may answer a restart
  // there and then by taking a lock it holds while it calls into the plug-in:
  // - pluginval's prepareToPlay holds its process lock while it deactivates and reactivates
  //   the component, and its kIoChanged answer takes that lock again, so a restart from
  //   inside setActive() hung it;
  // - on macOS the idle tick is the host's main thread, and pluginval's bus listing holds its
  //   process lock while it calls activateBus() on another thread, which waits for the
  //   main-thread lock the idle tick holds: a restart sent from the idle tick's work (or with
  //   that lock held) hung it.
  // onIdle() sends what was deferred after idleMainThreadWork(), with the lock released.
  void requestHostRestart(int32 flags);

  // [Freqlab Nova] onIdle()'s work for the plug-in, under the main-thread lock; false when
  // another thread holds it. \see requestHostRestart()
  bool idleMainThreadWork();

  void request_process() override;

  void request_callback() override;

  bool track_info_get(clap_track_info_t *info) override;

  // clap_timer support
  bool register_timer(uint32_t period_ms, clap_id *timer_id) override;
  bool unregister_timer(clap_id timer_id) override;

  const char *host_get_name() override;
  const char *wrapper_flavor() const override
  {
    return CLAP_WRAPPER_HOST_FLAVOR_VST3;
  }
  const char *underlying_host_name() const override
  {
    return underlying_hostname.empty() ? nullptr : underlying_hostname.c_str();
  }

  bool supportsContextMenu() const override;
  // context_menu
  bool context_menu_populate(const clap_context_menu_target_t *target,
                             const clap_context_menu_builder_t *builder) override;
  bool context_menu_perform(const clap_context_menu_target_t *target, clap_id action_id) override;
  bool context_menu_can_popup() override;
  bool context_menu_popup(const clap_context_menu_target_t *target, int32_t screen_index, int32_t x,
                          int32_t y) override;

#if LIN
  bool register_fd(int fd, clap_posix_fd_flags_t flags) override;
  bool modify_fd(int fd, clap_posix_fd_flags_t flags) override;
  bool unregister_fd(int fd) override;
#endif

 public:
  //----from IPlugObject
  void onIdle() override;
#if LIN
  // While an editor is open the host's run loop drives onIdle() on the real
  // main thread and the Linux helper thread stands down. \see attachTimers()
  //
  // Called on the helper thread, which is why _iRunLoop is atomic.
  bool hasOwnIdleSource() const override
  {
    return _iRunLoop.load() != nullptr;
  }
#endif

 private:
  std::vector<clap_id> _gesturedparameters;
  // from Clap::IAutomation
  void onBeginEdit(clap_id id) override;
  void onPerformEdit(const clap_event_param_value_t *value) override;
  void onEndEdit(clap_id id) override;
  void onRequestPresetLoad(size_t presetIndex) override;

  //---from Clap::IHost, preset-load ---------------
  void preset_loaded(uint32_t locationKind, const char *location, const char *loadKey) override;
  void preset_load_error(uint32_t locationKind, const char *location, const char *loadKey,
                         int32_t osError, const char *msg) override;

  //---program lists, for the preset list -----------
  // The preset list is answered from the index rather than from a
  // Steinberg::Vst::ProgramList object, because the index fills in on a
  // background thread and a ProgramList cannot be emptied once built. The MIDI
  // "Program Changes" lists still come from the SDK, so both paths have to
  // coexist here.
  Steinberg::int32 PLUGIN_API getProgramListCount() override;
  Steinberg::tresult PLUGIN_API getProgramListInfo(Steinberg::int32 listIndex,
                                                   Vst::ProgramListInfo &info /*out*/) override;
  Steinberg::tresult PLUGIN_API getProgramName(Vst::ProgramListID listId, Steinberg::int32 programIndex,
                                               Vst::String128 name /*out*/) override;

  // information function to enable/disable the IMIDIMapping interface
  bool checkMIDIDialectSupport();

 private:
  // helper functions
  void addAudioBusFrom(uint32_t index, const clap_audio_port_info_t *info, bool is_input);
  // BusInfo flags for a port: kDefaultActive, unless exposeLargestBusSet() added the port
  // to the ones the plugin started with, or [Freqlab Nova] the plugin says it starts off
  // (NOVA_PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE)
  int32 busFlags(uint32_t index, const clap_audio_port_info_t &info, bool is_input) const;
  // Bus sets (CLAP audio-ports-config): selects the largest set that only adds ports to
  // the plugin's default set, so that every bus the plugin can have is a VST3 bus the host
  // can switch on. Called once, before the busses are first set up. [main-thread & !active]
  void exposeLargestBusSet();
  bool _busSetChosen = false;
  // the ids of the ports (input, output) the plugin started with, when exposeLargestBusSet()
  // selected a larger set; ports not among them are offered switched off
  bool _busSetExpanded = false;
  std::vector<clap_id> _defaultPortIds[2];
  // the VST3 arrangement a CLAP port describes: its channel map when it implements
  // clap.surround or clap.ambisonic, and otherwise a guess from the channel count
  Vst::SpeakerArrangement speakerArrangementFor(uint32_t index, const clap_audio_port_info_t *info,
                                                bool is_input);
  void addMIDIBusFrom(const clap_note_port_info_t *info, uint32_t index, bool is_input);
  void updateAudioBusses();

  Vst::UnitID getOrCreateUnitInfo(const char *modulename);
  std::map<std::string, Vst::UnitID> _moduleToUnit;

  // pulls current values from the CLAP plugin's params extension into our VST3 parameter tree
  // (used by both setState and param_rescan)
  void syncParameterValuesFromClap();

  Clap::Library *_library = nullptr;
  int _libraryIndex = 0;
  std::shared_ptr<Clap::Plugin> _plugin;
  clap_plugin_as_vst3_t *_vst3specifics = nullptr;
  Clap::ProcessAdapter *_processAdapter = nullptr;
  std::vector<int32_t> _outputEventBusByPort;
  WrappedView *_wrappedview = nullptr;

  void *_creationcontext;  // context from the CLAP library

  // track info
  std::unique_ptr<clap_track_info_t> _trackInfo;

  // [Freqlab Nova] IAutomationState
  std::atomic<int32> _automationState{Vst::IAutomationState::kNoAutomation};

  // plugin state
  bool _active = false;
  // A plugin may change its ports as it deactivates (a bus set it was asked for while
  // active): such a rescan is kept here and applied once setActive(false) has finished.
  // Both are main thread only, like setActive() and audio_ports_rescan().
  bool _deactivating = false;
  uint32_t _pendingPortRescan = 0;
  // set while setBusArrangements has the plugin apply a configuration
  bool _applyingPortConfiguration = false;
  os::State _os_attached;
  bool _processing = false;

  std::atomic<bool> _processEverCalled{false};
  std::mutex _processingLock;
  std::atomic_bool _requestedFlush = false;
  ClapWrapper::detail::shared::SpinLock _processOrFlushLock;

  std::atomic_bool _requestUICallback = false;
  // [Freqlab Nova] Restart flags the next idle tick sends: the plugin's restart request
  // (kIoChanged | kLatencyChanged), and restarts asked for while a DeferRestarts is alive
  // (setActive(), the idle tick's work). \see requestHostRestart()
  std::atomic<int32> _deferredRestartFlags{0};
  std::atomic<int32> _restartsDeferred{0};
  // [Freqlab Nova] setState() is running: a title change the plugin asks for meanwhile
  // waits for the next idle tick. \see param_rescan()
  bool _inSetState{false};
  struct DeferRestarts
  {
    std::atomic<int32> &depth;
    explicit DeferRestarts(std::atomic<int32> &depth) : depth(depth)
    {
      ++depth;
    }
    ~DeferRestarts()
    {
      --depth;
    }
  };

  // Held by whichever thread is currently acting as this plug-in's main thread:
  // the host's, or the Linux helper standing in for it while no editor is open.
  // The VST3 entry points a host is expected to call on the main thread take it
  // too, so that the two cannot be inside the plug-in at the same time.
  // Recursive because a plug-in reaches back into the wrapper from within
  // on_main_thread().
  //
  // Lock order is helper-then-plug-object: never call os::attach(), os::detach()
  // or os::idleSourceChanged() while holding this.
  std::recursive_mutex _mainThreadLock;
  bool _missedLatencyRequest = false;
  uint32 _cachedLatencySamples = 0;
  Clap::MainThreadAttachment _mainThreadAttachment;

  std::thread::id _main_thread_id{};
  static const uint32_t _gui_invalid_size = 0xffffffff;
  std::atomic<uint32_t> _gui_resize_request = _gui_invalid_size;

  // the queue from audiothread to UI thread
  ClapWrapper::detail::shared::fixedqueue<queueEvent, 8192> _queueToUI;

  // set by param_rescan() whenever it syncs values, cleared and checked by setState()
  bool _paramValuesSyncedDuringLoad{false};

  // ---- clap.preset-load, published as a VST3 program list ----
  // Built in setupParameters() when the plugin implements preset-load. The
  // index itself is shared per module and crawls on a background thread, so
  // the list can be empty here and fill in later; onPresetIndexComplete() is
  // what tells the host to look again. The selector always exists once an index
  // does - hidden while the crawl runs - and onIdle() grows it in place.
  void setupPresets();
  void onPresetIndexComplete();
  // The selector parameter, or nullptr. Its presetCount() - never the live size
  // of _presetIndex - is what the host has been told about.
  Vst3Parameter *presetSelector() const;
  // Moves the selector to `index` and tells the host, as a bracketed edit.
  void moveSelectorTo(Vst3Parameter &param, size_t index);
  bool isPresetProgramList(Vst::ProgramListID listId) const
  {
    return _presetParamId != Vst::kNoParamId && listId == (Vst::ProgramListID)_presetParamId;
  }

  std::shared_ptr<Clap::PresetIndex> _presetIndex;
  uint64_t _presetIndexToken = 0;
  // The program list id and the selector parameter id are deliberately the
  // same number - that is how VST3 ties a unit's program list to the
  // parameter a host moves to change program.
  Vst::ParamID _presetParamId = Vst::kNoParamId;
  Vst::UnitID _presetUnitId = Vst::kRootUnitId;
  // Set from the audio thread by onRequestPresetLoad(), drained in onIdle().
  // Coalescing is correct: three program changes in one block should load the
  // last preset, not three.
  //
  // One word carries two facts, on purpose:
  //
  //   >= 0                    a preset the host asked for, not yet loaded
  //   kNoPresetRequest        nothing pending
  //   kAdoptNextPresetValue   armed by a successful setState(): the next
  //                           selector value the host sends is where the
  //                           host's selector stands, not a preset to load
  //
  // One word is what closes the race: setState() arms and drops in a single
  // store, the audio thread decides and publishes in a single compare-exchange
  // (\see onRequestPresetLoad). Armed by setState() and nowhere else, so a
  // fresh instance's first program change is a real one.
  static constexpr int64_t kNoPresetRequest = -1;
  static constexpr int64_t kAdoptNextPresetValue = -2;
  std::atomic<int64_t> _presetLoadRequest{kNoPresetRequest};
  // The selector value already in effect: the index onIdle() last acted on,
  // or the one preset_loaded() resolved. A parameter change is only a request
  // when it names something else.
  //
  // Both halves of that matter. preset_loaded() tells the host where the
  // selector now stands, and a host that hands that value straight back would
  // be asking for the preset that has just been loaded - a loop that reloads
  // the plugin's entire state for as long as the instance lives, discarding
  // whatever the user edited in between. A host is also entitled to send a
  // program list parameter's current value in every process block, which is
  // the same request arriving from the other side.
  //
  // Written on the main thread (onIdle, preset_loaded), read on the audio
  // thread (onRequestPresetLoad).
  std::atomic<int64_t> _presetIndexInEffect{-1};
  // Set when the crawl finishes; onIdle() turns it into the host notification,
  // because notifyProgramListChange() is not for a background thread.
  std::atomic<bool> _presetListChanged{false};

  // for IMidiMapping
  bool _useIMidiMapping = false;
  Vst::ParamID _IMidiMappingIDs[16][Vst::ControllerNumbers::kCountCtrlNumber] =
      {};  // 16 MappingIDs for 16 Channels
  bool _IMidiMappingEasy = true;
  uint8_t _numMidiChannels = 16;
  uint32_t _largestBlocksize = 0;
  // [Freqlab Nova] the sample size of the last setupProcessing(), for the process adapter's
  // scratch channels
  int32 _symbolicSampleSize = Vst::kSample32;

  // for timer
  struct TimerObject
  {
    uint32_t period = 0;  // if period is 0 the entry is unused (and can be reused)
    uint64_t nexttick = 0;
    clap_id timer_id = 0;
#if LIN
    Steinberg::IPtr<Steinberg::Linux::ITimerHandler> handler = nullptr;
#endif
  };
  std::vector<TimerObject> _timersObjects;

#if LIN
  Steinberg::IPtr<Steinberg::Linux::ITimerHandler> _idleHandler;

  void attachTimers(Steinberg::Linux::IRunLoop *);
  void detachTimers(Steinberg::Linux::IRunLoop *);
  // Written on the host's main thread, read from the helper thread; every
  // write to null is followed by os::idleSourceChanged() to wake the helper.
  std::atomic<Steinberg::Linux::IRunLoop *> _iRunLoop{nullptr};
#endif

#if LIN
  // for timer
  struct PosixFDObject
  {
    PosixFDObject(int f, clap_posix_fd_flags_t fl) : fd(f), flags(fl)
    {
    }
    int fd = 0;
    clap_posix_fd_flags_t flags = 0;
    Steinberg::IPtr<Steinberg::Linux::IEventHandler> handler = nullptr;
  };
  std::vector<PosixFDObject> _posixFDObjects;

  void attachPosixFD(Steinberg::Linux::IRunLoop *);
  void detachPosixFD(Steinberg::Linux::IRunLoop *);
#endif

 public:
  void fireTimer(clap_id timer_id);
  void firePosixFDIsSet(int fd, clap_posix_fd_flags_t flags);

 private:
  // INoteExpression
  Vst::NoteExpressionTypeContainer _noteExpressions;

  // add a copiler options for which NE to support
  uint32_t _expressionmap =
#if CLAP_SUPPORTS_ALL_NOTE_EXPRESSIONS
      clap_supported_note_expressions::AS_VST3_NOTE_EXPRESSION_ALL;
#else
      clap_supported_note_expressions::AS_VST3_NOTE_EXPRESSION_PRESSURE;
#endif
  std::vector<Vst::UnitID> _MIDIUnits;
};
