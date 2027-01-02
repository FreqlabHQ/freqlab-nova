// [Freqlab Nova] AU properties answered from Nova's plugin extensions (clapwrapper/nova.h), so a
// Nova plugin built through this wrapper reports what Nova's own AU backend does: typed-in
// values, short names, the parameter MIDI mappings and their learn, the key names file, the track name, the
// render context's workgroup and .aupreset files that name one of the plugin's user presets.
// Included at the end of wrapasauv2.cpp: auv2_base_classes.h is for one translation unit.

namespace free_audio::auv2_wrapper
{
namespace
{
// An AU mapping as nova.h's; false for a message Nova doesn't map (AU's note mappings).
bool toNova(const AUParameterMIDIMapping &au, nova_midi_mapping_t &nova)
{
  if (au.mScope != kAudioUnitScope_Global) return false;
  switch (au.mStatus & 0xF0)
  {
    case 0xB0:
      if (au.mData1 > 127) return false;
      nova.kind = NOVA_MIDI_CONTROLLER_CC;
      nova.number = au.mData1;
      break;
    case 0xD0:
      nova.kind = NOVA_MIDI_CONTROLLER_CHANNEL_PRESSURE;
      nova.number = 0;
      break;
    case 0xE0:
      nova.kind = NOVA_MIDI_CONTROLLER_PITCH_BEND;
      nova.number = 0;
      break;
    case 0xC0:
      nova.kind = NOVA_MIDI_CONTROLLER_PROGRAM_CHANGE;
      nova.number = 0;
      break;
    case 0xA0:
      nova.kind = NOVA_MIDI_CONTROLLER_POLY_PRESSURE;
      nova.number = 0;
      break;
    default:
      return false;
  }
  nova.channel =
      (au.mFlags & kAUParameterMIDIMapping_AnyChannelFlag) ? int16_t(-1) : int16_t(au.mStatus & 0x0F);
  nova.param_id = au.mParameterID;
  return true;
}

AUParameterMIDIMapping toAU(const nova_midi_mapping_t &nova)
{
  AUParameterMIDIMapping au{};
  au.mScope = kAudioUnitScope_Global;
  au.mParameterID = nova.param_id;
  au.mFlags = nova.channel < 0 ? kAUParameterMIDIMapping_AnyChannelFlag : 0;
  const UInt8 channel = nova.channel < 0 ? 0 : UInt8(nova.channel & 0x0F);
  switch (nova.kind)
  {
    case NOVA_MIDI_CONTROLLER_CC:
      au.mStatus = 0xB0;
      au.mData1 = UInt8(nova.number & 0x7F);
      break;
    case NOVA_MIDI_CONTROLLER_CHANNEL_PRESSURE:
      au.mStatus = 0xD0;
      break;
    case NOVA_MIDI_CONTROLLER_PITCH_BEND:
      au.mStatus = 0xE0;
      break;
    case NOVA_MIDI_CONTROLLER_PROGRAM_CHANGE:
      au.mStatus = 0xC0;
      break;
    default:
      au.mStatus = 0xA0;
      break;
  }
  au.mStatus |= channel;
  return au;
}

std::vector<nova_midi_mapping_t> novaMappings(const Clap::Plugin &plugin)
{
  auto *map = plugin._ext._nova_midi_mapping;
  if (!map || !map->list) return {};
  std::vector<nova_midi_mapping_t> all(map->list(plugin._plugin, nullptr, 0));
  all.resize(std::min<size_t>(all.size(), map->list(plugin._plugin, all.data(), (uint32_t)all.size())));
  return all;
}

// UTF-8 of a CFString, empty when it has none.
std::string utf8(CFStringRef text)
{
  if (!text) return {};
  const CFIndex size =
      CFStringGetMaximumSizeForEncoding(CFStringGetLength(text), kCFStringEncodingUTF8) + 1;
  std::string out(size_t(size), '\0');
  if (!CFStringGetCString(text, out.data(), size, kCFStringEncodingUTF8)) return {};
  out.resize(strlen(out.c_str()));
  return out;
}
}  // namespace

// The render context observer's way to the plugin: cleared when the unit goes, so a block the
// system still holds then does nothing.
struct WrapAsAUV2::NovaWorkgroupTarget
{
  std::atomic<const clap_plugin_t *> plugin{nullptr};
  const nova_plugin_audio_workgroup_t *extension = nullptr;
};

void WrapAsAUV2::setupNovaRenderContextObserver()
{
  auto *extension = _plugin ? _plugin->_ext._nova_audio_workgroup : nullptr;
  if (!extension || !extension->changed || _novaRenderContextObserver) return;
  _novaWorkgroupTarget = std::make_shared<NovaWorkgroupTarget>();
  _novaWorkgroupTarget->extension = extension;
  _novaWorkgroupTarget->plugin.store(_plugin->_plugin);
  std::weak_ptr<NovaWorkgroupTarget> target = _novaWorkgroupTarget;
  AURenderContextObserver observer = ^(const AudioUnitRenderContext *context) {
    auto alive = target.lock();
    if (!alive) return;
    if (auto *plugin = alive->plugin.load())
      alive->extension->changed(plugin, context ? (void *)context->workgroup : nullptr);
  };
  _novaRenderContextObserver = Block_copy(observer);
}

void WrapAsAUV2::releaseNovaRenderContextObserver()
{
  if (_novaWorkgroupTarget) _novaWorkgroupTarget->plugin.store(nullptr);
  _novaWorkgroupTarget.reset();
  if (_novaRenderContextObserver) Block_release(_novaRenderContextObserver);
  _novaRenderContextObserver = nullptr;
}

bool WrapAsAUV2::novaGetPropertyInfo(AudioUnitPropertyID inID, UInt32 &outDataSize, bool &outWritable,
                                     OSStatus &status)
{
  if (!_plugin) return false;
  const auto &ext = _plugin->_ext;
  switch (inID)
  {
    case kAudioUnitProperty_ParameterValueFromString:
      if (!ext._params) return false;
      outDataSize = sizeof(AudioUnitParameterValueFromString);
      outWritable = true;
      break;
    case kAudioUnitProperty_ParameterIDName:
      if (!ext._nova_param_short_names) return false;
      outDataSize = sizeof(AudioUnitParameterIDName);
      outWritable = false;
      break;
    case kAudioUnitProperty_AllParameterMIDIMappings:
    {
      if (!ext._nova_midi_mapping) return false;
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      _novaMappingCount = novaMappings(*_plugin).size();
      outDataSize = UInt32(_novaMappingCount * sizeof(AUParameterMIDIMapping));
      outWritable = ext._nova_midi_learn != nullptr;
      break;
    }
    case kAudioUnitProperty_AddParameterMIDIMapping:
    case kAudioUnitProperty_RemoveParameterMIDIMapping:
    case kAudioUnitProperty_HotMapParameterMIDIMapping:
      if (!ext._nova_midi_mapping || !ext._nova_midi_learn) return false;
      outDataSize = sizeof(AUParameterMIDIMapping);
      outWritable = true;
      break;
    case kMusicDeviceProperty_MIDIXMLNames:
      if (!ext._nova_midnam) return false;
      outDataSize = sizeof(CFURLRef);
      outWritable = false;
      break;
    case kAudioUnitProperty_RenderContextObserver:
      if (!_novaRenderContextObserver) return false;
      outDataSize = sizeof(AURenderContextObserver);
      outWritable = false;
      break;
    default:
      return false;
  }
  status = noErr;
  return true;
}

bool WrapAsAUV2::novaGetProperty(AudioUnitPropertyID inID, void *outData, OSStatus &status)
{
  if (!_plugin) return false;
  const auto &ext = _plugin->_ext;
  switch (inID)
  {
    case kAudioUnitProperty_ParameterValueFromString:
    {
      if (!ext._params) return false;
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      auto *request = static_cast<AudioUnitParameterValueFromString *>(outData);
      const auto text = utf8(request->inString);
      double value = 0;
      if (text.empty() || !ext._params->text_to_value(_plugin->_plugin, request->inParamID, text.c_str(), &value))
      {
        status = kAudioUnitErr_InvalidPropertyValue;
        return true;
      }
      request->outValue = AudioUnitParameterValue(value);
      status = noErr;
      return true;
    }
    case kAudioUnitProperty_ParameterIDName:
    {
      // the plugin's short name when the host wants fewer characters, else the name cut to
      // that many
      if (!ext._nova_param_short_names) return false;
      auto *request = static_cast<AudioUnitParameterIDName *>(outData);
      CFStringRef full = nullptr;
      {
        std::lock_guard<std::mutex> guard(_paramTreeMutex);
        auto found = _parametertree.find(request->inID);
        if (found == _parametertree.end())
        {
          status = kAudioUnitErr_InvalidParameter;
          return true;
        }
        full = found->second->CFString();
        CFRetain(full);
      }
      request->outName = full;
      if (request->inDesiredLength > 0 && CFStringGetLength(full) > request->inDesiredLength)
      {
        auto guarantee_mainthread = _plugin->AlwaysMainThread();
        char name[CLAP_NAME_SIZE] = {};
        if (ext._nova_param_short_names->get(_plugin->_plugin, request->inID,
                                             uint32_t(request->inDesiredLength), name, sizeof(name)))
          request->outName = CFStringCreateWithCString(kCFAllocatorDefault, name, kCFStringEncodingUTF8);
        else
          request->outName = CFStringCreateWithSubstring(kCFAllocatorDefault, full,
                                                         CFRangeMake(0, request->inDesiredLength));
        CFRelease(full);
      }
      status = request->outName ? OSStatus(noErr) : OSStatus(kAudioUnitErr_InvalidPropertyValue);
      return true;
    }
    case kAudioUnitProperty_AllParameterMIDIMappings:
    {
      if (!ext._nova_midi_mapping) return false;
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      // No more than the size the host was given: a learn may have added one since.
      const auto all = novaMappings(*_plugin);
      auto *out = static_cast<AUParameterMIDIMapping *>(outData);
      for (size_t i = 0; i < std::min(all.size(), _novaMappingCount); ++i) out[i] = toAU(all[i]);
      status = noErr;
      return true;
    }
    case kAudioUnitProperty_HotMapParameterMIDIMapping:
    {
      if (!ext._nova_midi_learn) return false;
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      clap_id waiting = CLAP_INVALID_ID;
      if (!ext._nova_midi_learn->learning(_plugin->_plugin, &waiting))
      {
        status = kAudioUnitErr_InvalidPropertyValue;
        return true;
      }
      nova_midi_mapping_t mapping{-1, NOVA_MIDI_CONTROLLER_CC, 0, waiting};
      auto au = toAU(mapping);
      au.mStatus = 0;
      *static_cast<AUParameterMIDIMapping *>(outData) = au;
      status = noErr;
      return true;
    }
    case kMusicDeviceProperty_MIDIXMLNames:
    {
      if (!ext._nova_midnam) return false;
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      char path[4096] = {};
      if (!ext._nova_midnam->write(_plugin->_plugin, path, sizeof(path)))
      {
        status = kAudioUnitErr_InvalidPropertyValue;
        return true;
      }
      // the host releases the URL
      *static_cast<CFURLRef *>(outData) = CFURLCreateFromFileSystemRepresentation(
          kCFAllocatorDefault, reinterpret_cast<const UInt8 *>(path), CFIndex(strlen(path)), false);
      status = noErr;
      return true;
    }
    case kAudioUnitProperty_RenderContextObserver:
      if (!_novaRenderContextObserver) return false;
      // a +1 reference, as Nova's own AU backend gives it
      *static_cast<AURenderContextObserver *>(outData) = Block_copy(_novaRenderContextObserver);
      status = noErr;
      return true;
    default:
      return false;
  }
}

bool WrapAsAUV2::novaSetProperty(AudioUnitPropertyID inID, const void *inData, UInt32 inDataSize,
                                 OSStatus &status)
{
  if (!_plugin) return false;
  const auto &ext = _plugin->_ext;
  switch (inID)
  {
    case kAudioUnitProperty_AllParameterMIDIMappings:
    case kAudioUnitProperty_AddParameterMIDIMapping:
    case kAudioUnitProperty_RemoveParameterMIDIMapping:
    case kAudioUnitProperty_HotMapParameterMIDIMapping:
    {
      auto *learn = ext._nova_midi_learn;
      if (!learn || !ext._nova_midi_mapping) return false;
      if (inDataSize % sizeof(AUParameterMIDIMapping) != 0 || (inDataSize > 0 && !inData))
      {
        status = kAudioUnitErr_InvalidPropertyValue;
        return true;
      }
      auto guarantee_mainthread = _plugin->AlwaysMainThread();
      std::vector<AUParameterMIDIMapping> maps(inDataSize / sizeof(AUParameterMIDIMapping));
      if (!maps.empty()) memcpy(maps.data(), inData, inDataSize);
      status = noErr;
      if (inID == kAudioUnitProperty_HotMapParameterMIDIMapping)
      {
        // learn the next controller for the parameter named (AU sends no controller)
        if (maps.empty())
          learn->learn(_plugin->_plugin, CLAP_INVALID_ID);
        else if (!learn->learn(_plugin->_plugin, maps[0].mParameterID))
          status = kAudioUnitErr_InvalidParameter;
        return true;
      }
      if (inID == kAudioUnitProperty_AllParameterMIDIMappings)
        for (const auto &current : novaMappings(*_plugin)) learn->set(_plugin->_plugin, &current, false);
      const bool assign = inID != kAudioUnitProperty_RemoveParameterMIDIMapping;
      for (const auto &map : maps)
      {
        nova_midi_mapping_t mapping{};
        if (toNova(map, mapping)) learn->set(_plugin->_plugin, &mapping, assign);
      }
      PropertyChanged(kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global, 0);
      return true;
    }
    default:
      return false;
  }
}

void WrapAsAUV2::novaContextNameChanged(void *inRefCon, AudioUnit, AudioUnitPropertyID, AudioUnitScope,
                                        AudioUnitElement)
{
  // AUBase keeps the name the host set; the plugin reads it back through track_info_get
  auto *self = static_cast<WrapAsAUV2 *>(inRefCon);
  if (self->_plugin && self->_plugin->_ext._trackinfo)
  {
    auto guarantee_mainthread = self->_plugin->AlwaysMainThread();
    self->_plugin->_ext._trackinfo->changed(self->_plugin->_plugin);
  }
}

void WrapAsAUV2::nova_midi_mapping_changed()
{
  PropertyChanged(kAudioUnitProperty_AllParameterMIDIMappings, kAudioUnitScope_Global, 0);
}

bool WrapAsAUV2::track_info_get(clap_track_info_t *info)
{
  // [Freqlab Nova] the track name the host set as kAudioUnitProperty_ContextName
  const auto name = utf8(GetContextName());
  if (!info || name.empty()) return false;
  memset(info, 0, sizeof(*info));
  info->flags = CLAP_TRACK_INFO_HAS_TRACK_NAME;
  strncpy(info->name, name.c_str(), sizeof(info->name) - 1);
  return true;
}

OSStatus WrapAsAUV2::loadNovaUserPreset(CFStringRef fileName)
{
  auto *presets = _plugin ? _plugin->_ext._nova_user_preset_file : nullptr;
  const auto file = utf8(fileName);
  if (!presets || !presets->load || file.empty()) return kAudioUnitErr_InvalidPropertyValue;
  return presets->load(_plugin->_plugin, file.c_str()) ? OSStatus(noErr)
                                                       : OSStatus(kAudioUnitErr_InvalidPropertyValue);
}
}  // namespace free_audio::auv2_wrapper
