#pragma once

// [Freqlab Nova] Plugin extensions Freqlab Nova plugins answer through
// clap_plugin.get_extension, for what the VST3, AU and AAX formats ask of a plugin and CLAP
// cannot carry. Every one is optional: without it the wrappers behave as upstream
// clap-wrapper does. The Rust side lives in crates/nova_clap_adapter.

#include <stdbool.h>
#include <stdint.h>

#include <clap/id.h>
#include <clap/private/macros.h>
#include <clap/string-sizes.h>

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

  // The order hosts that store automation by a parameter's position list parameters in (AU
  // in Logic and GarageBand): the order each was first released, with the IDs of parameters
  // the plugin no longer has, for which the host keeps a placeholder. Parameters the order
  // doesn't name come after it, by ID.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_PARAM_RELEASE_ORDER[] =
      "com.freqlab.nova.param-release-order/1";

  typedef struct nova_plugin_param_release_order
  {
    // Writes up to `capacity` IDs into `ids` and returns how many the order has; a caller
    // with too little room asks again with more. [main-thread]
    uint32_t(CLAP_ABI *get)(const struct clap_plugin *plugin, clap_id *ids, uint32_t capacity);
  } nova_plugin_param_release_order_t;

  // A parameter's AU unit and the curve hosts draw its control with, as Nova's own AU
  // backend reports them.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_AU_PARAM_UNIT[] = "com.freqlab.nova.au-param-unit/1";

  typedef struct nova_plugin_au_param_unit
  {
    // Writes the AudioUnitParameterUnit into `unit`, the kAudioUnitParameterFlag_Display*
    // bits into `display_flags`, and for kAudioUnitParameterUnit_CustomUnit the unit's text
    // into `unit_name` (NUL-terminated UTF-8 of at most `unit_name_capacity` bytes; empty for
    // any other unit). Returns false for an unknown parameter. [main-thread]
    bool(CLAP_ABI *get)(const struct clap_plugin *plugin, clap_id param_id, uint32_t *unit,
                        uint32_t *display_flags, char *unit_name, uint32_t unit_name_capacity);
  } nova_plugin_au_param_unit_t;

  // MIDI controllers the plugin maps to its own parameters (VST3 IMidiMapping, AU
  // kAudioUnitProperty_AllParameterMIDIMappings).
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_MIDI_MAPPING[] = "com.freqlab.nova.midi-mapping/1";

  // Controller kinds.
  enum
  {
    NOVA_MIDI_CONTROLLER_CC = 0,  // control change `number` (0..127)
    NOVA_MIDI_CONTROLLER_CHANNEL_PRESSURE = 1,
    NOVA_MIDI_CONTROLLER_PITCH_BEND = 2,
    NOVA_MIDI_CONTROLLER_PROGRAM_CHANGE = 3,
    NOVA_MIDI_CONTROLLER_POLY_PRESSURE = 4,
  };

  typedef struct nova_midi_mapping
  {
    int16_t channel;  // 0..15, or -1 for every channel
    uint16_t kind;    // NOVA_MIDI_CONTROLLER_*
    uint16_t number;  // the CC number; 0 for the other kinds
    clap_id param_id;
  } nova_midi_mapping_t;

  typedef struct nova_plugin_midi_mapping
  {
    // Writes the parameter the controller on `channel` (0..15) of note port `port` moves into
    // `param_id`. Returns false when it moves none. [main-thread]
    bool(CLAP_ABI *get)(const struct clap_plugin *plugin, uint16_t port, uint8_t channel, uint16_t kind,
                        uint16_t number, clap_id *param_id);
    // Writes up to `capacity` mappings of the first note port into `mappings` and returns how
    // many there are. [main-thread]
    uint32_t(CLAP_ABI *list)(const struct clap_plugin *plugin, nova_midi_mapping_t *mappings,
                             uint32_t capacity);
  } nova_plugin_midi_mapping_t;

  // The plugin's MIDI learn. A learn that changes the mapping is announced through
  // NOVA_HOST_MIDI_MAPPING.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_MIDI_LEARN[] = "com.freqlab.nova.midi-learn/1";

  typedef struct nova_plugin_midi_learn
  {
    // The user moved a controller (VST3 IMidiLearn). True when the plugin took it.
    // [main-thread]
    bool(CLAP_ABI *live_controller)(const struct clap_plugin *plugin, uint16_t port, uint8_t channel,
                                    uint16_t kind, uint16_t number);
    // The host adds (`assign` true) or removes a mapping (AU Add/RemoveParameterMIDIMapping).
    // False when the plugin refuses. [main-thread]
    bool(CLAP_ABI *set)(const struct clap_plugin *plugin, const nova_midi_mapping_t *mapping,
                        bool assign);
    // The next controller moves `param_id`; CLAP_INVALID_ID stops waiting (AU
    // HotMapParameterMIDIMapping). False when the plugin refuses. [main-thread]
    bool(CLAP_ABI *learn)(const struct clap_plugin *plugin, clap_id param_id);
    // Writes the parameter waiting for a controller into `param_id`; false when none is.
    // [main-thread]
    bool(CLAP_ABI *learning)(const struct clap_plugin *plugin, clap_id *param_id);
  } nova_plugin_midi_learn_t;

  // Host side: the plugin's MIDI mapping changed, and a host that read it reads it again
  // (VST3 kMidiCCAssignmentChanged, AU's AllParameterMIDIMappings listeners).
  static const CLAP_CONSTEXPR char NOVA_HOST_MIDI_MAPPING[] = "com.freqlab.nova.host-midi-mapping/1";

  typedef struct nova_host_midi_mapping
  {
    // [main-thread]
    void(CLAP_ABI *changed)(const struct clap_host *host);
  } nova_host_midi_mapping_t;

  // An instrument's articulation key switches (VST3 IKeyswitchController).
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_KEYSWITCHES[] = "com.freqlab.nova.keyswitches/1";

  typedef struct nova_keyswitch
  {
    char name[CLAP_NAME_SIZE];  // "Staccato"
    char short_name[16];        // at most 8 characters
    uint8_t key_min;            // the lowest key that selects it
    uint8_t key_max;            // the highest
  } nova_keyswitch_t;

  typedef struct nova_plugin_keyswitches
  {
    // [main-thread]
    uint32_t(CLAP_ABI *count)(const struct clap_plugin *plugin);
    // [main-thread]
    bool(CLAP_ABI *get)(const struct clap_plugin *plugin, uint32_t index, nova_keyswitch_t *keyswitch);
  } nova_plugin_keyswitches_t;

  // The plugin's key names as a MIDNAM file (AU kMusicDeviceProperty_MIDIXMLNames).
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_MIDNAM[] = "com.freqlab.nova.midnam/1";

  typedef struct nova_plugin_midnam
  {
    // Writes the file (if it isn't there yet) and its path into `path`, NUL-terminated UTF-8
    // of at most `path_capacity` bytes. False when it wasn't written. [main-thread]
    bool(CLAP_ABI *write)(const struct clap_plugin *plugin, char *path, uint32_t path_capacity);
  } nova_plugin_midnam_t;

  // The plugin's own user presets, which AU hosts list as .aupreset files that name the
  // preset's file (the key "nova-preset") rather than hold its state.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_USER_PRESET_FILE[] =
      "com.freqlab.nova.user-preset-file/1";

  typedef struct nova_plugin_user_preset_file
  {
    // Loads the user preset whose file is called `file_name` (a bare name, not a path).
    // False when the plugin has no such preset or refused it. [main-thread]
    bool(CLAP_ABI *load)(const struct clap_plugin *plugin, const char *file_name);
  } nova_plugin_user_preset_file_t;

  // The audio device's workgroup, for a plugin with render threads of its own to join
  // (AU kAudioUnitProperty_RenderContextObserver; macOS).
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_AUDIO_WORKGROUP[] = "com.freqlab.nova.audio-workgroup/1";

  typedef struct nova_plugin_audio_workgroup
  {
    // The workgroup from now on: an os_workgroup_t, or null for none. The plugin retains what
    // it keeps. [audio-thread]
    void(CLAP_ABI *changed)(const struct clap_plugin *plugin, void *workgroup);
  } nova_plugin_audio_workgroup_t;

  // What a VST3 host says of the transport and CLAP's transport has no field for. The wrapper
  // passes it before each process call; it describes that block.
  static const CLAP_CONSTEXPR char NOVA_PLUGIN_TRANSPORT_CONTEXT[] =
      "com.freqlab.nova.transport-context/1";

  // Which fields of nova_transport_context_t are filled.
  enum
  {
    NOVA_TRANSPORT_HAS_SYSTEM_TIME = 1 << 0,
    NOVA_TRANSPORT_HAS_TIMECODE = 1 << 1,
    NOVA_TRANSPORT_HAS_CHORD = 1 << 2,
    NOVA_TRANSPORT_HAS_SCALE = 1 << 3,
    NOVA_TRANSPORT_HAS_CLOCK = 1 << 4,
    NOVA_TIMECODE_PULL_DOWN = 1 << 5,   // 0.1 % slower (29.97 for 30)
    NOVA_TIMECODE_DROP_FRAME = 1 << 6,  // drop-frame counting
  };

  typedef struct nova_transport_context
  {
    uint64_t system_time_ns;          // the host's system time at the block's start
    uint32_t flags;                   // NOVA_TRANSPORT_HAS_* and NOVA_TIMECODE_*
    uint32_t frames_per_second;       // the project's frame rate, whole frames
    int32_t smpte_offset_subframes;   // the song start on the SMPTE clock, 80 per frame
    uint32_t samples_to_next_clock;   // to the next MIDI clock (24 per quarter note)
    uint16_t chord_mask;              // the chord's notes, bit n n semitones above the root
    uint16_t scale_mask;              // the scale's notes from its root, as chord_mask
    uint8_t chord_root;               // pitch class 0 (C) .. 11
    int8_t chord_bass;                // the bass note's pitch class, -1 for the root
    uint8_t scale_root;               // pitch class 0 .. 11
    uint8_t reserved;                 // zero
  } nova_transport_context_t;

  typedef struct nova_plugin_transport_context
  {
    // [audio-thread]
    void(CLAP_ABI *set)(const struct clap_plugin *plugin, const nova_transport_context_t *context);
  } nova_plugin_transport_context_t;

#ifdef __cplusplus
}
#endif
