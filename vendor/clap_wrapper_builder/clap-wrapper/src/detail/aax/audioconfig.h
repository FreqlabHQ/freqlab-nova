#pragma once

#include <vector>
#include <string>

#include "clap_proxy.h"
#include "factory.h"

namespace CLAPAAX
{

typedef struct stemformat_combi
{
  std::string name;
  uint32_t format_in;
  uint32_t format_out;
  uint32_t plugin_id = 0;             // AAX_eProperty_PlugInID_Native override; 0 = auto-generate
  uint32_t plugin_id_audiosuite = 0;  // AAX_eProperty_PlugInID_AudioSuite override; 0 = auto-generate
} stemformat_combi_t;

typedef struct sAAXStemIndexToClapMap
{
  const char *identifier;
  uint32_t aaxStemformat;
  const uint8_t *clapmap;
  size_t mapsize;
} sAAXStemIndexToClapMap_t;

// One AAX aux output stem, fed by the k-th non-main CLAP output port.
struct aux_output_t
{
  std::string name;
  uint32_t format;   // AAX_EStemFormat, mono or stereo
  uint32_t ordinal;  // k: which non-main output port feeds it
};

// One AAX host meter, as described (clap_plugin_aax_meter_t with the SDK values resolved).
// Meter k is registered as meterID(k).
struct meter_info_t
{
  clap_id param_id;
  uint32_t aax_meter_type;         // AAX_EMeterType
  uint32_t aax_meter_orientation;  // AAX_EMeterOrientation
  std::string name;
};

// The ID of meter `index` for AddMeters() and AddMeterDescription().
inline uint32_t meterID(uint32_t index)
{
  return ((uint32_t)'M' << 24 | (uint32_t)'e' << 16 | (uint32_t)'t' << 8 | (uint32_t)'r') + index;
}

struct plugin_bus_info_t
{
  std::vector<stemformat_combi_t> stemformats;
  bool has_midi_in = false;
  bool has_midi_out = false;
  std::string midi_in_name;
  std::string midi_out_name;
  bool has_sidechain = false;  // describe an AAX side-chain input
  std::vector<aux_output_t> aux_outputs;
  std::vector<meter_info_t> meters;
  bool audiosuite = false;  // also register the components for AudioSuite
};

plugin_bus_info_t getAvailableBusConfigs(Clap::Library *factory, uint32_t index);

// The struct of an extension from CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS for the plugin at
// `index`, or nullptr when the plugin does not provide that extension.
const void *getAAXExtension(const Clap::Library *factory, uint32_t index, const char *extension_id);

// The CLAP input port the AAX side-chain feeds, or -1 for none: what the plugin declared
// with CLAP_PLUGIN_AAX_SIDECHAIN, otherwise (for a plugin without clap_plugin_info_as_aax_t)
// its first input port other than the main one. `plugin` and `audioports` may be a scan
// instance or the instance being initialized.
// The CLAP speaker (CLAP_SURROUND_*) of each AAX channel of a surround stem format, in AAX
// order, or nullptr for a format without such a table (mono and stereo need none; ambisonic
// formats are not described this way).
const uint8_t *getClapSurroundMap(uint32_t aaxStemFormat, size_t &channels);

// The channel maps (see clap_plugin_aax_stem_channel_maps_t) the plugin at `index` declared
// for its stem config with these formats; left empty where it declared none or an invalid one.
void getStemChannelMaps(const Clap::Library *factory, uint32_t index, uint32_t format_in,
                        uint32_t format_out, std::vector<uint8_t> &map_in,
                        std::vector<uint8_t> &map_out);

// The aux output stems the plugin at `index` declared with CLAP_PLUGIN_AAX_AUX_OUTPUTS,
// leaving out any AAX cannot describe.
std::vector<aux_output_t> getAuxOutputs(const Clap::Library *factory, uint32_t index);

// The host meters the plugin at `index` declared with CLAP_PLUGIN_AAX_METERS.
std::vector<meter_info_t> getMeters(const Clap::Library *factory, uint32_t index);

int32_t getSidechainPort(const Clap::Library *factory, uint32_t index, const clap_plugin_t *plugin,
                         const clap_plugin_audio_ports_t *audioports);

}  // namespace CLAPAAX