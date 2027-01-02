#pragma once

/*
    AUv2 process Adapter
 
    Copyright (c) 2023 Timo Kaluza (defiantnerd)
 
    This file i spart of the clap-wrappers project which is released under MIT License
 
 See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.
 
 
 The process adapter is responsible to translate events, timing information
 
 */

#include <clap/clap.h>

#ifdef __GNUC__
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wextra"
#endif

#include <AudioUnitSDK/AUBase.h>

// TODO: check if additional AU headers are needed
#include <AudioToolbox/AudioToolbox.h>
#include <AudioUnit/AudioUnitParameters.h>
#include <AudioUnit/AUComponent.h>

namespace Clap::AUv2
{

class Parameter
{
 public:
  Parameter(const clap_plugin_t *plugin, const clap_plugin_params_t *clap_param_ext,
            const clap_param_info_t &clap_param);
  ~Parameter();
  const clap_param_info_t &info() const
  {
    return _info;
  }
  const CFStringRef CFString() const
  {
    return _cfstring;
  }
  // [Freqlab Nova] flags from NOVA_PLUGIN_PARAM_INFO, read once on the main thread
  void addFlags(AudioUnitParameterOptions flags)
  {
    _flags |= flags;
  }
  AudioUnitParameterOptions AudioUnitFlags() const
  {
    return _flags;
  }
  AudioUnitParameterUnit AudioUnitUnit() const
  {
    return _unit;
  }
  // [Freqlab Nova] the unit, display curve and custom unit name from
  // NOVA_PLUGIN_AU_PARAM_UNIT, as Nova's own AU backend reports them; read on the main thread
  void setUnit(AudioUnitParameterUnit unit, AudioUnitParameterOptions displayFlags, const char *unitName);
  // a +1 reference for the host (kAudioUnitParameterFlag_CFNameRelease), or null
  CFStringRef CopyUnitName() const
  {
    if (_unitName) CFRetain(_unitName);
    return _unitName;
  }
  // [Freqlab Nova] a placeholder keeping the place of a parameter the plugin no longer has
  // (NOVA_PLUGIN_PARAM_RELEASE_ORDER): listed, hidden, and never sent to the plugin
  static clap_param_info_t retiredInfo(clap_id id);
  bool isRetired() const
  {
    return _retired;
  }
  void setRetired(bool retired)
  {
    _retired = retired;
  }

  void updateInfo(const clap_plugin_t *plugin, const clap_plugin_params_t *clap_param_ext,
                  const clap_param_info_t &i);

 private:
  clap_param_info_t _info;
  CFStringRef _cfstring = nullptr;
  AudioUnitParameterOptions _flags;
  AudioUnitParameterUnit _unit = kAudioUnitParameterUnit_Generic;
  CFStringRef _unitName = nullptr;  // [Freqlab Nova]
  bool _retired = false;            // [Freqlab Nova]
};

}  // namespace Clap::AUv2
