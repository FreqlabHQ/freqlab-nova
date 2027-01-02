// [Freqlab Nova] VST3 interfaces answered from Nova's plugin extensions (clapwrapper/nova.h) and
// the CLAP extensions Nova plugins offer, so a Nova plugin built through this wrapper gives VST3
// hosts what Nova's own VST3 backend does: its MIDI controller map and MIDI learn, key
// switches, key names and remote pages (Cubase's Quick Controls).

#include "../../wrapasvst3.h"

#ifdef __GNUC__
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wextra"
#endif
#include <public.sdk/source/vst/utility/stringconvert.h>
#include <pluginterfaces/base/ibstream.h>
#ifdef __GNUC__
#pragma GCC diagnostic pop
#endif

#include <algorithm>
#include <cstring>
#include <string>
#include <vector>

#if VST_VERSION < 0x030800  // aka 3.8.anything
namespace stringconv = VST3::StringConvert;
#else
namespace stringconv = Steinberg::Vst::StringConvert;
#endif

namespace
{
// A VST3 controller number as nova.h names it; false for one Nova doesn't map.
bool novaController(Vst::CtrlNumber number, uint16_t &kind, uint16_t &cc)
{
  cc = 0;
  if (number >= 0 && number < 128)
  {
    kind = NOVA_MIDI_CONTROLLER_CC;
    cc = uint16_t(number);
    return true;
  }
  switch (number)
  {
    case Vst::ControllerNumbers::kAfterTouch:
      kind = NOVA_MIDI_CONTROLLER_CHANNEL_PRESSURE;
      return true;
    case Vst::ControllerNumbers::kPitchBend:
      kind = NOVA_MIDI_CONTROLLER_PITCH_BEND;
      return true;
    case Vst::ControllerNumbers::kCtrlProgramChange:
      kind = NOVA_MIDI_CONTROLLER_PROGRAM_CHANGE;
      return true;
    case Vst::ControllerNumbers::kCtrlPolyPressure:
      kind = NOVA_MIDI_CONTROLLER_POLY_PRESSURE;
      return true;
    default:
      return false;
  }
}

// The note input port behind event input bus `bus`: each port that takes MIDI or CLAP notes is
// a bus, in port order.
bool inputPortOfBus(const Clap::Plugin &plugin, int32 bus, uint16_t &port)
{
  auto *ports = plugin._ext._noteports;
  if (!ports || bus < 0) return false;
  int32 seen = 0;
  const auto count = ports->count(plugin._plugin, true);
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_note_port_info_t info;
    if (!ports->get(plugin._plugin, i, true, &info)) continue;
    if (!(info.supported_dialects & (CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_CLAP))) continue;
    if (seen++ == bus)
    {
      port = uint16_t(i);
      return true;
    }
  }
  return false;
}

std::string escape(const std::string &text)
{
  std::string out;
  for (char c : text)
  {
    switch (c)
    {
      case '&':
        out += "&amp;";
        break;
      case '<':
        out += "&lt;";
        break;
      case '>':
        out += "&gt;";
        break;
      case '"':
        out += "&quot;";
        break;
      case '\'':
        out += "&apos;";
        break;
      default:
        out += c;
    }
  }
  return out;
}

// A char8[64] field of the host's request, up to its NUL.
std::string field(const char8 (&bytes)[Vst::RepresentationInfo::kNameSize])
{
  return std::string(bytes, strnlen(bytes, Vst::RepresentationInfo::kNameSize));
}
}  // namespace

bool ClapAsVst3::novaMidiControllerAssignment(int32 busIndex, int16 channel, Vst::CtrlNumber number,
                                              Vst::ParamID &id)
{
  auto *map = _plugin ? _plugin->_ext._nova_midi_mapping : nullptr;
  uint16_t kind = 0, cc = 0, port = 0;
  if (!map || channel < 0 || channel > 15 || !novaController(number, kind, cc) ||
      !inputPortOfBus(*_plugin, busIndex, port))
    return false;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();
  clap_id param = CLAP_INVALID_ID;
  if (!map->get(_plugin->_plugin, port, uint8_t(channel), kind, cc, &param) || param == CLAP_INVALID_ID)
    return false;
  id = param & 0x7FFFFFFF;
  return true;
}

tresult PLUGIN_API ClapAsVst3::onLiveMIDIControllerInput(int32 busIndex, int16 channel,
                                                         Vst::CtrlNumber midiCC)
{
  auto *learn = _plugin ? _plugin->_ext._nova_midi_learn : nullptr;
  uint16_t kind = 0, cc = 0, port = 0;
  if (!learn || channel < 0 || channel > 15 || !novaController(midiCC, kind, cc) ||
      !inputPortOfBus(*_plugin, busIndex, port))
    return kResultFalse;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();
  if (!learn->live_controller(_plugin->_plugin, port, uint8_t(channel), kind, cc)) return kResultFalse;
  // the host reads the mapping again
  requestHostRestart(Vst::RestartFlags::kMidiCCAssignmentChanged);
  return kResultTrue;
}

void ClapAsVst3::nova_midi_mapping_changed()
{
  requestHostRestart(Vst::RestartFlags::kMidiCCAssignmentChanged);
}

int32 PLUGIN_API ClapAsVst3::getKeyswitchCount(int32 busIndex, int16 channel)
{
  // the key switches are on the first event bus, on every channel
  auto *switches = _plugin ? _plugin->_ext._nova_keyswitches : nullptr;
  if (!switches || busIndex != 0 || channel < 0 || channel > 15) return 0;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();
  return int32(switches->count(_plugin->_plugin));
}

tresult PLUGIN_API ClapAsVst3::getKeyswitchInfo(int32 busIndex, int16 channel, int32 keySwitchIndex,
                                                Vst::KeyswitchInfo &info)
{
  auto *switches = _plugin ? _plugin->_ext._nova_keyswitches : nullptr;
  if (!switches || busIndex != 0 || channel < 0 || channel > 15 || keySwitchIndex < 0)
    return kResultFalse;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();
  nova_keyswitch_t keyswitch{};
  if (!switches->get(_plugin->_plugin, uint32_t(keySwitchIndex), &keyswitch)) return kResultFalse;
  keyswitch.name[sizeof(keyswitch.name) - 1] = 0;
  keyswitch.short_name[sizeof(keyswitch.short_name) - 1] = 0;
  memset(&info, 0, sizeof(info));
  info.typeId = keyswitch.key_max > keyswitch.key_min ? Vst::KeyswitchTypeIDs::kKeyRangeTypeID
                                                      : Vst::KeyswitchTypeIDs::kNoteOnKeyswitchTypeID;
  stringconv::convert(keyswitch.name, info.title);
  stringconv::convert(keyswitch.short_name, info.shortTitle);
  info.keyswitchMin = keyswitch.key_min;
  info.keyswitchMax = keyswitch.key_max;
  info.keyRemapped = -1;
  info.unitId = 0;
  return kResultOk;
}

tresult PLUGIN_API ClapAsVst3::getXmlRepresentationStream(Vst::RepresentationInfo &info, IBStream *stream)
{
  // the SDK's generic and Quick Controls names with eight cells, or generic with no count
  const auto name = field(info.name);
  if (name != "Generic" && name != "Generic 8 Cells" && name != "Quick Controls 8 Cells")
    return kResultFalse;
  auto *remote = _plugin ? _plugin->_ext._remote_controls : nullptr;
  if (!remote || !stream) return kResultFalse;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();

  // one page per remote-control page, one cell per slot, a knob (or a switch, for two values)
  // per parameter, as Nova's own VST3 backend writes it
  std::string pages;
  int controls = 0;
  const auto count = remote->count(_plugin->_plugin);
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_remote_controls_page_t page{};
    if (!remote->get(_plugin->_plugin, i, &page)) continue;
    page.page_name[CLAP_NAME_SIZE - 1] = 0;
    auto slots = std::end(page.param_ids);
    while (slots != std::begin(page.param_ids) && *(slots - 1) == CLAP_INVALID_ID) --slots;
    pages += "\t\t<page name=\"" + escape(page.page_name) + "\">\n";
    for (auto slot = std::begin(page.param_ids); slot != slots; ++slot)
    {
      auto *param = *slot == CLAP_INVALID_ID ? nullptr : parameters.getParameter(*slot & 0x7FFFFFFF);
      if (!param)
      {
        pages += "\t\t\t<cell></cell>\n";
        continue;
      }
      ++controls;
      const auto &pinfo = param->getInfo();
      const auto title = stringconv::convert(pinfo.title);
      const auto shortTitle = stringconv::convert(pinfo.shortTitle);
      pages += std::string("\t\t\t<cell>\n\t\t\t\t<layer type=\"") +
               (pinfo.stepCount == 1 ? "switch" : "knob") + "\" parameterID=\"" +
               std::to_string(pinfo.id) + "\">\n\t\t\t\t\t<titleDisplay>\n\t\t\t\t\t\t<name>" +
               escape(title) + "</name>\n";
      if (shortTitle != title && !shortTitle.empty())
        pages += "\t\t\t\t\t\t<name>" + escape(shortTitle) + "</name>\n";
      pages += "\t\t\t\t\t</titleDisplay>\n\t\t\t\t</layer>\n\t\t\t</cell>\n";
    }
    pages += "\t\t</page>\n";
  }
  if (controls == 0) return kResultFalse;

  char8 classId[33] = {};
  FUID::fromTUID(_novaClassId).toString(classId);
  const auto *desc = _plugin->_plugin->desc;
  const auto host = field(info.host);
  std::string xml =
      "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"
      "<!DOCTYPE vstXML PUBLIC \"-//Steinberg//DTD VST Remote 1.1//EN\" "
      "\"http://dtd.steinberg.net/VST-Remote-1.1.dtd\">\n"
      "<vstXML version=\"1.0\">\n\t<plugin classID=\"" +
      std::string(classId) + "\" name=\"" + escape(desc && desc->name ? desc->name : "") +
      "\" vendor=\"" + escape(desc && desc->vendor ? desc->vendor : "") +
      "\"/>\n\t<representation name=\"" + escape(name) + "\" vendor=\"" + escape(field(info.vendor)) +
      "\" version=\"" + escape(field(info.version)) + "\"" +
      (host.empty() ? std::string() : " host=\"" + escape(host) + "\"") + ">\n" + pages +
      "\t</representation>\n</vstXML>\n";
  int32 written = 0;
  if (stream->write(xml.data(), int32(xml.size()), &written) != kResultOk || written != int32(xml.size()))
    return kResultFalse;
  return kResultTrue;
}

tresult PLUGIN_API ClapAsVst3::hasProgramPitchNames(Vst::ProgramListID listId, int32 programIndex)
{
  // names belong to keys, not programs
  Vst::String128 name;
  for (int16 key = 0; key < 128; ++key)
    if (getProgramPitchName(listId, programIndex, key, name) == kResultTrue) return kResultTrue;
  return kResultFalse;
}

tresult PLUGIN_API ClapAsVst3::getProgramPitchName(Vst::ProgramListID listId, int32 /*programIndex*/,
                                                   int16 midiPitch, Vst::String128 name)
{
  // The plugin's key names on its first note port: a MIDI channel's program-change list shows
  // the names for that channel or for every channel; any other list shows every name, those for
  // every channel first.
  auto *names = _plugin ? _plugin->_ext._note_name : nullptr;
  if (!names || midiPitch < 0 || midiPitch > 127) return kResultFalse;
  std::lock_guard<std::recursive_mutex> mainThreadGuard(_mainThreadLock);
  auto raise = _plugin->AlwaysMainThread();
  const auto channelOfList = _novaProgramListChannel.find(listId);
  const int16 channel = channelOfList == _novaProgramListChannel.end() ? -1 : channelOfList->second;
  std::string found;
  const auto count = names->count(_plugin->_plugin);
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_note_name_t note{};
    if (!names->get(_plugin->_plugin, i, &note)) continue;
    if (note.key != midiPitch || (note.port != -1 && note.port != 0)) continue;
    if (channel >= 0 && note.channel != -1 && note.channel != channel) continue;
    note.name[CLAP_NAME_SIZE - 1] = 0;
    // a channel's list takes the first name in the plugin's order; any other list the first
    // name for every channel, else the first name at all
    if (channel >= 0 || note.channel == -1)
    {
      found = note.name;
      break;
    }
    if (found.empty()) found = note.name;
  }
  if (found.empty()) return kResultFalse;
  stringconv::convert(found, name);
  return kResultTrue;
}

void ClapAsVst3::nova_note_names_changed()
{
  // every program list's pitch names are read again
  if (!componentHandler) return;
  FUnknownPtr<Vst::IUnitHandler> units(componentHandler);
  if (!units) return;
  for (int32 i = 0; i < getProgramListCount(); ++i)
  {
    Vst::ProgramListInfo info{};
    if (getProgramListInfo(i, info) == kResultOk) units->notifyProgramListChange(info.id, -1);
  }
}
