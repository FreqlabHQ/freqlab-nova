#pragma once

#include "clap/private/macros.h"
#include "clap/id.h"

/*
    Some information for the AAX factory/plugin structures can not
    be derived from the clap headers or structures. While in a pristine
    CLAP those information can be generated, you will need those informations
    fixed when maintaining compatibility with previously published
    versions.
*/

// CLAP_ABI was introduced in CLAP 1.1.2, for older versions we make it transparent
#ifndef CLAP_ABI
#define CLAP_ABI
#endif

// the factory extension
static const CLAP_CONSTEXPR char CLAP_PLUGIN_FACTORY_INFO_AAX[] = "clap.plugin-factory-info-as-aax/1";

// the plugin extension
static const CLAP_CONSTEXPR char CLAP_PLUGIN_AS_AAX[] = "clap.plugin-info-as-aax/1";

// clap_plugin_info_as_aax_t is being inquired for each plugin listed in the factory

/*
  AAX stem formats (AAX_EStemFormat), for format_in/format_out and the other places a stem
  format is named, so that a plugin can name one without building against the AAX SDK. The
  values are the SDK's own (AAX_STEM_FORMAT(index, channel count)), which are fixed because Pro
  Tools sessions store them, so SDK constants can be used just as well. The channel order of
  each format is listed with AAX_EStemFormat in the SDK's AAX_Enums.h.
*/
#define CLAP_AAX_STEM_FORMAT(index, channels) \
  ((uint32_t)(((uint32_t)(uint16_t)(index) << 16) | ((uint32_t)(channels) & 0xFFFFu)))
#define CLAP_AAX_STEM_MONO CLAP_AAX_STEM_FORMAT(0, 1)
#define CLAP_AAX_STEM_STEREO CLAP_AAX_STEM_FORMAT(1, 2)
#define CLAP_AAX_STEM_LCR CLAP_AAX_STEM_FORMAT(2, 3)
#define CLAP_AAX_STEM_LCRS CLAP_AAX_STEM_FORMAT(3, 4)
#define CLAP_AAX_STEM_QUAD CLAP_AAX_STEM_FORMAT(4, 4)
#define CLAP_AAX_STEM_5_0 CLAP_AAX_STEM_FORMAT(5, 5)
#define CLAP_AAX_STEM_5_1 CLAP_AAX_STEM_FORMAT(6, 6)
#define CLAP_AAX_STEM_6_0 CLAP_AAX_STEM_FORMAT(7, 6)
#define CLAP_AAX_STEM_6_1 CLAP_AAX_STEM_FORMAT(8, 7)
#define CLAP_AAX_STEM_7_0_SDDS CLAP_AAX_STEM_FORMAT(9, 7)
#define CLAP_AAX_STEM_7_1_SDDS CLAP_AAX_STEM_FORMAT(10, 8)
#define CLAP_AAX_STEM_7_0_DTS CLAP_AAX_STEM_FORMAT(11, 7)
#define CLAP_AAX_STEM_7_1_DTS CLAP_AAX_STEM_FORMAT(12, 8)
#define CLAP_AAX_STEM_7_0_2 CLAP_AAX_STEM_FORMAT(20, 9)
#define CLAP_AAX_STEM_7_1_2 CLAP_AAX_STEM_FORMAT(13, 10)
#define CLAP_AAX_STEM_5_0_2 CLAP_AAX_STEM_FORMAT(21, 7)
#define CLAP_AAX_STEM_5_1_2 CLAP_AAX_STEM_FORMAT(22, 8)
#define CLAP_AAX_STEM_5_0_4 CLAP_AAX_STEM_FORMAT(23, 9)
#define CLAP_AAX_STEM_5_1_4 CLAP_AAX_STEM_FORMAT(24, 10)
#define CLAP_AAX_STEM_7_0_4 CLAP_AAX_STEM_FORMAT(25, 11)
#define CLAP_AAX_STEM_7_1_4 CLAP_AAX_STEM_FORMAT(26, 12)
#define CLAP_AAX_STEM_7_0_6 CLAP_AAX_STEM_FORMAT(35, 13)
#define CLAP_AAX_STEM_7_1_6 CLAP_AAX_STEM_FORMAT(36, 14)
#define CLAP_AAX_STEM_9_0_4 CLAP_AAX_STEM_FORMAT(27, 13)
#define CLAP_AAX_STEM_9_1_4 CLAP_AAX_STEM_FORMAT(28, 14)
#define CLAP_AAX_STEM_9_0_6 CLAP_AAX_STEM_FORMAT(29, 15)
#define CLAP_AAX_STEM_9_1_6 CLAP_AAX_STEM_FORMAT(30, 16)
#define CLAP_AAX_STEM_AMBI_1_ACN CLAP_AAX_STEM_FORMAT(14, 4)
#define CLAP_AAX_STEM_AMBI_2_ACN CLAP_AAX_STEM_FORMAT(18, 9)
#define CLAP_AAX_STEM_AMBI_3_ACN CLAP_AAX_STEM_FORMAT(19, 16)
#define CLAP_AAX_STEM_AMBI_4_ACN CLAP_AAX_STEM_FORMAT(31, 25)
#define CLAP_AAX_STEM_AMBI_5_ACN CLAP_AAX_STEM_FORMAT(32, 36)
#define CLAP_AAX_STEM_AMBI_6_ACN CLAP_AAX_STEM_FORMAT(33, 49)
#define CLAP_AAX_STEM_AMBI_7_ACN CLAP_AAX_STEM_FORMAT(34, 64)
#define CLAP_AAX_STEM_NONE CLAP_AAX_STEM_FORMAT(-100, 0)

typedef struct clap_plugin_aax_stem_config
{
  const char *name;
  uint32_t format_in;
  uint32_t format_out;
  uint32_t plugin_id;  // AAX_eProperty_PlugInID_Native override; 0 = auto-generate
} clap_plugin_aax_stem_config_t;

// this struct describes features for ONE plugin type.
// you can override the `uint32_t aax_features` by setting it to >0, otherwise the feature string will be parsed
// you can also set the config that will be reported via additional id
/*
  clap_plugin_as_aax

  this struct describes features for ONE plugin type.

  if not provided, the wrapper code will use/generate appropriate values.
  the function pointers are not optional.

  this struct is being returned by the plugin in clap_plugin_factory_as_aax::get_aax_info()

  the issue this shall solve is that AAX declares everything at factory time which is at
  plugin time in CLAP. the information is usually extracted at factory time by a miniclap host
  that instantiates each plugin in the clap factory once and reads out some information.

  to improve start up speed, a plugin writer can provide this information on factory time, too,
  by providing the information via the clap_plugin_factory_as_aax_t factory extension.

*/

typedef struct clap_plugin_info_as_aax
{
  uint32_t aax_features;  // maps directly the AAX_EPlugInCategory enum.

  uint32_t id_manufacturer;  // AAX_eProperty_ManufacturerID, should be registered with Avid
  uint32_t id_product;       // AAX_eProperty_ProductID,
  // leave them 0x00000000 when clap-wrapper shall generate this ID from the id strings automatically

  const char *midi_in_name;        // name of the MIDI IN, set to nullptr if no MIDI in
  const char *midi_out_name;       // name of the MIDI OUT, set to nullptr if no MIDI out
  uint32_t midi_in_channel_mask;   // channel mask for the MIDI IN
  uint32_t midi_out_channel_mask;  // channel mask for the MIDI OUT

  uint32_t(CLAP_ABI *get_num_stem_configs)();
  const clap_plugin_aax_stem_config_t *(CLAP_ABI *get_stem_config)(uint32_t index);

} clap_plugin_info_as_aax_t;

/*
  clap_plugin_factory_as_aax

  all members are optional and can be set to nullptr or 0
  if not provided, the wrapper code will use/generate appropriate values
  the function pointers are not optional.

  retrieved when asking for factory CLAP_PLUGIN_FACTORY_INFO_AAX by clap_entry::get_factory()
*/

typedef struct clap_plugin_factory_as_aax
{
  const char *package_name;          // the package name, otherwise the first plugin name is being used
  const char *package_manufacturer;  // the package vendor
  uint32_t package_version;          // the actual version

  // retrieve additional information for the AAX information like plugin/component ids for bus configs etc.
  // returns nullptr if no additional information is provided or can be a nullptr itself
  const clap_plugin_info_as_aax_t *(CLAP_ABI *get_aax_info)(const clap_plugin_factory_as_aax *factory,
                                                            uint32_t index);

  bool(CLAP_ABI *can_apply_configuration)(const clap_plugin_t *plugin,
                                          const struct clap_audio_port_configuration_request *requests,
                                          uint32_t request_count);

} clap_plugin_factory_as_aax_t;

/*
  clap_plugin_factory_aax_extensions

  clap_plugin_info_as_aax_t and clap_plugin_aax_stem_config_t are part of the binary interface
  of every plugin that provides CLAP_PLUGIN_FACTORY_INFO_AAX, and the wrapper may load a .clap
  that was built separately against an older version of this header. Neither struct can grow:
  the wrapper would read fields past the end of what the plugin returned.

  Further AAX information is offered through this optional factory instead, one fixed struct
  per extension id. An extension is never changed once published; a revision gets a new id.
  Every extension is optional, and a plugin may provide this factory without
  CLAP_PLUGIN_FACTORY_INFO_AAX.

  retrieved when asking for factory CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS by clap_entry::get_factory()
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS[] =
    "clap.plugin-factory-aax-extensions/1";

typedef struct clap_plugin_factory_aax_extensions
{
  // returns the struct of extension `extension_id` for the plugin at `index` in the plugin
  // factory, or nullptr when the plugin does not provide that extension
  const void *(CLAP_ABI *get_extension)(const struct clap_plugin_factory_aax_extensions *factory,
                                        uint32_t index, const char *extension_id);
} clap_plugin_factory_aax_extensions_t;

/*
  clap_plugin_aax_stem_channel_maps

  AAX orders surround channels differently from CLAP; 5.1 is L C R Ls Rs LFE in AAX. A plugin
  that describes its stems with clap_plugin_info_as_aax_t and processes them in an order of its
  own gives the wrapper a channel map per stem config, and the wrapper reorders the channels
  between AAX and the plugin's main ports. The configuration requests the wrapper makes of a
  plugin with configurable audio ports name the speaker of every channel in the plugin's order.

  map[n] is the AAX channel (0-based, in the order the SDK lists for the stem format) that
  channel n of the plugin's main input port reads, or main output port writes. A map has one
  entry per channel of the stem format and stays valid while the plugin library is loaded.
  nullptr means the plugin uses the AAX order (always the case for mono and stereo).

  Plugins the wrapper scans instead get surround stems in AAX order, with the speakers named in
  the configuration request.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS[] =
    "clap.plugin-aax-stem-channel-maps/1";

typedef struct clap_plugin_aax_stem_channel_maps
{
  // stem_index as in clap_plugin_info_as_aax_t::get_stem_config()
  const uint8_t *(CLAP_ABI *get_channel_map)(uint32_t stem_index, bool is_input);
} clap_plugin_aax_stem_channel_maps_t;

/*
  clap_plugin_aax_sidechain

  Describes an AAX side-chain input. AAX side-chains are mono: the wrapper feeds the one
  channel to every channel of the named CLAP input port, and silence while nothing is
  connected.

  Without this extension a plugin that provides clap_plugin_info_as_aax_t has no side-chain,
  and for any other plugin the wrapper takes its first input port other than the main one
  (the port flagged CLAP_AUDIO_PORT_IS_MAIN, or the first port when none is), if there is one.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_SIDECHAIN[] = "clap.plugin-aax-sidechain/1";

typedef struct clap_plugin_aax_sidechain
{
  uint32_t input_port_index;  // index of the CLAP input port the side-chain feeds
} clap_plugin_aax_sidechain_t;

/*
  clap_plugin_aax_aux_outputs

  AAX aux output stems for the plugin's output ports other than the main one: output k feeds
  from the k-th such port, in port order. Pro Tools supports mono and stereo aux outputs only,
  and at most 256 output channels per instance including the main output. AudioSuite has no
  aux outputs; there the ports write to buffers nothing reads, as does any port past the last
  aux output.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_AUX_OUTPUTS[] = "clap.plugin-aax-aux-outputs/1";

typedef struct clap_plugin_aax_aux_output
{
  const char *name;  // shown in the Pro Tools output selector
  uint32_t format;   // CLAP_AAX_STEM_MONO or CLAP_AAX_STEM_STEREO
} clap_plugin_aax_aux_output_t;

typedef struct clap_plugin_aax_aux_outputs
{
  uint32_t count;
  const clap_plugin_aax_aux_output_t *outputs;
} clap_plugin_aax_aux_outputs_t;

/*
  clap_plugin_aax_meters

  Host meters: Pro Tools draws them in its mixer and on control surfaces (gain reduction, for
  instance). Each meter is a read-only CLAP parameter that the plugin updates with
  CLAP_EVENT_PARAM_VALUE output events; it is not offered to Pro Tools as a parameter. Every
  render the meter reads the last value as a normalized value, 0 at min_value and 1 at
  max_value, so a gain-reduction meter's parameter should run from no reduction (min) to full
  reduction (max). The meters hold 0 while the plugin is not processing.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_METERS[] = "clap.plugin-aax-meters/1";

enum clap_plugin_aax_meter_type
{
  CLAP_AAX_METER_INPUT = 0,                    // AAX_eMeterType_Input
  CLAP_AAX_METER_OUTPUT = 1,                   // AAX_eMeterType_Output
  CLAP_AAX_METER_GAIN_REDUCTION = 2,           // AAX_eMeterType_CLGain (compressor/limiter)
  CLAP_AAX_METER_EXPANDER_GAIN_REDUCTION = 3,  // AAX_eMeterType_EGGain (expander/gate)
  CLAP_AAX_METER_ANALYSIS = 4,                 // AAX_eMeterType_Analysis
  CLAP_AAX_METER_OTHER = 5,                    // AAX_eMeterType_Other
};

typedef struct clap_plugin_aax_meter
{
  clap_id param_id;     // the read-only parameter
  uint32_t meter_type;  // clap_plugin_aax_meter_type
  const char *name;
} clap_plugin_aax_meter_t;

typedef struct clap_plugin_aax_meters
{
  uint32_t count;
  const clap_plugin_aax_meter_t *meters;
} clap_plugin_aax_meters_t;

/*
  clap_plugin_aax_audiosuite

  Registers every component for AudioSuite (offline rendering in Pro Tools) as well, with an
  AAX_eProperty_PlugInID_AudioSuite next to the native ID. AudioSuite has no aux outputs.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_AUDIOSUITE[] = "clap.plugin-aax-audiosuite/1";

typedef struct clap_plugin_aax_audiosuite
{
  // The AudioSuite ID of the stem config at stem_index (as in get_stem_config()), or 0 to have
  // the wrapper derive one from the plugin id and the stem name, as it does for the native ID.
  // May be nullptr. Only called for a plugin that provides clap_plugin_info_as_aax_t.
  uint32_t(CLAP_ABI *get_plugin_id)(uint32_t stem_index);
} clap_plugin_aax_audiosuite_t;

/*
  clap_plugin_aax_page_table

  A page table file (AAX_eResourceType_PageTable): the XML that lays out the plugin's
  parameters on control surfaces such as Avid's S-series and in the Pro Tools edit window.
  The wrapper only names the file; it has to be copied into the bundle's Contents/Resources
  folder as part of the build.
*/

static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_PAGE_TABLE[] = "clap.plugin-aax-page-table/1";

typedef struct clap_plugin_aax_page_table
{
  const char *file_name;  // e.g. "MyPluginPages.xml"
} clap_plugin_aax_page_table_t;

/*
  clap_plugin_aax_processing

  [Freqlab Nova] How Pro Tools schedules the plugin: keep calling it while its input is
  silent (AAX_eProperty_Constraint_AlwaysProcess), for a tail dynamic plug-in processing
  would cut off, and the latency it starts with (AAX_eProperty_LatencyContribution), which
  the SDK asks for because a latency reported only at run time may go unnoticed.
*/
static const CLAP_CONSTEXPR char CLAP_PLUGIN_AAX_PROCESSING[] = "clap.plugin-aax-processing/1";

typedef struct clap_plugin_aax_processing
{
  bool always_process;
  uint32_t latency;  // in samples; 0 for none
} clap_plugin_aax_processing_t;

#if 0
enum clap_supported_note_expressions_aax
{
  AS_AAX_NOTE_EXPRESSION_VOLUME = 1 << 0,
  AS_AAX_NOTE_EXPRESSION_PAN = 1 << 1,
  AS_AAX_NOTE_EXPRESSION_TUNING = 1 << 2,
  AS_AAX_NOTE_EXPRESSION_VIBRATO = 1 << 3,
  AS_AAX_NOTE_EXPRESSION_EXPRESSION = 1 << 4,
  AS_AAX_NOTE_EXPRESSION_BRIGHTNESS = 1 << 5,
  AS_AAX_NOTE_EXPRESSION_PRESSURE = 1 << 6,

  AS_AAX_NOTE_EXPRESSION_ALL = (1 << 7) - 1  // just the and of the above

};

/*
  retrieve additional information for the plugin itself, if note expressions are being supported and if there
  is a limit in MIDI channels (to reduce the offered controllers etc. in the AAX host)

  This extension is optionally returned by the plugin when asked for extension CLAP_PLUGIN_AS_AAX
*/
typedef struct clap_plugin_as_aax
{
  uint32_t(CLAP_ABI *getNumMIDIChannels)(const clap_plugin *plugin, uint32_t note_port);  // return 1-16
  uint32_t(CLAP_ABI *supportedNoteExpressions)(
      const clap_plugin *plugin);  // returns a bitmap of clap_supported_note_expressions
} clap_plugin_as_aax_t;

#endif