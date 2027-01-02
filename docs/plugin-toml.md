# plugin.toml reference

`src-plugin/plugin.toml` describes your plugin: its identity, formats, parameters, editor
signals, buses, MIDI and editor window. The build generates Rust and TypeScript code from
it, along with the metadata each plugin format needs.

To see how Nova reads your file:

```sh
nova inspect      # resolved IDs, ranges, defaults and layouts (--json for tools)
nova check        # also regenerates the code and typechecks the editor
```

Unknown keys are errors. Every rule on this page is checked when the file is read, and
the error names the field. Text that hosts show (names, units, labels, choices, URLs)
can't contain control characters such as newlines or tabs.

## Top level

| Key | Required | Meaning |
| --- | --- | --- |
| `schema` | yes | Always `1` |

The sections are `[plugin]`, `[ids]`, `[state]`, `[ui]`, `[audio]`, `[midi]`, `[build]`,
`[presets]` and `[resources]`, plus the arrays `[[param]]`, `[[group]]`, `[[signal]]`, `[[bus]]`,
`[[keyswitch]]`, `[[midi_map]]`, `[[note_name]]` and `[[remote_page]]`. A crate that
builds several plugins uses a [`[bundle]`](#several-plugins-in-one-crate-bundle) file
instead.

## `[plugin]`

| Key | Default | Meaning |
| --- | --- | --- |
| `id` | required | Reverse-DNS ID, such as `com.you.delay`. Used as the CLAP ID and the macOS bundle ID. Don't change it after release |
| `name` | required | Shown in hosts and used as the bundle file name, so it must be a valid file name everywhere (see below) |
| `vendor` | required | Shown in hosts. Also names the user preset folder |
| `kind` | required | `"effect"`, `"instrument"` or `"note-effect"` (MIDI in and out, no audio) |
| `formats` | `["clap", "vst3", "au", "lv2"]` | Any of `clap`, `vst3`, `au`, `lv2` and `aax`. AAX needs the AAX SDK |
| `description` | the name | |
| `url` | none | Your homepage |
| `manual_url`, `support_url` | `url` | |
| `copyright` | `"Copyright <vendor>"` | |
| `clap_features` | from `kind` | Extra CLAP features, such as `"delay"` or `"reverb"`, added to the ones `kind` implies |
| `vst3_subcategories` | `"Fx"` or `"Instrument\|Synth"` | The VST3 category string |
| `aax_categories` | `["effect"]` or `["software-generator"]` | Any of `eq`, `dynamics`, `pitch-shift`, `reverb`, `delay`, `modulation`, `harmonic`, `noise-reduction`, `dither`, `sound-field`, `hardware-generator`, `software-generator`, `wrapped-plugin`, `effect` and `midi-effect` |
| `aax_audiosuite` | `true` | Also register for AudioSuite, Pro Tools' offline processing. Extra output buses are silent there |
| `aax_page_table` | none | An AAX page table XML file next to plugin.toml, copied into the bundle's resources |
| `aax_always_process` | `true` for effects in the `reverb` or `delay` category or with that CLAP feature, else `false` | Keep Pro Tools processing the plugin's track while its input is silent, so tails aren't cut off. It costs CPU for the whole chain |
| `aax_latency` | `0` | The latency in samples the plugin has when created, told to AAX hosts when they scan it. The plugin's own latency reports still apply |
| `vst3_snapshot` | none | A PNG of the editor next to plugin.toml, shown in Cubase's plug-in manager. A file with `@2x` before `.png` is used as the high-resolution version |
| `development_only` | `[]` | Formats to build during development but leave out of release bundles |
| `standalone_audio_input` | `true` for effects | Whether the standalone app opens the audio input (on macOS, this asks for microphone access) |
| `icon` | none | The standalone app's icon: a square PNG next to plugin.toml, at least 256 pixels a side (1024 is best). Nova makes the macOS `.icns`, the Windows program icon and the Linux menu icon from it |
| `ship_standalone` | `false` | Whether `nova bundle` ships each plugin's standalone app with the plugins: signed, and installed by the installer (see [cli.md](cli.md#bundle)) |

The `name` can't contain `/`, `\`, `<`, `>`, `:`, `"`, `|`, `?`, `*` or control
characters, can't start or end with a space or dot, and can't be a Windows device name
such as `CON` or `NUL`.

macOS 26 puts any app icon that isn't a rounded square on a grey tile. Draw it in Apple's
shape, an 824-pixel rounded square centred in the 1024.

The AU type follows `kind`: `aumu` for instruments, `aumi` for note effects and `aufx` for
effects. An effect with `[midi] input = true` becomes `aumf`, since Logic only sends MIDI
to that type.

Logic and GarageBand have two limits the AU format doesn't state, and an AU build warns
when a plugin runs into them:

- They drop the MIDI an instrument sends (`[midi] output = true`). Only a note effect, in a
  MIDI FX slot, passes MIDI on. Ship the MIDI part as a `kind = "note-effect"` plugin.
- An `aumf` goes in the instrument slot, and its main input comes from the side-chain
  menu, which offers mono and stereo only. Give `[audio]` a mono or stereo input.

The plugin's version is its crate's `version` in Cargo.toml, as hosts and installers show
it. `version.workspace = true` takes it from the workspace's `[workspace.package]`, so the
plugins of one workspace can share a version; `repository` inherits the same way.

## `[ids]`

Format-specific IDs. Changing any of them makes hosts see a different plugin and breaks
saved sessions.

| Key | Needed for | Rule |
| --- | --- | --- |
| `au_manufacturer` | always | 4 printable ASCII characters, no `/`, at least one uppercase letter. Apple reserves codes without one, and Nova refuses them |
| `au_subtype` | always | 4 printable ASCII characters, no `/`, unique among your plugins |
| `vst3_component` | always | A UUID. `nova new` generates one |
| `vst3_replaces` | optional | VST3 class IDs of plugins this one replaces, as 32 hex digits or a UUID. Hosts then load this plugin in sessions saved with the old one |
| `aax_manufacturer`, `aax_product` | `aax` | 4 printable ASCII characters each, no `/` |
| `lv2_uri` | optional | The LV2 plugin URI, an absolute URI without a `#`. Without it, one is made from `[plugin] id`: `com.vendor.delay` becomes `https://vendor.com/plugins/delay`, and `nova build` warns. Set it before the first release: hosts save sessions and presets under it |
| `aax_plugin_ids` | `aax` | One ID per AAX stem layout, keyed by layout, such as `{ mono = "SpDM", stereo = "SpDS" }`. For `[audio] configs`, the key is `"in->out"`. A note effect takes any layout, one ID per track width it should load on, and passes the audio through |

If you're moving a released plugin to Nova, keep its AU codes and parameter IDs
(`host_id`) along with `vst3_replaces`.

## `[state]`

| Key | Default | Meaning |
| --- | --- | --- |
| `version` | `1` | The saved-state version. Bump it when saved state changes meaning, and handle older versions in `Dsp::migrate_state` |

Parameters are saved by key. Missing keys get their defaults and unknown keys are ignored,
so adding or removing a parameter doesn't need a bump. Bump the version when a parameter's
meaning, range or unit changes, or when your plugin data changes shape.

## `[ui]`

| Key | Default | Meaning |
| --- | --- | --- |
| `option` | `"r3f-hybrid"` | `"dom"` (React DOM), `"r3f-hybrid"` (DOM with a 3D canvas), `"r3f-full"` (all 3D), `"native"` (your own view, from `Dsp::editor`) or `"none"` (hosts show generic controls) |
| `size` | `[720, 480]` | Default editor size in logical (CSS) pixels. At least 100 × 100 |
| `min_size` | `size` | Smallest size when resizing. At most `size` |
| `max_size` | `[2400, 1600]`, or `size` if larger | Largest size when resizing. At least `size` |
| `resizable` | `true` | |
| `layout` | `"reflow"` | `"reflow"` lets the layout adapt to the window. `"scale"` draws a fixed design at `size` and scales it |
| `keep_aspect_ratio` | `true` for `"scale"`, else `false` | Keep `size`'s width to height ratio while resizing |
| `keyboard` | `"host"` | Where key presses go by default: `"host"`, `"editor"` or `"js"` |
| `allowed_origins` | `[]` | `http(s)://` origins the page may fetch from or navigate to, besides its own bundle |
| `network` | none | Lets the editor reach the network. See below |
| `background` | none | A `"#rrggbb"` colour painted before the page draws, so the editor doesn't flash white. Use your UI's background colour |
| `keep_alive` | `false` | Keep the web editor's page running, hidden, after the host closes it, so it reopens instantly with its state. Costs the page's memory for as long as the plugin is loaded. macOS only |

The user resizes the editor from the host window's frame. `<ResizeHandle />` adds a
corner grip for hosts whose plugin windows have none (it hides itself with `resizable =
false`), and `<ZoomMenu />` offers 75–200 % zoom (`setUserScale`). The templates show
both. The size and the zoom are saved with the project without marking it changed.

`nova new` writes the `option` it was given (`--ui`, `dom` by default). A new project's
`src-gui/index.html` shows a small loading indicator until the editor's first render;
restyle or delete it there.

With `keyboard = "host"`, keys go to the host unless the page claims them (a text field,
for example). `"editor"` keeps every key except Space while the editor has focus. `"js"`
sends every key to the page.

The editor is offline by default. `network = { connect = [...], images = [...] }` opens
it to exactly those origins: `connect` for fetches, WebSockets and navigation, `images`
for images. Each entry is `https://host` or `https://host:port`, with no path or
wildcard. `http://` is allowed only for `localhost` and `127.0.0.1`. If you set this, tell
your users the plugin makes network calls, and keep the DSP and saving working offline.

The AU marks a plugin "sandbox-safe" only when it doesn't reach the network: no
`allowed_origins` or `network` here, and no sockets (`nova_osc`). Apple's `AudioComponent.h`
defines the flag as "can be loaded directly into a sandboxed process". A sandboxed host
whose sandbox has no network access, such as Final Cut Pro, then runs the other plugins
out of process, where they can reach it. A web editor that loads only its own bundle
stays sandbox-safe.

A web editor needs `nova`'s `editor` feature, and a native one `native-editor`. The
templates turn on the right one. Without it, a web `option` falls back to the host's
generic controls and logs a warning. See [modules.md](modules.md).

## `[[param]]`

One table per parameter, in the order hosts list them. Nova adds a `bypass` parameter for
you, so don't declare one.

Logic and GarageBand store AU automation by a parameter's position in the list, not its
ID. So `params.lock` also records the order each parameter was first released in, and AU
builds list them that way: a new parameter comes last wherever you declare it, and one you
remove keeps its place as a hidden placeholder. Commit the lock with each release.

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | required | The permanent key: lowercase letters, digits, `_`, `.` and `-`, starting with a letter, up to 64 characters. The host ID is a hash of it, so renaming it breaks automation and sessions |
| `name` | title-cased `key` | Shown in hosts. `"cutoff_hz"` becomes `"Cutoff Hz"` |
| `kind` | `"float"` | `"float"`, `"int"`, `"bool"` or `"choice"` |
| `range` | required for float and int | `[min, max]` with `min < max`. Whole numbers for int. Optional with `curve` |
| `default` | `min` | Must be inside the range. For a choice, the index. With `snap`, defaults to the first value |
| `unit` | `""` | Shown after the value, such as `"Hz"`, `"dB"` or `"%"` |
| `taper` | `"linear"` | Float only. `"log"` (needs `min > 0`), `"power"` (uses `skew`) or `"symmetric"` (`skew` applied outward from the centre, for pan or ± gain) |
| `skew` | `1.0` | For `"power"` and `"symmetric"`. Above 1 gives more resolution at the low end, or near the centre |
| `center` | none | The value at the middle of the travel. Sets a power taper for you; use it instead of `taper` and `skew` |
| `step` | none | Float values snap to `min + k × step`, such as `0.5` for half-dB steps. Hosts still see a continuous parameter |
| `snap` | `[]` | Float only. The allowed values, ascending and inside the range, including `default`. Values snap to the nearest one. Not with `step`. Up to 128 |
| `curve` | none | Float only. `[position, value]` points the travel maps through, from `[0, min]` to `[1, max]`, both rising. Use it instead of `taper`, `skew` and `center`. 2 to 128 points |
| `host_id` | hash of `key` | Set the host ID yourself (up to `0x7fffffff`), for a plugin moved to Nova from elsewhere. Set it in your first Nova release; IDs never change after that |
| `vst3_old_ids` | none | This parameter's IDs in the plugins listed in `[ids] vst3_replaces`, so VST3 hosts move old automation here. Prefer `host_id` |
| `custom_text` | `false` | Your plugin formats and parses the value text, in `Dsp::format_param` and `Dsp::parse_param`, or `Dsp::param_text` for text that follows other parameters or the plugin data |
| `precision` | `2` | Decimal places in the value text |
| `choices` | `[]` | Choice only, at least two. Generates an enum, such as `nova_generated::choice::FilterMode` |
| `labels` | `{}` | Text for exact values, such as `{ "-60" = "-inf", "0" = "Unity" }` |
| `group` | none | The key of a `[[group]]` |
| `automatable` | `true` | `false` keeps it out of host automation. It's still saved |
| `hidden` | `false` | Hides it from host parameter lists. It's still saved and the editor can still set it |
| `polyphonic` | `false` | Per-voice modulation (CLAP only), received as `EventKind::ParamMod` |
| `readonly` | `false` | An output the DSP writes with `Block::set_output`, such as gain reduction for a host meter. The host can't set or automate it |
| `meter` | none | Read-only float or int params only. Makes it a Pro Tools meter: `"input"`, `"output"`, `"gain-reduction"`, `"expander-gain-reduction"`, `"analysis"` or `"other"`. For gain reduction, `default` means no reduction and must be one end of the range. A gain-reduction meter with `unit = "dB"` is also the gain reduction CLAP hosts show in their mixers. AU hosts show a meter in dB, or without a unit as linear gain |
| `short_name` | none | 1 to 31 characters, for hosts with little room. VST3 uses it if it's 8 characters or fewer; AAX uses the longest name that fits |
| `role` | none | `"dry-wet"`, `"gain-reduction"`, `"low-latency"` or `"randomize"`, so VST3 hosts can find the parameter. One parameter per role |
| `smoothing_ms` | `10` for float, else `0` | Ramp time for `Block::smoothed` and `Block::fill_smoothed` |
| `smoothing` | `"exponential"` | `"exponential"` (a one-pole filter with `smoothing_ms` as its time constant), `"linear"` (reaches the target in exactly `smoothing_ms`) or `"multiplicative"` (like linear but in equal ratios; needs `min > 0`) |
| `inverted` | `false` | Controls show the range reversed, with the maximum at the left or bottom |
| `reversed` | `false` | The host value runs the other way, so automation and generic host sliders are reversed. The plain value, state and editor are not. Not for read-only params |
| `meta` | `false` | Changing it changes other parameters, as a preset selector or macro does. Logic then doesn't record the others as separate edits. Without it, auval fails the plugin ("a Meta Param Flag is NOT set") and Logic won't load it |
| `hide_in_generic_ui` | `false` | Leave it out of generic editors, including `ParamPanel` without `keys`. It's still automatable |
| `choice_keys` | none | One unique, stable key per choice. State then saves the key, so you can reorder or insert choices later. Without it, state saves the index and you can only append |
| `count` | none | Makes an array: `count = 8` creates `key_1` to `key_8`. `{n}` in `name` is replaced by the number (otherwise it's appended). The editor reads them with `useParamArray`. Up to 128 |

In code, a parameter is `param_index::KEY`, with the key uppercased and `.` and `-` turned
into `_`. Two keys that give the same constant are an error, as are two choice params
that give the same enum name (`osc_1` and `osc1`). Read choices with
`block.choice::<choice::FilterMode>(p::FILTER_MODE)`, bools with `block.bool(p::X)` and
ints with `block.int(p::X)`.

```toml
[[param]]
key = "cutoff"
range = [20.0, 20000.0]
default = 2000.0
unit = "Hz"
taper = "log"
group = "filter"

[[param]]
key = "tone"                 # half the travel covers 20 Hz to 1 kHz
curve = [[0.0, 20.0], [0.5, 1000.0], [1.0, 20000.0]]
default = 1000.0
unit = "Hz"
smoothing = "multiplicative"

[[param]]
key = "division"
range = [0.0, 1000.0]
snap = [62.5, 125.0, 250.0, 500.0, 1000.0]
default = 250.0
unit = "ms"

[[param]]
key = "mode"
kind = "choice"
choices = ["Clean", "Warm", "Broken"]

[[param]]
key = "gain_reduction"
range = [0.0, 30.0]
unit = "dB"
readonly = true
meter = "gain-reduction"   # Pro Tools' gain-reduction meter, and CLAP hosts' in dB
```

These are also errors: duplicate keys or hashes, `readonly` with `polyphonic`, an unknown
`group`, `choices` on a non-choice parameter, a taper on a non-float, and a default
outside the range.

## `[[group]]`

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | required | What `param.group` refers to |
| `name` | required | Shown in hosts. Can't contain `/` |
| `parent` | none | Another group's key, to nest groups. Hosts show `"Oscillator/Filter"` |

## `[[signal]]`

Data the editor draws, such as meters, scopes, spectra and held notes. The plugin
computes it from the audio only while the editor is listening.

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | required | The name the editor uses, in `useSignal`, `useSignalFrame` and similar hooks |
| `kind` | required | `"peak"`, `"rms"`, `"waveform"`, `"fft"` or `"notes"` |
| `source` | from the key | `"input"` (before the DSP) or `"output"` (after). Keys starting with `input.` default to input, others to output |
| `bins` | `512` | FFT bins, 8 to 4096 |
| `points` | `256` | Waveform points, 1 to 4096 |

A `"notes"` signal needs a note input. To send values the DSP computes, such as an
envelope stage or LFO phase, use `Block::send_to_editor` or a read-only parameter.

## `[[bus]]`

Audio buses besides the main input and output, such as a sidechain or extra instrument
outputs. Up to 63 in each direction. Note effects can't have them.

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | required | A stable key. The DSP reads buses by index, in declaration order, with `aux_input(bus, channel)` and `aux_output_mut(bus, channel)` |
| `name` | required | Shown in hosts |
| `direction` | required | `"input"` or `"output"`. In AAX, an effect's first input bus is its (mono) sidechain |
| `channels` | `2` | 1 (mono), 2 (stereo), or 3 to 64 discrete channels |
| `layout` | none | A layout name, instead of `channels` |
| `default_active` | `true` | `false` makes VST3 hosts show the bus as off until the user turns it on. CLAP buses always start active |

A plugin can ask a VST3 host to switch a bus on or off, such as its side-chain when the
user picks a side-chain mode: `MainContext::request_aux_bus_active(is_input, bus, active)`
on the main thread. Other formats have no such request (it returns false).

## `[audio]`

The layouts the host may pick for the main bus. Set `layouts` or `configs`, not both.

| Key | Default | Meaning |
| --- | --- | --- |
| `layouts` | `["stereo", "mono"]` | The same layout in and out. The first is the default |
| `configs` | none | Input and output pairs, such as `[{ input = "mono", output = "stereo" }]`. Instruments leave out `input` |
| `bus_configs` | none | Sets of extra buses the host may offer. See below |
| `main_input_name`, `main_output_name` | `"Main In"`, `"Main Out"` | The main buses' names in hosts |

`bus_configs` lists sets such as `[{ name = "Main + Dry", outputs = 1 }, { name = "Main
only", outputs = 0 }]`. Each set uses the first `inputs` input buses and the first
`outputs` output buses, in declaration order. Leave either out to use all of them. The
first set is the default. A bus outside the current set reads as inactive, so
`aux_output_mut` returns `None` for it.

The plugin can pick a set itself: `MainContext::request_bus_config(index)` on the main
thread, `client.requestBusConfig(index)` in a web editor (`useBusConfig` in React, which
also gives the set in use and every set's name), or `EditorContext::request_bus_config` in
a native one (`request_bus_config` in `nova_editor.h`). The host may restart the plugin
first.

Layout names are `mono`, `stereo`, `lcr`, `lcrs`, `quad`, `5.0`, `5.1`, `6.0`, `6.1`,
`7.0`, `7.1`, `5.1.2`, `7.0.2`, `7.1.2`, `5.1.4`, `7.0.4`, `7.1.4`, `7.1.6`, `9.1.6`,
`ambisonic-1` to `ambisonic-7`, and `discrete-1` to `discrete-64` (channels with no
speaker positions). Channels are ordered by CLAP speaker position, with the wide pair of
`9.1.6` last. CLAP has no wide speakers, so CLAP hosts see a `9.1.6` bus as 16 channels
without positions.

Some layouts have the same channel count. A host that names speakers gets the matching
layout; one that gives only a count gets the first one listed. So put a `discrete-N`
after the named layouts with the same count.

In Rust, `DspContext::layout` is the layout the host chose, and
`ChannelLayout::channel_type(n)` names each channel. In the editor, `@freqlab/nova-core`
has `channelLabels(layout)` and `channelNames`.

LV2 ports are fixed, so the LV2 build makes each configuration a plugin of its own in the
one bundle: the first keeps the plain URI, the others add their layout (`…#mono`,
`…#5.1`, or `…#mono-to-stereo` for a config whose input and output differ). Hosts list
them as `Nova Gain (Mono)` and so on. `[lv2] variants` narrows them. Ardour and Qtractor
run a mono plugin on a stereo track as two instances, with the editor on the first, so a
plugin that keeps data besides its parameters should list stereo first.

## `[midi]`

| Key | Default | Meaning |
| --- | --- | --- |
| `input` | `true` for instruments and note effects | Receive notes. An effect with `input = true` gets MIDI too |
| `output` | `true` for note effects | Send notes, with `Block::send_note` |
| `voices` | `0` | The most voices the plugin plays, reported to CLAP hosts for polyphonic modulation. `0` doesn't report it |
| `mpe` | `false` | The plugin plays MPE. Tells hosts to send it. Read it with `NoteExpressions` |
| `learn` | `false` | Let users assign MIDI controllers to any parameter, from the host or with `client.learnMidi(key)` in the editor. Mappings are saved with the session, not in presets |
| `channels` | `1` | How many MIDI channels (1 to 16) a VST3 host may map controllers from. CLAP and AU always get every channel |

Instruments can't turn `input` off, and note effects need both `input` and `output`.

## `[[keyswitch]]`

An articulation the instrument switches to when a key is played, for VST3 expression
maps in Cubase and Nuendo. CLAP hosts show it as the name of each key it takes that no
`[[note_name]]` names. This only describes the keyswitch to the host; your DSP still
handles the notes and switches itself. Needs a note input.

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | required | Not empty |
| `short_name` | the first 8 characters of `name` | 1 to 8 characters |
| `key` | required | 0 to 127 |
| `key_max` | `key` | The last key of a range that selects it |

## `[[midi_map]]`

A default MIDI controller for a parameter. The user can reassign it when `[midi] learn` is
on. A mapped controller doesn't reach the DSP as MIDI. LV2 hosts that bind controllers to
ports (Carla) are told a control change, pitch-bend or channel-pressure mapping.

| Key | Default | Meaning |
| --- | --- | --- |
| `param` | required | A parameter key. Not a read-only one |
| `controller` | required | `"cc0"` to `"cc127"`, `"pitch-bend"`, `"channel-pressure"`, or a MIDI 2.0 registered or assignable controller by bank and index, `"registered-0-5"` or `"assignable-1-20"` (each 0 to 127; at most 128 of these) |
| `channel` | every channel | 0 to 15. A mapping for one channel wins over an all-channel one |

## `[[note_name]]`

Names for keys that hosts show, such as a drum map. Names that follow the plugin's state,
such as pads named after their samples, come from `Dsp::note_names` instead. LV2 hosts
that read MIDNAM documents (Ardour) get them, with the key switches, when plugin.toml has
a `[[note_name]]` or `[[keyswitch]]`.

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | required | 0 to 127 |
| `name` | required | Not empty |
| `channel` | every channel | 0 to 15 |

## `[[remote_page]]`

Pages of up to eight controls, for hardware controllers and DAW macros: CLAP remote
controls (Bitwig, REAPER), the native VST3 build's parameter order (Ableton Live, Push),
Ableton Rack macros and NKS. Pages that follow the plugin's state, one per effect in a
chain say, come from `Dsp::remote_pages`; CLAP hosts get those, and the other uses keep
the pages listed here.

| Key | Default | Meaning |
| --- | --- | --- |
| `key` | the name | A stable key for the page. Set it before you rename a released page |
| `name` | required | The page name |
| `section` | `""` | Groups pages together |
| `params` | required | Up to eight controls. Each is a parameter key, `""` for an empty slot, or `{ param, label, range }` |

`label` names the control where it stands alone, such as on a Rack macro or NKS knob. It
defaults to the parameter's `short_name`, then its name. `range = [from, to]` limits the
part of the range a macro sweeps, in plain values. `from > to` sweeps downwards.

```toml
[[remote_page]]
name = "Tone"
params = ["wave", { param = "cutoff", label = "Filter", range = [200.0, 12000.0] }, "", "level"]
```

A page can't be empty or have more than eight controls, and two pages can't share a key.
Each control must be a known parameter that's automatable and not read-only or hidden,
and can appear once per page. Labels can't be empty, and ranges must be inside the
parameter's.

## `[lv2]`

| Key | Default | Meaning |
| --- | --- | --- |
| `variants` | every configuration | Which `[audio]` configurations besides the first the LV2 build makes plugins of, by layout name (`["mono"]`), or `"<input>-to-<output>"` for a config whose input and output differ. `[]` builds the first only. A variant's URI never changes once released, so keep shipped ones listed |

## `[presets]`

Settings shared by the factory presets.

| Key | Default | Meaning |
| --- | --- | --- |
| `author` | the vendor | The author, for MediaBay, CLAP preset discovery and NKS. A preset's own `author` wins |
| `tags` | `[]` | Tags allowed besides MediaBay's character tags (`Warm`, `Bright`, `Analog` and so on). Can't contain `\|` |

## `[resources]`

Files the plugin ships besides its code. Both keys name a folder next to plugin.toml.

| Key | Default | Meaning |
| --- | --- | --- |
| `bundled` | none | A folder whose contents go into every format the plugin is built as |
| `shared` | none | A folder the installer places once, for every format, in the system's shared data folder |

```toml
[resources]
bundled = "resources"   # src-plugin/resources/
shared = "content"      # src-plugin/content/
```

Bundled files go in each bundle's `Contents/Resources/Bundled`. The CLAP and the
standalone app on Windows and Linux are single files, so their bundled files go in a
`<Name> Resources` folder beside them, which `nova install` and the installers put there
too. Use `bundled` for files that must exist on disk, such as a font or a model that a
library opens by path. Small data is simpler as `include_bytes!`.

Shared content is for large files that shouldn't be copied into each format, such as a
sample library. `nova bundle` puts it in the installer, which places it in
`<vendor>/<name>` under one of these folders:

| Platform | Folder |
| --- | --- |
| macOS | `/Library/Application Support` |
| Windows | `%PROGRAMDATA%` |
| Linux | `~/.local/share`, or with `install.sh --system`, `/usr/share` |

`<name>` is `[plugin] name`, or `[bundle] name` for a bundle. Shared content needs a
`vendor` that is a valid folder name.

The plugin finds both through `nova_generated::RESOURCES`:

```rust
let ir = nova_generated::RESOURCES.bundled("ir/hall.wav");          // Option<PathBuf>
let piano = nova_generated::RESOURCES.shared("pianos/grand/C4.flac");
```

Debug builds also look in the project's own folders. Hot reload and tests find the files
that way, and shared content needs no installing while you develop. Release builds don't
look there, since they carry no paths from the machine that built them.

## `[build]`

| Key | Default | Meaning |
| --- | --- | --- |
| `backends` | `"native"`, but `"wrapper"` for `aax` | Which backend builds each format: `"native"` (Nova's own, no CMake or C++) or `"wrapper"` (clap-wrapper around the CLAP build). The keys are `vst3`, `au`, `standalone`, `aax`, `auv3` and `lv2`. `auv3` and `lv2` are always `"native"`; the native AAX needs the AAX SDK |
| `lv2_bundle` | the name in lower case, runs of other characters as `-` (`nova-gain`) | The LV2 bundle's and binary's file name, without `.lv2`: ASCII letters, digits, `-`, `_` and `.`. Hosts show the plugin's name, not this |
| `windows_runtime` | `"static"` | The C runtime Windows builds link, the same for the Rust code, any C++ and the wrapper formats. `"static"` puts it in the plugin, so users install nothing. `"dll"` uses the Visual C++ runtime DLLs, which users then need installed; choose it only to link a prebuilt library built against them |
| `macos_minimum` | `"12.0"` | The oldest macOS the plugin runs on, 11 or later. Every macOS build is compiled for it, and every bundle's `Info.plist` states it as `LSMinimumSystemVersion`. Without it, `MACOSX_DEPLOYMENT_TARGET` is used if set. Current Xcode refuses anything below 12.0 for the wrapper formats |
| `macos_info_plist` | none | A plist file next to plugin.toml whose keys are added to every macOS bundle's `Info.plist` (the plugins and the standalone app, not the AUv3), replacing any of the same name. Use it for a build number (`CFBundleVersion`), the usage texts of the permissions an app asks for (`NSCameraUsageDescription`, `NSBluetoothAlwaysUsageDescription`, `NSLocalNetworkUsageDescription` and so on), or the microphone text Nova writes. Keys Nova sets from plugin.toml, such as `CFBundleIdentifier`, are refused |
| `macos_entitlements` | `[]` | Entitlements the standalone app's Developer ID signature adds, each set to true, for what the hardened runtime otherwise blocks: `"com.apple.security.device.camera"`, `"com.apple.security.device.bluetooth"`, `"com.apple.security.automation.apple-events"` and so on. The audio-input one is added for you when the app opens an input |

```toml
[build]
backends = { vst3 = "wrapper", au = "wrapper", standalone = "wrapper" }
```

`--backend vst3=wrapper` overrides this for one run of `nova build`, `install`, `validate`
or `launch` (see [cli.md](cli.md#build-flags)). Both backends register the same IDs, so
install only one build of each format. Plugins in one `[bundle]` must use the same
backends, `windows_runtime` and macOS settings.

## Factory presets

Each JSON file in `src-plugin/presets/` is a factory preset. They're sorted by file name,
so prefix them with `01-`, `02-` and so on to set the order.

```json
{
  "name": "Warm Pad",
  "category": "pad",
  "description": "Slow saw pad with a soft filter",
  "tags": ["Warm", "Analog"],
  "params": { "wave": 1, "attack": 600, "cutoff": 1400 }
}
```

`params` holds plain values (Hz, ms, choice indices). Missing parameters get their
defaults. `tags` are MediaBay character tags or tags from `[presets] tags`. `author`
defaults to `[presets] author`, and `data` holds plugin data. An unknown parameter or
field, or an unknown or repeated tag, fails the build.

`nova export` turns presets into DAW preset files. The LV2 bundle carries them too, with
`category` as the preset's bank. Users save their own presets from the editor as
`.novapreset` files; the LV2 build mirrors them into the user's LV2 folder as a preset
bundle of their own (`<vendor>-<name>-user-presets.lv2`), so LV2 hosts list them.

## Several plugins in one crate: `[bundle]`

A crate can build several plugins into one `.clap`, `.vst3`, `.component` and
`.aaxplugin`. Its `src-plugin/plugin.toml` then lists the plugins:

```toml
schema = 1

[bundle]
name = "Nova Pair"             # Nova Pair.clap, .vst3, .component, .aaxplugin
id = "com.you.nova-pair"
plugins = ["trim", "balance"]  # src-plugin/trim/plugin.toml, src-plugin/balance/plugin.toml
description = "Two utilities"
copyright = "Copyright 2026 You"
```

| Key | Required | Meaning |
| --- | --- | --- |
| `name` | yes | The bundles' file name |
| `id` | yes | The bundles' reverse-DNS identifier |
| `plugins` | yes | The plugins, in the order hosts list them. Each is a lowercase Rust module name and a directory next to this file |
| `description` | no | Defaults to `name` |
| `copyright` | no | Defaults to the first plugin's |

Each directory holds an ordinary `plugin.toml`, a `params.lock` and a `presets/` folder.
`[resources]` goes in this file, not in the plugins' own: they share one library and its
files. Editor bindings go to `src-gui/src/nova.<name>.generated.ts`.

The plugins must share `[plugin] vendor`, `formats` and `development_only`, and `[ids]
au_manufacturer` and `aax_manufacturer`. Their plugin IDs, AU subtypes, VST3 component
IDs and AAX IDs must differ.

Each plugin's bindings are a module of `nova_generated`, and `export_plugins!` exports them
all:

```rust
nova::include_generated!();
use nova_generated::trim::param_index;

nova::export_plugins!(trim => Trim, balance => Balance);
```

Tests load one plugin by module: `nova::test_host!(my_crate::trim)`. `nova inspect`
shows every plugin; `nova render` and `nova record` use the first. Bundles don't support
DSP hot reload or `nova web`, and all the plugins share one editor in `src-gui`. See
`examples/pair`.
