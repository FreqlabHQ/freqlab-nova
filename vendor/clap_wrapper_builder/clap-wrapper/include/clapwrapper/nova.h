#pragma once

// [Freqlab Nova] Plugin extensions Freqlab Nova plugins answer through
// clap_plugin.get_extension, for what the VST3 and AAX formats ask of a plugin and CLAP
// cannot carry. Every one is optional: without it the wrappers behave as upstream
// clap-wrapper does. The Rust side lives in crates/nova_clap_adapter.

#include <stdbool.h>
#include <stdint.h>

#include <clap/id.h>
#include <clap/private/macros.h>

#ifndef CLAP_ABI
#define CLAP_ABI
#endif

#ifdef __cplusplus
extern "C"
{
#endif

  // Shorter names for a parameter, for hosts with little room: VST3 ParameterInfo.shortTitle
  // and AAX's names of a given length.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_PARAM_SHORT_NAMES[] =
      "com.freqlab.nova.param-short-names/1";

  typedef struct nova_plugin_param_short_names
  {
    // Writes the longest of the parameter's names (its CLAP name included) that is at
    // most `max_chars` characters (Unicode scalar values) into `name`, NUL-terminated
    // UTF-8 of at most `name_capacity` bytes. Returns false, writing nothing, when the
    // parameter is unknown or none of its names fits: the wrapper then shortens the name
    // itself. [main-thread]
    bool(CLAP_ABI *get)(const struct clap_plugin *plugin, clap_id param_id, uint32_t max_chars,
                        char *name, uint32_t name_capacity);
  } nova_plugin_param_short_names_t;

  // Parameters with a meaning a host can act on (VST3 IParameterFunctionName): a host may
  // map them to its own controls, or draw the gain-reduction meter itself.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_PARAM_ROLES[] = "com.freqlab.nova.param-roles/1";

  // Roles. A plugin answers only the ones it declares.
  static const CLAP_CONSTEXPR char NOVA_PARAM_ROLE_DRY_WET[] = "dry-wet";  // 0 dry .. 1 wet
  static const CLAP_CONSTEXPR char NOVA_PARAM_ROLE_GAIN_REDUCTION[] = "gain-reduction";
  static const CLAP_CONSTEXPR char NOVA_PARAM_ROLE_LOW_LATENCY[] = "low-latency";  // 0 off, 1 on
  static const CLAP_CONSTEXPR char NOVA_PARAM_ROLE_RANDOMIZE[] = "randomize";

  typedef struct nova_plugin_param_roles
  {
    // Writes the id of the parameter with `role` into `param_id`. Returns false when no
    // parameter has that role. [main-thread]
    bool(CLAP_ABI *find)(const struct clap_plugin *plugin, const char *role, clap_id *param_id);
  } nova_plugin_param_roles_t;

  // Whether an audio port starts switched on in hosts that keep a per-bus switch (VST3's
  // BusInfo::kDefaultActive). CLAP ports are always active, so a host that has no switch
  // ignores this.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE[] =
      "com.freqlab.nova.audio-ports-default-active/1";

  typedef struct nova_plugin_audio_ports_default_active
  {
    // False when the port at `index` should start inactive; true for any port the plugin
    // does not describe. [main-thread]
    bool(CLAP_ABI *is_default_active)(const struct clap_plugin *plugin, bool is_input, uint32_t index);
  } nova_plugin_audio_ports_default_active_t;

  // Parameter attributes CLAP has no flag for. The wrappers map what their format has: AU
  // kAudioUnitParameterFlag_IsGlobalMeta for META, AAX SetOrientation for INVERTED.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_PARAM_INFO[] = "com.freqlab.nova.param-info/1";

  enum
  {
    NOVA_PARAM_INFO_META = 1 << 0,                // changing it changes other parameters
    NOVA_PARAM_INFO_INVERTED = 1 << 1,            // drawn from maximum to minimum
    NOVA_PARAM_INFO_HIDE_IN_GENERIC_UI = 1 << 2,  // left out of generic editors
    NOVA_PARAM_INFO_REVERSED = 1 << 3,            // the host value already runs max to min
  };

  typedef struct nova_plugin_param_info
  {
    // Writes the parameter's NOVA_PARAM_INFO_* flags into `flags`. Returns false for an
    // unknown parameter. [main-thread]
    bool(CLAP_ABI *get_flags)(const struct clap_plugin *plugin, clap_id param_id, uint32_t *flags);
  } nova_plugin_param_info_t;

  // The plugin's response curves, for hosts that draw them (AAX GetCurveData).
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_RESPONSE_CURVE[] = "com.freqlab.nova.response-curve/1";

  typedef struct nova_plugin_response_curve
  {
    // kind: 0 EQ (dB over Hz), 1 dynamics (out dB over in dB), 2 gain reduction (dB over in dB).
    // Fills y[i] for x[i]; false when the plugin has no such curve. [main-thread]
    bool(CLAP_ABI *evaluate)(const struct clap_plugin *plugin, uint32_t kind, const float *x, float *y,
                             uint32_t count);
  } nova_plugin_response_curve_t;

  // VST3 IRemapParamID: a host loading a session of a plugin this one replaces asks which
  // parameter takes over an old parameter ID.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_VST3_PARAM_REMAP[] =
      "com.freqlab.nova.vst3-param-remap/1";

  typedef struct nova_plugin_vst3_param_remap
  {
    // Writes the id of the parameter that takes over VST3 parameter `old_id` of the plugin
    // whose 16-byte VST3 class ID is `class_id` into `new_id`. Returns false when none does.
    // [main-thread]
    bool(CLAP_ABI *remap)(const struct clap_plugin *plugin, const uint8_t *class_id, uint32_t old_id,
                          clap_id *new_id);
  } nova_plugin_vst3_param_remap_t;

  // The host's automation mode for this instance (VST3 IAutomationState), which CLAP has no
  // way to say: a plugin may show it, or stop sending edits the host would not record.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_AUTOMATION_STATE[] =
      "com.freqlab.nova.automation-state/1";

  // State flags; none set means automation is off. The values match VST3's kReadState and
  // kWriteState.
  enum
  {
    NOVA_AUTOMATION_READ = 1 << 0,   // the host plays automation back
    NOVA_AUTOMATION_WRITE = 1 << 1,  // the host records parameter edits as automation
  };

  typedef struct nova_plugin_automation_state
  {
    // The host's automation mode changed to `state`, a combination of NOVA_AUTOMATION_*.
    // [main-thread]
    void(CLAP_ABI *set)(const struct clap_plugin *plugin, uint32_t state);
  } nova_plugin_automation_state_t;

  // The parameter whose control is at a point of the editor (VST3 IParameterFinder). A host
  // asks it to map a control surface or a learn function to the control under the mouse.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_PARAM_AT_POINT[] = "com.freqlab.nova.param-at-point/1";

  typedef struct nova_plugin_param_at_point
  {
    // `x` and `y` are relative to the editor's top-left corner, in the units of clap.gui sizes
    // (points on macOS, physical pixels on Windows). Writes the id of the parameter whose
    // control is there into `param_id`; false when there is none or no editor is open.
    // [main-thread]
    bool(CLAP_ABI *get)(const struct clap_plugin *plugin, int32_t x, int32_t y, clap_id *param_id);
  } nova_plugin_param_at_point_t;

  // Host side: clicks on a parameter's control that the host may take for itself. Pro Tools
  // opens a parameter's automation menu on Command+Option+Control-click (Ctrl+Alt+Start on
  // Windows) and shows its automation lane on Command+Control-click; AAX has the plugin pass
  // such clicks on (AAX_IViewContainer::HandleParameterMouseDown). Offered only by wrappers
  // whose format has this.
  static const CLAP_CONSTEXPR char NOVA_HOST_PARAM_CONTROL_CLICK[] =
      "com.freqlab.nova.host-param-control-click/1";

  enum
  {
    NOVA_CONTROL_CLICK_SECONDARY = 1 << 0,  // the secondary (right) mouse button
  };

  typedef struct nova_host_param_control_click
  {
    // The mouse went down on the control of `param_id` with the modifiers the host reserves
    // (the host reads the modifier keys itself). Returns true when the host handled the click:
    // the plugin then ignores it, and its drag and release. [main-thread]
    bool(CLAP_ABI *mouse_down)(const struct clap_host *host, clap_id param_id, uint32_t flags);
  } nova_host_param_control_click_t;

#ifdef __cplusplus
}
#endif
