#include "audioconfig.h"
#include "clapwrapper/aax.h"

#include "AAX_IEffectDescriptor.h"
#include "AAX_IComponentDescriptor.h"
#include "AAX_IPropertyMap.h"

namespace CLAPAAX
{
// clang-format off

  // static maps of channel mappings for CLAP surround from AAX STEM formats
  // the order is defined by the AAX stem channel format, see AAX_Enums.h for "enum AAX_EStemFormat"
  //
  // there are a few assumptions here, since AAX does not completely map with this
  // 
  // ** Ls/Rs in 5.1/7.1
  // mapped to consistently to "Side", so Lss/Rss -> SL/SR and Lsr/Rsr -> BL/BR
  //
  // ** Lw/Rw ("Wide")
  // CLAP does not have Wide-Channels, so they will go to front, so Lw/Rw -> FLC/FRC. This seems to be a common pattern.
  //
  // ** Top Middle (Ltm/Rtm)
  // mapped to their CLAP equivalents (TFL/TFR/TSL/TSR/TBL/TBR/TC/TFC/TBC).
  //
  // additional note: if you, dearest reader, find any issue with the following definition,
  // please open a github issue, this is a "there be dragons" area for me

  // AAX -> CLAP channel constants
#define AAX_M    CLAP_SURROUND_FC
#define AAX_L    CLAP_SURROUND_FL
#define AAX_R    CLAP_SURROUND_FR
#define AAX_C    CLAP_SURROUND_FC
#define AAX_LFE  CLAP_SURROUND_LFE
#define AAX_Lc   CLAP_SURROUND_FLC
#define AAX_Rc   CLAP_SURROUND_FRC
#define AAX_Ls   CLAP_SURROUND_SL
#define AAX_Rs   CLAP_SURROUND_SR
#define AAX_Lss  CLAP_SURROUND_SL
#define AAX_Rss  CLAP_SURROUND_SR
#define AAX_Lsr  CLAP_SURROUND_BL
#define AAX_Rsr  CLAP_SURROUND_BR
#define AAX_S    CLAP_SURROUND_BC
#define AAX_Cs   CLAP_SURROUND_BC
#define AAX_Lw   CLAP_SURROUND_FLC
#define AAX_Rw   CLAP_SURROUND_FRC

// Top / Height channels
#define AAX_Ltf  CLAP_SURROUND_TFL
#define AAX_Rtf  CLAP_SURROUND_TFR
#define AAX_Ltm  CLAP_SURROUND_TSL
#define AAX_Rtm  CLAP_SURROUND_TSR
#define AAX_Ltr  CLAP_SURROUND_TBL
#define AAX_Rtr  CLAP_SURROUND_TBR
#define AAX_Lts  CLAP_SURROUND_TSL
#define AAX_Rts  CLAP_SURROUND_TSR
#define AAX_TC   CLAP_SURROUND_TC
#define AAX_TFC  CLAP_SURROUND_TFC
#define AAX_TBC  CLAP_SURROUND_TBC

  static const uint8_t aax2clap_Mono[] = { AAX_M };
  static const uint8_t aax2clap_Stereo[] = { AAX_L,                              AAX_R };
  static const uint8_t aax2clap_LCR[] = { AAX_L,         AAX_C,               AAX_R };
  static const uint8_t aax2clap_LCRS[] = { AAX_L,         AAX_C,               AAX_R, AAX_S };
  static const uint8_t aax2clap_Quad[] = { AAX_L,                              AAX_R, AAX_Ls, AAX_Rs };
  static const uint8_t aax2clap_5_0[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs };
  static const uint8_t aax2clap_5_1[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs, AAX_LFE };
  static const uint8_t aax2clap_6_0[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Cs, AAX_Rs };
  static const uint8_t aax2clap_6_1[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Cs, AAX_Rs, AAX_LFE };
  static const uint8_t aax2clap_7_0_SDDS[] = { AAX_L, AAX_Lc, AAX_C, AAX_Rc,       AAX_R, AAX_Ls, AAX_Rs };
  static const uint8_t aax2clap_7_1_SDDS[] = { AAX_L, AAX_Lc, AAX_C, AAX_Rc,       AAX_R, AAX_Ls, AAX_Rs, AAX_LFE };
  static const uint8_t aax2clap_7_0_DTS[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr };
  static const uint8_t aax2clap_7_1_DTS[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE };
  static const uint8_t aax2clap_7_0_2[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_Lts, AAX_Rts };
  static const uint8_t aax2clap_7_1_2[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE, AAX_Lts, AAX_Rts };
  static const uint8_t aax2clap_5_0_2[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs, AAX_Ltm, AAX_Rtm };
  static const uint8_t aax2clap_5_1_2[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs, AAX_LFE, AAX_Ltm, AAX_Rtm };
  static const uint8_t aax2clap_5_0_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_5_1_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Ls, AAX_Rs, AAX_LFE, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_7_0_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_7_1_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_7_0_6[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_Ltf, AAX_Rtf, AAX_Ltm, AAX_Rtm, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_7_1_6[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE, AAX_Ltf, AAX_Rtf, AAX_Ltm, AAX_Rtm, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_9_0_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lw, AAX_Rw, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_9_1_4[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lw, AAX_Rw, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE, AAX_Ltf, AAX_Rtf, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_9_0_6[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lw, AAX_Rw, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_Ltf, AAX_Rtf, AAX_Ltm, AAX_Rtm, AAX_Ltr, AAX_Rtr };
  static const uint8_t aax2clap_9_1_6[] = { AAX_L,         AAX_C,               AAX_R, AAX_Lw, AAX_Rw, AAX_Lss, AAX_Rss, AAX_Lsr, AAX_Rsr, AAX_LFE, AAX_Ltf, AAX_Rtf, AAX_Ltm, AAX_Rtm, AAX_Ltr, AAX_Rtr };

#undef AAX_M 
#undef AAX_L 
#undef AAX_R 
#undef AAX_C 
#undef AAX_LF
#undef AAX_Lc
#undef AAX_Rc
#undef AAX_Ls
#undef AAX_Rs
#undef AAX_Ls
#undef AAX_Rs
#undef AAX_Ls
#undef AAX_Rs
#undef AAX_S 
#undef AAX_Cs
#undef AAX_Lw
#undef AAX_Rw

#undef AAX_Ltf 
#undef AAX_Rtf 
#undef AAX_Ltm 
#undef AAX_Rtm 
#undef AAX_Ltr 
#undef AAX_Rtr 
#undef AAX_Lts 
#undef AAX_Rts 
#undef AAX_TC  
#undef AAX_TFC 
#undef AAX_TBC

// clang-format on

static sAAXStemIndexToClapMap_t aaxchannelmaps[] = {
    {"Mono", AAX_eStemFormat_Mono, aax2clap_Mono, sizeof(aax2clap_Mono)},
    {"Stereo", AAX_eStemFormat_Stereo, aax2clap_Stereo, sizeof(aax2clap_Stereo)},
    {"LCR", AAX_eStemFormat_LCR, aax2clap_LCR, sizeof(aax2clap_LCR)},
    {"LCRS", AAX_eStemFormat_LCRS, aax2clap_LCRS, sizeof(aax2clap_LCRS)},
    {"Quad", AAX_eStemFormat_Quad, aax2clap_Quad, sizeof(aax2clap_Quad)},
    {"5_0", AAX_eStemFormat_5_0, aax2clap_5_0, sizeof(aax2clap_5_0)},
    {"5_1", AAX_eStemFormat_5_1, aax2clap_5_1, sizeof(aax2clap_5_1)},
    {"6_0", AAX_eStemFormat_6_0, aax2clap_6_0, sizeof(aax2clap_6_0)},
    {"6_1", AAX_eStemFormat_6_1, aax2clap_6_1, sizeof(aax2clap_6_1)},
    {"7_0_SDDS", AAX_eStemFormat_7_0_SDDS, aax2clap_7_0_SDDS, sizeof(aax2clap_7_0_SDDS)},
    {"7_1_SDDS", AAX_eStemFormat_7_1_SDDS, aax2clap_7_1_SDDS, sizeof(aax2clap_7_1_SDDS)},
    {"7_0_DTS", AAX_eStemFormat_7_0_DTS, aax2clap_7_0_DTS, sizeof(aax2clap_7_0_DTS)},
    {"7_1_DTS", AAX_eStemFormat_7_1_DTS, aax2clap_7_1_DTS, sizeof(aax2clap_7_1_DTS)},
    {"7_0_2", AAX_eStemFormat_7_0_2, aax2clap_7_0_2, sizeof(aax2clap_7_0_2)},
    {"7_1_2", AAX_eStemFormat_7_1_2, aax2clap_7_1_2, sizeof(aax2clap_7_1_2)},
    {"5_0_2", AAX_eStemFormat_5_0_2, aax2clap_5_0_2, sizeof(aax2clap_5_0_2)},
    {"5_1_2", AAX_eStemFormat_5_1_2, aax2clap_5_1_2, sizeof(aax2clap_5_1_2)},
    {"5_0_4", AAX_eStemFormat_5_0_4, aax2clap_5_0_4, sizeof(aax2clap_5_0_4)},
    {"5_1_4", AAX_eStemFormat_5_1_4, aax2clap_5_1_4, sizeof(aax2clap_5_1_4)},
    {"7_0_4", AAX_eStemFormat_7_0_4, aax2clap_7_0_4, sizeof(aax2clap_7_0_4)},
    {"7_1_4", AAX_eStemFormat_7_1_4, aax2clap_7_1_4, sizeof(aax2clap_7_1_4)},
    {"7_0_6", AAX_eStemFormat_7_0_6, aax2clap_7_0_6, sizeof(aax2clap_7_0_6)},
    {"7_1_6", AAX_eStemFormat_7_1_6, aax2clap_7_1_6, sizeof(aax2clap_7_1_6)},
    {"9_0_4", AAX_eStemFormat_9_0_4, aax2clap_9_0_4, sizeof(aax2clap_9_0_4)},
    {"9_1_4", AAX_eStemFormat_9_1_4, aax2clap_9_1_4, sizeof(aax2clap_9_1_4)},
    {"9_0_6", AAX_eStemFormat_9_0_6, aax2clap_9_0_6, sizeof(aax2clap_9_0_6)},
    {"9_1_6", AAX_eStemFormat_9_1_6, aax2clap_9_1_6, sizeof(aax2clap_9_1_6)},
};

// The stem format constants of clapwrapper/aax.h are the SDK's values.
static_assert(CLAP_AAX_STEM_MONO == (uint32_t)AAX_eStemFormat_Mono, "CLAP_AAX_STEM_MONO");
static_assert(CLAP_AAX_STEM_STEREO == (uint32_t)AAX_eStemFormat_Stereo, "CLAP_AAX_STEM_STEREO");
static_assert(CLAP_AAX_STEM_LCR == (uint32_t)AAX_eStemFormat_LCR, "CLAP_AAX_STEM_LCR");
static_assert(CLAP_AAX_STEM_LCRS == (uint32_t)AAX_eStemFormat_LCRS, "CLAP_AAX_STEM_LCRS");
static_assert(CLAP_AAX_STEM_QUAD == (uint32_t)AAX_eStemFormat_Quad, "CLAP_AAX_STEM_QUAD");
static_assert(CLAP_AAX_STEM_5_0 == (uint32_t)AAX_eStemFormat_5_0, "CLAP_AAX_STEM_5_0");
static_assert(CLAP_AAX_STEM_5_1 == (uint32_t)AAX_eStemFormat_5_1, "CLAP_AAX_STEM_5_1");
static_assert(CLAP_AAX_STEM_6_0 == (uint32_t)AAX_eStemFormat_6_0, "CLAP_AAX_STEM_6_0");
static_assert(CLAP_AAX_STEM_6_1 == (uint32_t)AAX_eStemFormat_6_1, "CLAP_AAX_STEM_6_1");
static_assert(CLAP_AAX_STEM_7_0_SDDS == (uint32_t)AAX_eStemFormat_7_0_SDDS, "CLAP_AAX_STEM_7_0_SDDS");
static_assert(CLAP_AAX_STEM_7_1_SDDS == (uint32_t)AAX_eStemFormat_7_1_SDDS, "CLAP_AAX_STEM_7_1_SDDS");
static_assert(CLAP_AAX_STEM_7_0_DTS == (uint32_t)AAX_eStemFormat_7_0_DTS, "CLAP_AAX_STEM_7_0_DTS");
static_assert(CLAP_AAX_STEM_7_1_DTS == (uint32_t)AAX_eStemFormat_7_1_DTS, "CLAP_AAX_STEM_7_1_DTS");
static_assert(CLAP_AAX_STEM_7_0_2 == (uint32_t)AAX_eStemFormat_7_0_2, "CLAP_AAX_STEM_7_0_2");
static_assert(CLAP_AAX_STEM_7_1_2 == (uint32_t)AAX_eStemFormat_7_1_2, "CLAP_AAX_STEM_7_1_2");
static_assert(CLAP_AAX_STEM_5_0_2 == (uint32_t)AAX_eStemFormat_5_0_2, "CLAP_AAX_STEM_5_0_2");
static_assert(CLAP_AAX_STEM_5_1_2 == (uint32_t)AAX_eStemFormat_5_1_2, "CLAP_AAX_STEM_5_1_2");
static_assert(CLAP_AAX_STEM_5_0_4 == (uint32_t)AAX_eStemFormat_5_0_4, "CLAP_AAX_STEM_5_0_4");
static_assert(CLAP_AAX_STEM_5_1_4 == (uint32_t)AAX_eStemFormat_5_1_4, "CLAP_AAX_STEM_5_1_4");
static_assert(CLAP_AAX_STEM_7_0_4 == (uint32_t)AAX_eStemFormat_7_0_4, "CLAP_AAX_STEM_7_0_4");
static_assert(CLAP_AAX_STEM_7_1_4 == (uint32_t)AAX_eStemFormat_7_1_4, "CLAP_AAX_STEM_7_1_4");
static_assert(CLAP_AAX_STEM_7_0_6 == (uint32_t)AAX_eStemFormat_7_0_6, "CLAP_AAX_STEM_7_0_6");
static_assert(CLAP_AAX_STEM_7_1_6 == (uint32_t)AAX_eStemFormat_7_1_6, "CLAP_AAX_STEM_7_1_6");
static_assert(CLAP_AAX_STEM_9_0_4 == (uint32_t)AAX_eStemFormat_9_0_4, "CLAP_AAX_STEM_9_0_4");
static_assert(CLAP_AAX_STEM_9_1_4 == (uint32_t)AAX_eStemFormat_9_1_4, "CLAP_AAX_STEM_9_1_4");
static_assert(CLAP_AAX_STEM_9_0_6 == (uint32_t)AAX_eStemFormat_9_0_6, "CLAP_AAX_STEM_9_0_6");
static_assert(CLAP_AAX_STEM_9_1_6 == (uint32_t)AAX_eStemFormat_9_1_6, "CLAP_AAX_STEM_9_1_6");
static_assert(CLAP_AAX_STEM_AMBI_1_ACN == (uint32_t)AAX_eStemFormat_Ambi_1_ACN,
              "CLAP_AAX_STEM_AMBI_1_ACN");
static_assert(CLAP_AAX_STEM_AMBI_2_ACN == (uint32_t)AAX_eStemFormat_Ambi_2_ACN,
              "CLAP_AAX_STEM_AMBI_2_ACN");
static_assert(CLAP_AAX_STEM_AMBI_3_ACN == (uint32_t)AAX_eStemFormat_Ambi_3_ACN,
              "CLAP_AAX_STEM_AMBI_3_ACN");
static_assert(CLAP_AAX_STEM_AMBI_4_ACN == (uint32_t)AAX_eStemFormat_Ambi_4_ACN,
              "CLAP_AAX_STEM_AMBI_4_ACN");
static_assert(CLAP_AAX_STEM_AMBI_5_ACN == (uint32_t)AAX_eStemFormat_Ambi_5_ACN,
              "CLAP_AAX_STEM_AMBI_5_ACN");
static_assert(CLAP_AAX_STEM_AMBI_6_ACN == (uint32_t)AAX_eStemFormat_Ambi_6_ACN,
              "CLAP_AAX_STEM_AMBI_6_ACN");
static_assert(CLAP_AAX_STEM_AMBI_7_ACN == (uint32_t)AAX_eStemFormat_Ambi_7_ACN,
              "CLAP_AAX_STEM_AMBI_7_ACN");
static_assert(CLAP_AAX_STEM_NONE == (uint32_t)AAX_eStemFormat_None, "CLAP_AAX_STEM_NONE");

const uint8_t *getClapSurroundMap(uint32_t aaxStemFormat, size_t &channels)
{
  for (const auto &i : aaxchannelmaps)
  {
    if (i.aaxStemformat == aaxStemFormat)
    {
      channels = i.mapsize;
      return i.clapmap;
    }
  }
  channels = 0;
  return nullptr;
}

// A channel map must name every AAX channel of the stem exactly once.
static void copyChannelMap(const uint8_t *map, uint32_t format, std::vector<uint8_t> &result)
{
  result.clear();
  if (!map) return;
  const uint32_t channels = AAX_STEM_FORMAT_CHANNEL_COUNT(format);
  std::vector<bool> seen(channels, false);
  for (uint32_t c = 0; c < channels; ++c)
  {
    if (map[c] >= channels || seen[map[c]])
    {
      LOGINFO("[ERROR] ignoring an invalid AAX channel map for stem format {:#x}", format);
      return;
    }
    seen[map[c]] = true;
  }
  result.assign(map, map + channels);
}

void getStemChannelMaps(const Clap::Library *factory, uint32_t index, uint32_t format_in,
                        uint32_t format_out, std::vector<uint8_t> &map_in, std::vector<uint8_t> &map_out)
{
  map_in.clear();
  map_out.clear();
  auto *maps = static_cast<const clap_plugin_aax_stem_channel_maps_t *>(
      getAAXExtension(factory, index, CLAP_PLUGIN_AAX_STEM_CHANNEL_MAPS));
  const auto *info = factory->get_aax_info(index);
  if (!maps || !maps->get_channel_map || !info) return;

  const uint32_t N = info->get_num_stem_configs();
  for (uint32_t i = 0; i < N; ++i)
  {
    const auto *stem = info->get_stem_config(i);
    if (!stem || stem->format_in != format_in || stem->format_out != format_out) continue;
    copyChannelMap(maps->get_channel_map(i, true), format_in, map_in);
    copyChannelMap(maps->get_channel_map(i, false), format_out, map_out);
    return;
  }
}

const void *getAAXExtension(const Clap::Library *factory, uint32_t index, const char *extension_id)
{
  if (!factory->_pluginEntry) return nullptr;
  auto *ext = static_cast<const clap_plugin_factory_aax_extensions_t *>(
      factory->_pluginEntry->get_factory(CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS));
  if (!ext || !ext->get_extension) return nullptr;
  return ext->get_extension(ext, index, extension_id);
}

std::vector<aux_output_t> getAuxOutputs(const Clap::Library *factory, uint32_t index)
{
  std::vector<aux_output_t> result;
  auto *aux = static_cast<const clap_plugin_aax_aux_outputs_t *>(
      getAAXExtension(factory, index, CLAP_PLUGIN_AAX_AUX_OUTPUTS));
  if (!aux || !aux->outputs) return result;

  for (uint32_t i = 0; i < aux->count; ++i)
  {
    // At most 15: with a stereo pair each that keeps every main stem within the
    // 256 output channels Pro Tools allows an instance.
    if (result.size() == 15)
    {
      LOGINFO("[ERROR] ignoring aux outputs from {} on: at most 15 are supported", i);
      break;
    }
    const auto &out = aux->outputs[i];
    // Pro Tools supports mono and stereo aux outputs only.
    if (out.format != (uint32_t)AAX_eStemFormat_Mono && out.format != (uint32_t)AAX_eStemFormat_Stereo)
    {
      LOGINFO("[ERROR] aux output {} has stem format {:#x}, AAX supports mono and stereo only", i,
              out.format);
      continue;
    }
    result.push_back({out.name ? out.name : fmt::format("Aux {}", i + 1), out.format, i});
  }
  return result;
}

static AAX_EMeterType aaxMeterType(uint32_t type)
{
  switch (type)
  {
    case CLAP_AAX_METER_INPUT:
      return AAX_eMeterType_Input;
    case CLAP_AAX_METER_OUTPUT:
      return AAX_eMeterType_Output;
    case CLAP_AAX_METER_GAIN_REDUCTION:
      return AAX_eMeterType_CLGain;
    case CLAP_AAX_METER_EXPANDER_GAIN_REDUCTION:
      return AAX_eMeterType_EGGain;
    case CLAP_AAX_METER_ANALYSIS:
      return AAX_eMeterType_Analysis;
    default:
      return AAX_eMeterType_Other;
  }
}

std::vector<meter_info_t> getMeters(const Clap::Library *factory, uint32_t index)
{
  std::vector<meter_info_t> result;
  auto *ext = static_cast<const clap_plugin_aax_meters_t *>(
      getAAXExtension(factory, index, CLAP_PLUGIN_AAX_METERS));
  if (!ext || !ext->meters) return result;
  for (uint32_t i = 0; i < ext->count; ++i)
  {
    const auto &m = ext->meters[i];
    const bool reduction = m.meter_type == CLAP_AAX_METER_GAIN_REDUCTION ||
                           m.meter_type == CLAP_AAX_METER_EXPANDER_GAIN_REDUCTION;
    // Gain reduction hangs from the top, as the SDK's dynamics examples draw it;
    // the other meters rise from the bottom (the SDK's DemoGain).
    result.push_back(
        {m.param_id, (uint32_t)aaxMeterType(m.meter_type),
         (uint32_t)(reduction ? AAX_eMeterOrientation_TopRight : AAX_eMeterOrientation_Default),
         m.name ? m.name : fmt::format("Meter {}", i + 1)});
  }
  return result;
}

int32_t getSidechainPort(const Clap::Library *factory, uint32_t index, const clap_plugin_t *plugin,
                         const clap_plugin_audio_ports_t *audioports)
{
  if (auto *sc = static_cast<const clap_plugin_aax_sidechain_t *>(
          getAAXExtension(factory, index, CLAP_PLUGIN_AAX_SIDECHAIN)))
  {
    return (int32_t)sc->input_port_index;
  }
  // A plugin that describes itself for AAX describes its side-chain, too.
  if (factory->get_aax_info(index)) return -1;

  // Otherwise the first input port that is not the main one, the main one being
  // the port flagged CLAP_AUDIO_PORT_IS_MAIN or, when none is, the first port.
  if (!plugin || !audioports) return -1;
  const uint32_t count = audioports->count(plugin, true);
  uint32_t mainPort = 0;
  for (uint32_t i = 0; i < count; ++i)
  {
    clap_audio_port_info_t info;
    if (audioports->get(plugin, i, true, &info) && (info.flags & CLAP_AUDIO_PORT_IS_MAIN))
    {
      mainPort = i;
      break;
    }
  }
  for (uint32_t i = 0; i < count; ++i)
  {
    if (i != mainPort) return (int32_t)i;
  }
  return -1;
}

// this function retrieves a list of available bus configurations that a plugin supports
// when the
plugin_bus_info_t getAvailableBusConfigs(Clap::Library *factory, uint32_t index)
{
  plugin_bus_info_t result;
  const auto pdesc = factory->plugins[index];

  // add an EffectDescription for each plugin available via factory
  const clap_plugin_info_as_aax_t *plug_aax_info = nullptr;
  if (factory->_pluginFactoryAAXInfo)
  {
    plug_aax_info = factory->_pluginFactoryAAXInfo->get_aax_info(factory->_pluginFactoryAAXInfo, index);
  }
  // -------------------------------------------------------------------------

  using configrequests_t = std::vector<clap_audio_port_configuration_request>;

  if (plug_aax_info)
  {
    auto *audiosuite = static_cast<const clap_plugin_aax_audiosuite_t *>(
        getAAXExtension(factory, index, CLAP_PLUGIN_AAX_AUDIOSUITE));
    uint32_t N = plug_aax_info->get_num_stem_configs();
    LOGINFO("retrieving {} configs from plugin '{}'", N, pdesc->id);
    for (uint32_t i = 0; i < N; ++i)
    {
      auto *steminfo = plug_aax_info->get_stem_config(i);
      result.stemformats.push_back(
          {steminfo->name, steminfo->format_in, steminfo->format_out, steminfo->plugin_id,
           (audiosuite && audiosuite->get_plugin_id) ? audiosuite->get_plugin_id(i) : 0});
    }
    if (plug_aax_info->midi_in_name)
    {
      result.has_midi_in = true;
      result.midi_in_name = plug_aax_info->midi_in_name;
    }
    if (plug_aax_info->midi_out_name)
    {
      result.has_midi_out = true;
      result.midi_out_name = plug_aax_info->midi_out_name;
    }
    result.has_sidechain = getSidechainPort(factory, index, nullptr, nullptr) >= 0;
    result.aux_outputs = getAuxOutputs(factory, index);
    result.meters = getMeters(factory, index);
    result.audiosuite = audiosuite != nullptr;
    return result;
  }

  // the local microhost
  // why here? because we have factory and the clap-id
  static const clap_host_params_t micro_params = {
      [](const clap_host_t *host, clap_param_rescan_flags flags) -> void {},
      [](const clap_host_t *host, clap_id param_id, clap_param_clear_flags flags) -> void {},
      [](const clap_host_t *host) -> void {}};
  static const clap_host_audio_ports_t micro_audio_ports = {
      [](const clap_host_t *host, uint32_t flag) -> bool { return false; },
      [](const clap_host_t *host, uint32_t flags) -> void {}};
  static const clap_wrapper_host_information_t micro_wrapper_info = {
      [](const clap_host_t *host) -> const char * { return CLAP_WRAPPER_HOST_FLAVOR_AAX; },
      [](const clap_host_t *host) -> const char * { return nullptr; }};
  clap_host_t microhost = {
      CLAP_VERSION,
      nullptr,
      "aax_scanner",
      "clap_wrapper",
      "",
      "1.0",
      [](const struct clap_host *host, const char *extension_id) -> const void *
      {
        if (extension_id == nullptr) return nullptr;
        LOGDETAIL("plugin requests microhost extension {}", extension_id);
        if (!strcmp(CLAP_EXT_PARAMS, extension_id)) return &micro_params;
        if (!strcmp(CLAP_EXT_AUDIO_PORTS, extension_id)) return &micro_audio_ports;
        if (!strcmp(CLAP_WRAPPER_HOST_INFORMATION, extension_id)) return &micro_wrapper_info;
        return nullptr;
      },
      [](const struct clap_host *host) -> void {},  // request_restart
      [](const struct clap_host *host) -> void {},  // request_process
      [](const struct clap_host *host) -> void {},  // request_callback
  };

  try
  {
    // create a temporary plugin instance ------------------
    auto *tmpplug =
        factory->_pluginFactory->create_plugin(factory->_pluginFactory, &microhost, pdesc->id);
    try
    {
      tmpplug->init(tmpplug);
      auto ext_aud = (clap_plugin_audio_ports *)(tmpplug->get_extension(tmpplug, CLAP_EXT_AUDIO_PORTS));
      auto ext_cap = (clap_plugin_configurable_audio_ports_t *)(tmpplug->get_extension(
          tmpplug, CLAP_EXT_CONFIGURABLE_AUDIO_PORTS));
      auto ext_notes =
          (const clap_plugin_note_ports_t *)(tmpplug->get_extension(tmpplug, CLAP_EXT_NOTE_PORTS));

      // build a bus setting ------------------
      configrequests_t requests;
      // bool standardconfig_is_mono_or_stereo = true;

      if (ext_aud)
      {
        if (ext_cap)
        {
          // Only the main ports take a stem format, as in EffectInit(): AAX has
          // no stem for the other ports, which keep the layout they declare.
          // Asking every port for the stem made a plugin with a stereo
          // side-chain port refuse the mono stems. The main port is the one
          // flagged CLAP_AUDIO_PORT_IS_MAIN, or the first.
          auto mainPort = [&](bool isInput) -> int32_t
          {
            const uint32_t count = ext_aud->count(tmpplug, isInput);
            for (uint32_t i = 0; i < count; ++i)
            {
              clap_audio_port_info_t info;
              if (ext_aud->get(tmpplug, i, isInput, &info) && (info.flags & CLAP_AUDIO_PORT_IS_MAIN))
                return (int32_t)i;
            }
            return count > 0 ? 0 : -1;
          };
          const int32_t mainIn = mainPort(true);
          const int32_t mainOut = mainPort(false);
          if (mainIn >= 0)
            requests.emplace_back(clap_audio_port_configuration_request{true, (uint32_t)mainIn, 0,
                                                                        CLAP_PORT_MONO, nullptr});
          if (mainOut >= 0)
            requests.emplace_back(clap_audio_port_configuration_request{false, (uint32_t)mainOut, 0,
                                                                        CLAP_PORT_MONO, nullptr});

          // the config array is set, now go through the stem formats and check
          // if their CLAP equivalents are valid.
          result.stemformats.clear();
          for (const auto &i : aaxchannelmaps)
          {
            // input and output have the same format
            for (auto &c : requests)
            {
              // c.port_index and c.is_input is already set, now apply channel count and (optionally) surround channel map
              c.channel_count = AAX_STEM_FORMAT_CHANNEL_COUNT(i.aaxStemformat);
              switch (AAX_STEM_FORMAT_CHANNEL_COUNT(i.aaxStemformat))
              {
                case 1:
                  c.port_type = CLAP_PORT_MONO;
                  c.port_details = nullptr;
                  break;
                case 2:
                  c.port_type = CLAP_PORT_STEREO;
                  c.port_details = nullptr;
                  break;
                default:
                  // assert(c.channel_count == i.mapsize);
                  c.port_type = CLAP_PORT_SURROUND;
                  c.port_details = i.clapmap;
                  break;
              }
            }
            // now check if the plugin accepts this
            if (!requests.empty() &&
                ext_cap->can_apply_configuration(tmpplug, requests.data(), (uint32_t)requests.size()))
            {
              std::string configname = fmt::format("{}/{}", i.aaxStemformat, i.aaxStemformat);

              // if yes, push it to the list of working configurations
              result.stemformats.push_back({configname, i.aaxStemformat, i.aaxStemformat});
            }
          }
        }
        else
        {
          // if not, we fall back to mono/stereo checks
          clap_audio_port_info_t p;
          uint32_t numinputs = ext_aud->count(tmpplug, true);
          uint32_t numoutputs = ext_aud->count(tmpplug, false);
          std::string f;
          uint32_t informat = 0, outformat = 0;
          if (numinputs > 0)
          {
            ext_aud->get(tmpplug, 0, false, &p);
            switch (p.channel_count)
            {
              case 1:
                informat = AAX_eStemFormat_Mono;
                f = "Mono/";
                break;
              case 2:
                informat = AAX_eStemFormat_Stereo;
                f = "Stereo/";
                break;
              default:
                break;
            }
          }
          if (numoutputs > 0)
          {
            ext_aud->get(tmpplug, 0, false, &p);
            switch (p.channel_count)
            {
              case 1:
                outformat = AAX_eStemFormat_Mono;
                f.append("Mono");
                break;
              case 2:
                outformat = AAX_eStemFormat_Stereo;
                f.append("Stereo");
                break;
              default:
                break;
            }
          }
          // Only record a stem format when the plugin actually has audio ports.
          // A note-only plugin (0 in / 0 out) must leave stemformats empty so the
          // placeholder-stem path below can give it a Mono/Stereo passthrough
          // component; otherwise it would describe a bogus 0-channel component.
          if (numinputs > 0 || numoutputs > 0)
          {
            result.stemformats.push_back({f, informat, outformat});
          }
        }
      }
      else
      {
        LOGINFO("no audio ports extension found");
      }

      result.has_sidechain = getSidechainPort(factory, index, tmpplug, ext_aud) >= 0;
      result.aux_outputs = getAuxOutputs(factory, index);
      result.meters = getMeters(factory, index);
      result.audiosuite = getAAXExtension(factory, index, CLAP_PLUGIN_AAX_AUDIOSUITE) != nullptr;

      // probe MIDI note port support
      if (ext_notes)
      {
        uint32_t n_in = ext_notes->count(tmpplug, true);
        for (uint32_t i = 0; i < n_in; ++i)
        {
          clap_note_port_info_t ninfo;
          if (ext_notes->get(tmpplug, i, true, &ninfo))
          {
            if (ninfo.supported_dialects & CLAP_NOTE_DIALECT_MIDI)
            {
              result.has_midi_in = true;
              result.midi_in_name = ninfo.name;
              break;
            }
          }
        }
        uint32_t n_out = ext_notes->count(tmpplug, false);
        for (uint32_t i = 0; i < n_out; ++i)
        {
          clap_note_port_info_t ninfo;
          if (ext_notes->get(tmpplug, i, false, &ninfo))
          {
            if (ninfo.supported_dialects & CLAP_NOTE_DIALECT_MIDI)
            {
              result.has_midi_out = true;
              result.midi_out_name = ninfo.name;
              break;
            }
          }
        }
      }

      // Pure-MIDI plugin (no audio ports) with MIDI: Pro Tools MIDI-effect
      // plugins are audio components that pass audio through (see the AAX SDK's
      // DemoMIDI_Transpose). Offer placeholder Mono and Stereo stems so the
      // effect can be inserted on mono/stereo Instrument tracks; the wrapper
      // passes the AAX audio through untouched at process time (the CLAP itself
      // sees no audio ports).
      if (result.stemformats.empty() && (result.has_midi_in || result.has_midi_out))
      {
        result.stemformats.push_back({"Mono", AAX_eStemFormat_Mono, AAX_eStemFormat_Mono});
        result.stemformats.push_back({"Stereo", AAX_eStemFormat_Stereo, AAX_eStemFormat_Stereo});
      }

#if (CLAP_WRAPPER_LOGLEVEL == 2)
      // logging out some details
      LOGDETAIL(fmt::format("the following configurations have been determined for plugin {}:",
                            tmpplug->desc->name));
      LOGDETAIL("--------------");
      for (auto &c : result.stemformats)
      {
        LOGDETAIL(fmt::format("  #{} Channels: {}/{}", c.name,
                              AAX_STEM_FORMAT_CHANNEL_COUNT(c.format_in),
                              AAX_STEM_FORMAT_CHANNEL_COUNT(c.format_out)));
      }
#endif
    }
    catch (std::exception &e)
    {
      LOGINFO("exception thrown during scan of plugin: {}", e.what());
    }
    catch (...)
    {
      LOGINFO("something got totally wrong");
    }
    tmpplug->destroy(tmpplug);
  }
  catch (std::exception &e)
  {
    LOGINFO("exception thrown: {}", e.what());
  }
  return result;
}
}  // namespace CLAPAAX