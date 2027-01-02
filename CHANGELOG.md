# Changelog

Notable changes to Freqlab Nova, in the format of
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Released versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2027-01-01

The first release. The crates aren't on crates.io: build from a checkout of the `v0.1.0`
tag ([setup](docs/setup.md)). The API may change in later 0.x releases. AAX is a preview.

### Added

- **Plugin runtime** (`nova_plugin`): the `Dsp` trait, sample-accurate parameter and event
  handling, versioned state, presets, polyphony, MIDI 1.0 and 2.0, MPE, side-chains and
  surround layouts, with generated parameter code for Rust and TypeScript from
  `plugin.toml`.
- **One dependency:** the `nova` crate re-exports the others as modules, each behind a
  feature; the templates and examples depend on it alone (`examples/widener` names the
  crates instead, to show that way).
- **Formats:** CLAP, and VST3, AU v2, AUv3, AAX and a standalone app, each with a backend
  written in Rust over one format-neutral core (`nova_plugin_api`). VST3, AU v2 and the
  standalone are built with their native backends by default (`[build] backends` or
  `--backend vst3=wrapper` picks clap-wrapper instead); AAX is built with clap-wrapper.
- **Editors:** a WebView editor (DOM, React Three Fiber with DOM controls, or full-canvas
  R3F) with the `@freqlab/nova-*` packages, a plugin's own native view, or none.
- **Building blocks:** `nova_dsp`, `nova_midi`, `nova_osc`, `nova_audio_io`,
  `nova_params`, `nova_signal` and `nova_sync`, each usable without the plugin runtime.
- **Hosting:** `nova_plugin_host` (CLAP, VST3, AU and LV2, in or out of process),
  `nova_graph` (a processor graph) and `nova_host_kit` (catalog, macros, hot-swapping
  slots), with Nova Rack and the Dev Rack built on them.
- **Tools:** the `nova` command (`new`, `dev`, `check`, `build`, `validate`, `install`,
  `render`, `record`, `replay`, `export`, `web`, `bundle`, `doctor`), project templates,
  DAW exporters, and a web build that runs a plugin's DSP in an AudioWorklet.
- **Platforms:** macOS and Windows; Linux as a beta (X11, the editor in a helper process).
- `cargo xtask ci`, which runs CI's checks locally.
- **LV2 builds** (`nova build -t lv2`, and `lv2` in the default `formats`): a native
  backend (`nova_lv2`) and a bundle described in Turtle from plugin.toml. Parameters are
  control ports in their own units at indices that never move, the bypass is the enabled
  port, and MIDI (SysEx included), the host's transport, latency, free-wheeling and state
  work as in the other formats. `[ids] lv2_uri` and `[build] lv2_bundle` name it;
  `nova install` puts it where LV2 hosts look. Installers come later.
- **LV2 layouts and presets:** each `[audio]` layout is an LV2 plugin of its own
  (`[lv2] variants` narrows them), with port groups, side-chains and optional buses.
  Factory presets ship in the bundle and as `nova export lv2`; the editor's user presets
  are mirrored as an LV2 preset bundle. Ardour gets key names (MIDNAM), Carla the
  `[[midi_map]]` controllers.
- **LV2 editor:** the plugin's editor is its LV2 UI, embedded in the host's window (X11,
  Cocoa, Windows), sized both ways and scaled; its edits reach the host's ports with
  touch gestures. A host that gives the UI no plugin instance still gets the whole
  editor, through the plugin's event ports.
- `[ui] keep_alive` in plugin.toml (off by default): a closed web editor keeps running,
  hidden, and reopens at once. macOS only.
- `nova_editor_handle` in nova_editor.h: a C editor's parameter and message calls for any
  thread, reference-counted and safe after the editor closes (`host->new_handle`).
- A DSP that panicked is muted and reported in its editor, with a Reload that asks the
  host for a restart: `FaultBanner` (over every `mountNovaEditor` editor), `useFault` and
  `client.reload` in the web packages; `EditorContext::fault` and `request_reload` for
  native editors, also in `nova_editor_host`. Debug builds show the panic's text.
- `nova::plugin::testing::EditorTestHost`: a native editor's context with no host or
  window, for unit tests of its logic in Rust or through `nova_editor_host`, with a
  processor the test stops and restarts and a count of the editor's Reloads.
- Every public item in every Nova crate is documented, with `# Errors` and `# Panics`
  sections, and every public type implements `Debug`.
- The documentation site's search finds Rust and TypeScript API items in an "API
  reference" tab, each linking to its rustdoc or TypeDoc entry.
- Release builds keep the build machine's folders and user name out of the binaries they
  ship: source paths in panic messages and debug info are relative (`trim-paths` in the
  workspace's and new projects' release profiles), and CI checks every Linux release
  bundle for paths under the build user's home folder.
- A plugin can take its version and repository from its Cargo workspace
  (`version.workspace = true`), so the plugins of one workspace can share a version.
- `nova bundle --export` puts the exported VST3 and AU presets in the installer, which
  places them in the system's preset folders (`/Library/Audio/Presets`,
  `%PROGRAMDATA%\VST3 Presets`, `~/.vst3/presets`) without touching users' own presets.
- The macOS installer builds on macOS 26, whose `pkgbuild` no longer writes whether a
  bundle may be relocated: Nova now sets it to false for every bundle.
- Hosting: a hosted plugin can be told to render offline in every format
  (`HostedPlugin::set_offline`), and the rack passes the host's render mode on, so an
  offline bounce waits for an out-of-process plugin's every block.
- Hosting: a CLAP plugin's thread-pool tasks run in parallel, on real-time workers shared
  by the process (the helper's, out of process) beside the audio thread, where they ran
  one after another. The rack passes its host's audio workgroup to them (macOS).
- New projects' editor pages show a loading indicator, plain HTML and CSS in
  `index.html`, from the first frame until the editor's first render replaces it.
- An editor that can't open (an OpenGL editor on a machine without the graphics it needs,
  say) shows a short notice in its place in VST3 and AU hosts, which have no way to be
  told, instead of an empty window. CLAP hosts are told and close the window.
- `[resources]` in plugin.toml: `bundled` files go into every format's bundle (beside
  the CLAP and standalone on Windows and Linux), and `shared` content is installed once
  for every format, into `/Library/Application Support`, `%PROGRAMDATA%` or
  `~/.local/share`. The plugin finds both through `nova_generated::RESOURCES`. Debug
  builds also look in the project's folders.
- `StreamingReader` is a `Source` and `Positionable`, so a file streamed from disk feeds
  the same chains as one in memory.
- `[build] macos_minimum` in plugin.toml sets the oldest macOS a plugin runs on (12.0 by
  default, or `MACOSX_DEPLOYMENT_TARGET`). Every bundle's `Info.plist` now states it as
  `LSMinimumSystemVersion`, the plugin bundles as well as the standalone app.
- `ship_standalone = true` in plugin.toml makes `nova bundle` ship each plugin's
  standalone app: universal and signed on macOS, with the audio-input entitlement when it
  opens an input, and installed into `/Applications`, Program Files with a Start menu
  entry, or `/opt` or `~/.local/lib` on Linux with an applications menu entry.
- `nova bundle` on macOS makes a format built by its native backend universal with that
  backend.
- The wrapper backend's macOS bundles take their bundle IDs from the plugin's `id`, as the
  native backends' do: `<id>.vst3`, `<id>.component`, `<id>.aax`, and `<id>.standalone`
  for the app. They were `org.wrapper.<name>…`, which two vendors' plugins of one name
  would share.
- `icon` in plugin.toml gives the standalone app an icon, from one square PNG: the macOS
  `.icns`, the Windows program's icon, and the Linux menu entry's.
- The standalone app shows the plugin's context-menu items as native menus on macOS and
  Windows: a parameter's (MIDI learn's among them) where the editor asks
  (`nova.param.contextMenu`), and those for the plugin itself in a Plugin menu.
- The standalone app's Presets menu loads the plugin's factory presets (by category) and
  the user's, and Save Preset As saves into the plugin's user preset folder, where its
  editor and hosts find them (`PluginPresetLoadExtension::save_user_preset` and
  `user_preset_folder` in `nova_plugin_api`).
- The standalone app's Audio menu picks the plugin's bus configuration and main channel
  layout, and routes each audio port, side-chains and aux outputs included, to the device
  channels chosen or off (the plugin is told a port is off). All are kept between
  launches.
- The standalone app's transport gives the plugin a steady sample clock, the system time,
  the samples to the next MIDI clock, a loop (Audio > Loop; a block ends at the loop's end
  as in a DAW) and a record switch, and takes every transport request a plugin makes.
- The standalone app sends a plugin's note chokes, voice ends and note expressions to its
  MIDI outputs, and MIDI 2.0 as MIDI 2.0 on macOS (with per-note expressions and 16-bit
  velocities). It passes the audio device's workgroup to the plugin (macOS) and logs the
  plugin's latency.
- The Windows standalone app tells the plugin's editor its new scale when the window moves
  to a screen of another DPI.
- The Linux standalone app opens an X11 window with the plugin's editor and the Windows
  app's menus, items and order (File, Presets, Plugin, Audio with bus configuration,
  channel layout, routing, Loop and Record, Help) and the editor's context menus, drawn by
  the app without a toolkit. File dialogs are the desktop's `zenity` or `kdialog`. Without
  a display the app runs without a window, as before.
- The standalone app sends MIDI 2.0 as MIDI 2.0 on Linux, and takes packets from MIDI 2.0
  devices as they come, where alsa-lib (1.2.10) and the kernel (6.5) carry UMP, found at
  run time; MIDI 1.0 elsewhere.
- The standalone app's settings page picks the bus configuration, channel layout and each
  port's routing, as the Audio menu does, and shows the plugin's latency.
- Every Windows binary Nova builds carries version information (product, company,
  version and copyright, in Explorer's Properties > Details), with both backends.
- `nova bundle --symbols` keeps the release binaries' debug symbols (`.dSYM`, `.debug` or
  `.pdb`) in a folder beside the bundle, which the installers leave out.
- `nova bundle`'s universal CLAP on macOS is stripped like every other release binary.
  It shipped with its local symbol table.
- `nova doctor` checks the Nova checkout too: that it is the release `nova` was built
  from, and that its SDK submodules are there.
- `[build] macos_info_plist` in plugin.toml adds a plist's keys to every macOS bundle's
  `Info.plist`: a build number, permission texts, URL schemes. `[build] macos_entitlements`
  adds entitlements to the standalone app's Developer ID signature.
- `NOVA_CLAP_DIR`, `NOVA_VST3_DIR`, `NOVA_AU_DIR` and `NOVA_AAX_DIR` (environment or
  `.env`) send `nova install` to a folder of your own for that format.
- Needs Rust 1.101 or later. `nova new` pins a project to the Rust release Nova pins, in
  the project's `rust-toolchain.toml`.
- `Dsp::param_name`, `Dsp::param_text` and `Dsp::param_parse` name a parameter, format its
  value and read typed text back from the plugin's current state (`ParamState`: every
  parameter's value and the plugin data), for controls whose meaning follows other state,
  such as a chain slot's. Nova tells the host when a name changes, with or without the
  editor open; `MainContext::refresh_host_info` asks again.
- `Dsp::note_names` and `Dsp::remote_pages`, with `NOTE_NAMES_FOLLOW_STATE` and
  `REMOTE_PAGES_FOLLOW_STATE`: note names (a sampler's pads named after their samples)
  and controller pages that follow the plugin's state, for CLAP hosts (and, for note
  names, VST3 hosts with the native VST3 backend), which are told when they change. In
  `nova_plugin_api`, `current_names`, `current_pages`, `HostNotePorts::note_names_changed`
  and `HostParams::remote_controls_changed`.
- CLAP hosts load presets as presets: a preset loaded through `clap.state-context` keeps the
  plugin's bypass and editor state, as a VST3 preset does (`StateKind` from the host's
  context).
- A read-only parameter's `meter` is part of its `ParamSpec` (`nova_params::MeterKind`) and
  of the core's parameter queries (`PluginParamsQuery::meter`, `gain_adjustment_db`), for
  every format. CLAP hosts show a gain-reduction meter in dB through the draft
  gain-adjustment metering extension.
- AU hosts show a meter with its unit: a meter in dB in dB, one without a unit as a linear
  gain on a logarithmic scale.
- A `9.1.6` layout (with the wide pair, speaker positions 20 and 21): VST3 `k91_6_W`, AU
  `Atmos_9_1_6` and the AAX 9.1.6 stem. CLAP has no wide speakers, so CLAP hosts see it as
  16 channels without positions.
- MIDI 2.0 per-note controller 77 (vibrato depth) arrives as the vibrato note expression,
  as AU output sends it.
- CLAP hosts draw a plugin's response curves (`Dsp::response_curve`) in their mixers
  through the draft mini-curve display extension: the EQ curve as a gain response, the
  dynamics curve as a transfer curve, and the gain-reduction curve.
- CLAP hosts show an instrument's `[[keyswitch]]` articulations as the names of the keys
  they take, where no `[[note_name]]` names them.
- `MainContext::host_automation` works in CLAP hosts: read while any parameter's automation
  plays, write while any records, from the states the host reports per parameter.
- CLAP hosts hear of a plugin's warnings and errors in their log (`clap.log`): those logged
  while the host calls the plugin on its main thread, and a DSP panic, reported as the
  plugin misbehaving. `nova_log::forward_warnings` hands a thread's warnings and errors to
  a callback while its scope lives.
- `nova install` on Windows puts every format in the system's plug-in folders, where FL
  Studio and Cubase scan, and falls back to the user's folders, with a warning, without
  administrator rights. `--scope=user` still picks the user's.
- `nova install` warns when an AU's buses or parameters changed since the last install but
  its version didn't, since Logic and GarageBand cache them by version.
- AU builds warn about Logic's unstated limits: it drops the MIDI an instrument sends, and
  gives an effect with a note input only a mono or stereo main input.
- The AU is marked sandbox-safe only when the plugin doesn't reach the network (no editor
  origins, no sockets), so sandboxed hosts without network access load the rest out of
  process.
- `nova validate` explains auval's "Meta Param Flag is NOT set" failure: mark the
  parameter that changes others `meta = true`.
- plugin.toml refuses an AU manufacturer code with no upper-case letter, which Apple
  reserves.
- Windows AAX signing with PACE takes a certificate from the Windows certificate store
  (`NOVA_PACE_SIGNID`, for tokens, HSMs and cloud signing), passes
  `NOVA_PACE_EXTRA_SIGNING_OPTIONS` to wraptool, and signs the code inside the AAX with
  `NOVA_WINDOWS_SIGN_COMMAND` before wrapping it.
- Editors come out at the right size in hosts that send no scale: on Windows (Live with
  "Auto-Scale Plug-In Window" off, FL Studio, Renoise) they take the parent window's DPI
  and follow it to another monitor; on Linux (Ardour, REAPER, Carla, Qtractor) the
  desktop's scale (`Xft.dpi`, `GDK_SCALE`, `QT_SCALE_FACTOR`). A scale the host sends
  replaces it, and a window Windows stretches itself keeps its own scale, so nothing is
  scaled twice.
- A run of changes the host can't see (an editor drag that edits plugin data) reaches the
  host as one state change at most four times a second, rather than one per move, so hosts
  that save or add an undo point on each (REAPER, Bitwig) don't stutter.
- Nova's own parameter menu where the host has none (AU and LV2 hosts, the standalone, a
  host that refuses): Enter Value…, Reset to Default, the MIDI learn items and the plugin's
  own (`MainThread::context_menu`), the same items in the same order in every format and on
  every platform. `client.showParamMenu` draws it in the page (`{ own: false }` leaves it
  to the editor, with `client.paramMenu` and `performParamMenuAction`); native editors get
  it from `EditorContext::param_menu` and `perform_param_menu`, also in `nova_editor_host`.
- The editor asks for one of plugin.toml's `[audio] bus_configs`:
  `client.requestBusConfig(index)`, `useBusConfig` in React, as
  `MainContext::request_bus_config` does, with the set in use in the store (`busConfig`).
  Native editors have `EditorContext::request_bus_config`, `bus_config` and
  `bus_config_names`, also in `nova_editor_host`.
- A plugin asks a VST3 host to switch an extra bus on or off, such as its side-chain
  (`MainContext::request_aux_bus_active`, `IComponentHandlerBusActivation`). CLAP, AU,
  AAX and the standalone have no such request.
- Hosts that show progress (VST3 `IProgress`) show a state load while the plugin's data is
  prepared in the background, and work the plugin reports with
  `MainContext::report_progress`.
- Cubase and Nuendo take a plugin's remote pages as Quick Controls and remote-device pages
  (`IXmlRepresentationController`), with the native VST3 backend.
- Studio One and Reaper show a plugin's gain-reduction meter in their mixers (PreSonus
  `IGainReductionInfo`), with the native VST3 backend.
- `request_transport` works in VST3 hosts that offer `ITransportControl` (SDK 3.8.1):
  locate, play, stop, record and the loop region.
- MIDI 2.0 VST3 hosts map controllers through `IMidiMapping2` and `IMidiLearn2`, to the
  same parameters as `IMidiMapping`.
- MIDI 2.0 registered and assignable controllers map to parameters (`[[midi_map]]`
  `controller = "registered-0-5"` or `"assignable-1-20"`, and MIDI learn): from CLAP and
  AU hosts' MIDI 2.0, and through VST3's `IMidiMapping2` and `IMidiLearn2`.
- A VST3 plugin's names for keys reach Nova's host (`Vst3Instance::note_names`, from its
  program lists' pitch names), and a Nova VST3 with key names but no presets or MIDI
  proxies carries them in a program list of their own.
- AAX: a default the host sets for a parameter (`SetParameterDefaultNormalizedValue`) is
  the one it reads back.
- A VST3 host's own gestures on a parameter (`IEditControllerHostEditing`) reach the plugin
  as gesture events, as in CLAP; edits the plugin makes to several parameters at once reach
  the host as one group edit.
- VST3 host fixes: an MPE input (`[midi] mpe = true`) has all 16 MIDI channels, for Live's
  MPE mode; a host bus of another width (Studio One's mono tracks, Cubase's side-chains)
  plays on the channels in common instead of falling silent; a host that never calls
  `setProcessing` is still processed; an instrument's extra outputs start active (FL
  Studio); after a load in Live, only the values Live sends back stale are corrected, with
  no edit per parameter; Live 10.1.13's track-name buffer, Studio One's size queries after
  `removed` and Live's partial track-info updates; Dorico, VST Live and BandLab's Sonar are
  recognised, and Dorico and VST Live get Cubase's preset-selector handling; on Linux, the
  idle tick polls the fds the host doesn't watch (Ardour watches only sockets), and the
  run loop's wake fd is a socket, so Ardour runs an open editor's work without waiting.
- The editor calls the plugin's main-thread side (`client.callMain(name, args)`, answered
  by `MainThread::call`) and hears its events (`MainContext::emit`, `client.onEvent`):
  for work that mustn't run on the audio thread, such as licence checks. Native editors
  have `EditorContext::call_main` and `drain_events`.
- The plugin's main-thread side writes plugin data (`MainContext::data`, `set_data`) and
  adds what it holds to each save (`MainThread::save`), such as captured audio, with
  `data::bytes_value` and `bytes_from` for binary data.
- `nova::plugin::threads`: `spawn` starts a thread the library waits for before a host
  unloads it, as it waits for Nova's own; `unloading` says when to stop; `keep_loaded`
  keeps the library loaded for a thread that may run longer. `threads::Job` runs long
  work that reports its progress, can be cancelled, and hands back its result.
- Files dropped on the editor from other apps: `client.onFileDrop` (React `useFileDrop`)
  takes those with the extensions given, with their paths, where they landed and the
  element under them, while the page's own drag events show where a drag is.
- `client.dragFiles(paths)` drags files out of the editor to other apps, such as a rendered
  sample onto a DAW's track. The gain example's Test tab takes dropped files, drags them
  back out and shows them in the file manager, with a drop zone that lights up while files
  are held over it.
- DSP building blocks: pitch detection (`PitchDetector`, YIN), pitch shifting
  (`SpectralPitchShifter`, an exact phase vocoder; `PitchShifter`, a cheap low-latency
  delay line), a vowel formant filter (`FormantFilter`), granular synthesis from live input
  or a sample (`Granulator`), a modulation matrix (`ModMatrix`), a feedback delay network
  reverb set by decay time (`FdnReverb`), and in `nova_midi` an arpeggiator that keeps to
  the host's beat (`arp::Arpeggiator`).
- `client.revealPath(path)` and `nova::plugin::paths::reveal` show a folder, or a file in
  its folder, in Finder, Explorer or the desktop's file manager. The editor may show a
  path the user chose in a dialog, or one in the plugin's own folders.
- `<ZoomMenu />` in `@freqlab/nova-react`: a zoom picker (75–200 % by default) for the top
  bar. The templates and the gain example show it with `<ResizeHandle />`, which now
  hides itself when plugin.toml sets `resizable = false`.
- `oneOf(values)` in `@freqlab/nova-react` checks a saved value against a list, for
  `useEditorState` and `useData`. The templates and examples keep their editor's view
  with the session, so an editor reopens on the view it was left on.
- Several hosted plugins in one rack: `SlotGraph` wires `Slot`s in any shape without a
  loop (`Routing`), lining parallel paths up in time, fading rewiring in and out, and
  reaching each slot's plugin with its own parameter changes
  (`SlotGraphProcessor::set_param`). `Topology` is a chain with parallel splits, and
  makes the routing for it.
  The rack hosts a chain of slots (`rack.chain.add`, `remove`, `move`, `rack.slot.select`,
  `bypass`, `solo`, `mix`), each with its own plugin, source, build and presets, shows the
  selected slot's editor, and saves every slot (`RackSnapshot`, state version 2; a state
  saved with one plugin reads as the first slot). Macros name the slot whose plugin they
  drive. A slot mixes its plugin with its dry input, in time with it (`Slot::set_mix`).
  The rack's chain drawer shows, adds, orders, bypasses, solos, mixes and removes slots:
  a slot drags by its grip before or after another, into a lane above or below it, or
  before or after a whole stack (its frame, or the gap between steps); lanes reorder up
  and down, each lane has a + at its end, and a slot still loading can be cancelled
  (`client.cancelLoad(slot)`). In an instrument rack an instrument added to the chain is
  layered beside the others, and moves the rack would refuse aren't offered. A slot
  that stops hearing a source releases the notes it still holds from it. Macro names say
  whose plugin once the macros drive more than one slot (`3: Cutoff (Serum)`).
- LV2 hosting: plugins are found from their bundles' Turtle files (read by Nova itself,
  no system libraries) and run in process or out, with their control ports and numeric
  patch parameters as parameters (set and automated, with the labels and units the
  plugin gives for their values), MIDI in and out, the host's
  transport (tempo, metre and position, for tempo-synced plugins), CV ports as buses of their own after
  the audio ones, the latency they report, their state (files named through the path
  features), their worker, their log, their presets (their own bundle's and the user's
  preset bundles, with the plugin state they carry) and their own editors: embedded,
  with atom messages both ways, port lookup, touch and the scale factor; on Linux a Gtk
  editor opens through the plugin helper and takes the keyboard; an editor with a window
  of its own is shown and closed with the rack's (`EditorState::OwnWindow`, status
  `editor: "own"`). Tested with x42, LSP, DPF, Dragonfly, sfizz, synthv1, Calf and eq10q.
- The host's own items in a hosted plugin's context menus, the same way in every format
  (`HostedPlugin::set_context_menu_items`, `popup_menu`, `choose_context_menu_item`), in
  process or through the helper. The rack's items map the parameter to a macro, learn a
  MIDI controller for it or remove its mapping; a menu a plugin asks for is shown by the
  strip (`status.menu`, `rack.menu.choose`).
- MIDI learn for macros (`nova_host_kit::midi_learn`, `rack.learn`): the next controller
  that moves drives the macro being learnt, on the audio thread, and the host hears the
  macro move. The bindings are saved with the rack.
- Switching the editor's view or zoom doesn't mark the project changed, so a host
  doesn't ask to save a project that was only looked at. The editor's own state
  (`setEditorState`, `useEditorState`) and its zoom are saved with the project, as its
  size is; plugin data and parameters mark it changed.
- Plugins built with the wrapper's VST3 tell the host about renamed parameters after a
  state load returns, not during it: Ableton Live ignores a rename sent from inside
  `setState`, as Nova's native VST3 backend allows for too.
- The rack's plugin browser scans when it opens, for plugins installed or updated since
  its last scan.
- A running scan shows a progress bar with Stop (keeping what it found; the rest is
  scanned next time), and lists each plugin taking 3 seconds or more with Skip (left out
  until it's retried). `ScanControl` and `KnownPluginList::scan_parallel_with` stop or skip
  from another thread, and `ScanError` has `Skipped` and `Stopped`.
- Racks sharing a plugin list take turns scanning: one opened while another scans waits
  for it (`ScanProgress::waiting`) and then starts from the list it saved, and every scan
  reads the saved list first. A second rack, or one opened before the last scan ended, doesn't
  scan every plugin again. A rack closed during a scan saves the plugins it
  finished.
- Closing the rack's window while it hosts a plugin out of process closes the plugin's
  window too.
- Plugins run out of process on Windows too (`RemotePlugin`, the rack's default isolation):
  `nova_ipc` talks over two named pipes with random names that only the user's own processes
  can open, and the host accepts only the helper it started; shared memory is an unnamed
  section, and each word's wake an event (`Signal`, nothing extra on Linux and macOS). The
  helper ends with its host, turns off Windows' crash dialogs so a crash is seen at once,
  and runs its audio thread in the "Pro Audio" MMCSS class.
- The rack's window works on Windows and Linux as well as macOS: the strip and the hosted
  editor are child windows of the host's (X11 child windows on Linux, with libX11 opened at
  run time), and an in-process plugin's editor embeds as on macOS. On Linux a plugin out of
  process embeds too: X11 lets the helper's editor be a child of the rack's window
  (`RemotePlugin::embed_editor`). `RackSpec::editor_helper` carries the Linux WebView
  helper `nova build` embeds; the X11 error trap the editor host's notice used is shared as
  `nova_gui_host::x11_trap`.
- Presets for hosted plugins, whatever their format (`HostedPlugin::presets`,
  `load_preset`, `PluginPreset`, `PresetRef`, `preset_files`): CLAP preset discovery, VST3
  programs and `.vstpreset` files, Audio Unit factory presets and `.aupreset` files, in
  process or through the helper. The rack has a Presets drawer (search, categories, the
  preset loaded last in the strip) and keeps the user's own presets as the plugin's
  state (`user_presets`, `rack.presets*`); it loads only presets it listed. An Audio Unit
  gets class info only as a dictionary, and a preset file only when it names that unit.
- In a rack whose editor can reach the network (`RackSpec::network`), plugins run in process
  only where the product's hosting policy says so or the local user allowed them on this
  machine: the editor's script may have asked for the load.
- Reordering two plugins doesn't click: a rewire that reverses a connection dips the
  graph's output out and back in.
- A placeholder loaded from its saved file runs in process only when the scanned plugin
  list has that plugin at that path: a project's description of it isn't enough
  for the in-process setting or a hosting policy to apply.
- A product decides where its rack runs plugins and shows their editors, or leaves it to
  the user: `RackSetup::hosting` takes a `HostingPolicy` (`FixedHosting` for every plugin,
  or a closure per plugin, an allow-list or a store's verdict). A setting the product
  decides is shown but not offered (`isolationChoice`, `editorWindowChoice` in the status).
- Picking a plugin in the rack shows it loading at once, with the seconds it has taken
  and Cancel (`RackStatus.loading`, `rack.load.cancel`). Out of process it loads in the
  background (`Slot::begin_load`, `LoadedPlugin::load_in_background`): the DAW stays
  responsive and the current plugin plays until the new one is swapped in. In process,
  where plugin formats load on the host's main thread, the load waits a moment for the
  editor to show that it loads.
- The rack's settings choose where an out-of-process plugin's editor shows on macOS and
  Windows (`EditorWindow`, `rack.editorWindow`, saved with the project): over the rack and moving
  with it (the default, followed about 60 times a second, during a window drag too),
  or in a window of its own, opened beside the rack's and reopened where the user left
  it.
- Switching the rack to another plugin closes the old plugin's editor at once. A load that
  fails opens the old plugin's editor again.
- The plugins a scan couldn't list each take one row in the browser: the name, the
  format, a few words on what went wrong (`ScanError::summary`, `CatalogFailure::summary`)
  and Retry. The path and the whole error open under the
  row.
- The rack's plugin browser opens on the rack's kind: instruments in an instrument rack,
  effects in an effect rack, MIDI effects in a MIDI effect rack. The filter can be turned
  off.
- A plugin reloaded with nothing changed doesn't offer Changes.
- When the hosted plugin's editor doesn't open, the rack says why in its editor area, with
  Try again.
- Closing a Linux editor can't hold the host's GUI thread. The editor helper's threads get
  a bounded time to end after its socket closes; the helper is then killed, and a thread
  still busy in its own work is left to end with the plugin's library kept loaded.
- A busy out-of-process plugin can't stall the host's main thread: a poll reads the last
  one's answer instead of waiting, state snapshots barely wait, the parameter list and
  value texts are kept after the first answer, and a floating editor follows the rack's
  window without waiting on its helper. Main-thread work over 25 ms is logged with the
  slowest slot.
- Out-of-process plugins in one graph share each block's time (`BlockBudget`): the audio
  thread waits on all of them for at most three quarters of a block, not a block each.
- AU builds made with clap-wrapper show their editor once the host parents it, and hide
  it while the host has the view out of a window: a rack's floating editors open in AU
  hosts. Installing an AU restarts macOS's component registry, so hosts open the new
  build.
- LV2: bundles of hundreds of plugins scan in moments; atom ports get the buffer size
  they ask for (`resize-port:minimumSize`); a bundle's binary may be a link to a library
  elsewhere, as system packages install them; an editor that never asks for a size gets
  the size of the view it made; and a plugin with more ports than the change queue holds
  takes a whole state while running.
- A hosted plugin's context menu opens under where it was clicked in an embedded editor.
- AU (native v2 and AUv3): a value a host sets is kept as the plugin holds it, clamped to
  the range and whole for a stepped parameter, so the host reads back that value.
- AU: MIDI clock, start, continue, stop, song position and the other system messages
  reach the plugin and go out from it, in MIDI 1.0 and in event lists.
- AU: a plugin whose note input takes MIDI 2.0 asks hosts for MIDI 2.0 (unless the host
  says it speaks MIDI 1.0), so per-note controllers and full resolution arrive
  unconverted. A host that asks for MIDI 2.0 (`HostMIDIProtocol`) gets the plugin's MIDI
  as MIDI 2.0, and the plugin is told it may send it; note expressions go out as
  per-note controllers (volume, pan, expression, brightness, vibrato), per-note pitch
  bend and poly pressure, and to MIDI 1.0 hosts as controllers, bend and pressure on the
  note's channel.
- AU v2: `ParametersForOverview` (the plugin's controller pages first, as AUv3 now does
  too) and `FrequencyResponse`, from the plugin's EQ response curve.
- AU: parameters hidden from hosts or from generic editors are marked expert-only, and a
  unit AU has no type for is shown as the plugin names it.
- AU: the plugin's own user presets are listed by hosts. AU v2: each gets an `.aupreset`
  beside it in `~/Library/Audio/Presets/<vendor>/<plugin>` that loads it, removed with
  it; `.aupreset` files the user saved from a host are never touched. AUv3: they follow
  the presets the host saved in `userPresets`.
- AU hosts list parameters in the order they were first released, which `params.lock`
  now records (`order`, written once it differs from the ID order earlier builds used):
  Logic and GarageBand store automation by position, so a parameter added in an update
  comes last and a removed one stays as a hidden placeholder, and old projects' automation
  keeps driving the right controls. `PluginParamsQuery::release_order` carries it.
- AUv3: a plugin's new value text no longer replaces the parameter tree, which Logic
  stops sending automation to; a new list or new parameter info still does.
- AU: a stepped number whose range doesn't start at 0 (voices 1 to 16) is reported with
  its own unit and text instead of as indexed, whose value strings hosts read one off.
- AUv3: each bus answers the channel layout tags its AU v2 element does, a host can pick
  how many buses a scope has among the plugin's bus sets (`setBusCount:error:`), and a
  plugin's port rescan gives the host new buses while render resources are free (names
  at any time).
- Moving a parameter a macro drives in the hosted plugin's own editor writes automation on
  the macro: the host hears the gesture's begin, its values and its end as the rack's own,
  in every format (a change without a gesture is one of its own). A plugin unloaded in the
  middle of a gesture ends it.
- A hosted plugin that changes its buses or note ports is wired again without a reload,
  keeping its state and the user's routing where the new buses still have the channels. A
  preset the plugin loads from its own browser is named in the strip (`SlotEvent::PresetLoaded`).
- The rack's own parameter actions (map to a macro, learn MIDI, remove the mapping) are
  offered from the rack's parameter list too (`HostedParams` in the macros drawer,
  `rack.macros` `paramMenu`, `rack.params.action`), so AU and LV2 plugins, whose editors
  show no host items, get them as CLAP and VST3 plugins do in their own menus.
- An embedded plugin editor is told the display scale (`set_editor_scale`): the host's when
  it gives the rack one, else that of the display the rack's window is on (the window's DPI
  on Windows, `Xft.dpi` on X11), and again when the window moves to another display.
- A floating editor is a choice of view, not of isolation: with the rack's "A window of its
  own" setting an in-process plugin's editor floats too (`LoadedPlugin::open_floating_editor`
  in process: the helper's editor window on macOS and Windows, an X11 window on Linux;
  `can_float_editor`). Out of process on Windows the rack embeds the editor where the
  helper does, and floats it while the helper refuses.
- Tails are heard out, in every format, in process or out. A plugin swapped out, reloaded,
  unloaded or bypassed keeps ringing with its input cut (bypassed, the dry signal passes
  beside it) until its reported tail has passed and its output is silent; one whose tail
  is an estimate (it reports none, or its format can't: an LV2) or endless ends as
  `TailWatch` says, once its output has been silent for half a second or after the
  two-second estimate. The host is told the estimate for a plugin that reports no tail
  (`default_tail`, `Slot::tail`), so a reverb's tail isn't cut when its transport stops.
  The time is the audio's, so an offline render hears the same tails.
- The notes a plugin holds are released when it is swapped out, reloaded, unloaded or
  bypassed, and its releases ring out as its tail: a bypassed instrument is heard out too,
  and starts no new note meanwhile. No note is left held in a plugin bypassed and back.
- An instrument rack with no instrument loaded is silent and sends no MIDI: the host's
  notes and its audio input no longer come straight back out, as they still do through an
  empty effect or MIDI effect rack (`Slot::set_through_when_empty`).
- After a note-port rescan, the slot reads the plugin's note ports to know whether notes
  still go in and come out (`Slot::takes_notes`, `Slot::sends_events`), and their dialects.
- The rack reads a typed macro value with the hosted plugin's own parser
  (`text_to_param`) before taking it as a plain number; tells every hosted plugin the
  host's track (CLAP track-info, VST3 `IInfoListener`); passes the display scale to an
  out-of-process editor too; keeps a floating in-process editor on macOS from staying over
  other applications while the host is in the background; and, on Windows, floats an
  out-of-process editor only when the helper refuses to embed it, not after a timeout.
- The Presets drawer saves a preset among the plugin's own where it keeps them (an Audio
  Unit v3, an LV2), and deletes those the user saved (`rack.presets.saveToPlugin`,
  `rack.presets.deleteFromPlugin`, `PresetList.canSaveToPlugin`).
- `HostedPlugin` asks every format, in process or through the helper, for text to values
  (`text_to_param`), its tail (`tail`, `tail_is_estimate`), CLAP remote-control pages,
  note names and voice info, tells it its track (CLAP track-info, VST3 `IInfoListener`),
  and saves and deletes presets the plugin keeps (`can_save_presets`, `save_preset`,
  `delete_preset`). An out-of-process plugin's tail is cached like its value texts.
- A plugin that can't report its tail (LV2) has a 2-second one as an estimate
  (`default_tail`), and `TailWatch` ends an estimated tail once the output has stayed
  silent for half a second, the same on every platform.
- LV2: automation takes effect at its frame (a block runs in pieces between automation
  events); NaN or infinite output is silenced, a write past a buffer stops the plugin
  being called and a stalled `run` is reported, as for the other formats; a
  `state:StateChanged` from the plugin marks its state changed (`HostRequest::StateDirty`).
- LV2 parameters: grouped by their port groups (`pg:group`), automatable unless
  `pprops:notAutomatic`, patch parameters with the labels and units the plugin gives; typed
  text becomes a value through those labels and units (`text_to_param`).
- Every format says at scan which note dialects it takes and sends, so the rack translates
  MIDI 2.0 and per-note expressions for VST3 (CLAP-style notes and MIDI), Audio Units
  (MIDI, MPE when the unit supports it, MIDI 2.0 when it is the unit's protocol) and LV2
  (MIDI). An Audio Unit takes MIDI 2.0 packets (`MusicDeviceMIDIEventList`, macOS 12+) and
  lists its MIDI outputs. A plugin list saved before this rescans its VST3, AU and LV2
  plugins.
- Hosted editors size the same way in every format: a VST3 editor takes the display scale
  (`IPlugViewContentScaleSupport`, guarded against re-entry) and is sized within the
  constraints `checkSizeConstraint` sets (`adjust_editor_size`); an Audio Unit's view
  resizes along the ways its autoresizing mask allows, and a size it takes by itself
  comes back as `HostRequest::GuiResize`; an LV2 UI that takes sizes (`ui:resize`) resizes
  freely unless it says it has one size (`ui:noUserResize`, `ui:fixedSize`).
- An Audio Unit that announces a `ClassInfo` change (its own editor changed its state)
  marks its state changed, as VST3's `setDirty` and CLAP's `mark_dirty` do.
- A VST3 plugin's `projectTimeSamples` is the song position, not the frames rendered.
- Presets the user saves through the plugin: an Audio Unit v3's user presets are listed,
  loaded, saved and deleted (`PresetRef::AuUser`), and an LV2 preset is saved as other
  LV2 hosts save one, a preset bundle in the user's LV2 folder (`~/.lv2`,
  `%APPDATA%\LV2`) with the control values and the plugin's state.
- An out-of-process plugin's parameter values are read on the host's side after the first
  time: the host's changes and the plugin's are there at once, and after automation or a
  state change the helper's next poll brings the values back, so reading one doesn't
  wait on a busy helper.
- `HostedPlugin::note_ports`: a plugin's note ports and their dialects as they are now, in
  every format and through the helper (after a note-port rescan, say).
- On Windows the helper embeds an out-of-process editor in the host's window
  (`RemotePlugin::embed_editor` with an HWND), in a window of its own that takes the
  keyboard when clicked. The two processes' input is then handled together: a plugin
  that stops answering stalls the host's window until the hang timeout ends the helper.
- `EditorWindow::set_hides_on_deactivate` (macOS): a floating editor window hides while
  the host is in the background.
- The native AAX backend applies Pro Tools automation with the block it was written for,
  through a data-in packet the host times with the audio, not a buffer or two early when
  the main thread hears of it.
- Native AAX: positions are delay-compensated while playing and sit at the edit
  selection's start while stopped; AudioSuite passes render in the offline mode; SysEx goes
  both ways; renamed parameters reach Pro Tools 2023.3 and later; a value a plugin sets
  outside a gesture is touched and released; every parameter reports at most 2048 steps,
  the AAX Validator's limit; and a note effect passes its track's audio through and may
  name any layout in `aax_plugin_ids`, so it loads on surround tracks.
- Native AAX built against AAX SDK 2.10 or later takes Pro Tools' GUI scale factor
  (`UpdateScalingFactor`), so plugin windows follow Windows display scaling in Pro Tools
  2026.11.
- `aax_always_process` in plugin.toml keeps Pro Tools processing a plugin through
  silence, so Dynamic Plug-In Processing doesn't cut its tail; on by default for reverb
  and delay effects. `aax_latency` tells AAX hosts the plugin's latency when they scan it.
- The clap-wrapper AU build reports what the native AU does: parameter units, display
  curves and custom unit names, short names, typed-in values, the parameter MIDI mappings
  and MIDI learn, key names, the track name, the render context's workgroup, the release
  order with placeholders for retired parameters, and `.aupreset` files that name a user
  preset.
- The clap-wrapper VST3 build gives hosts the plugin's own MIDI map and MIDI learn, key
  switches, key names, wrap-around parameters, the chord, scale, timecode, system time and
  MIDI clock of the transport, remote pages as Cubase Quick Controls, and a gain
  reduction of 0 dB or below.
- The clap-wrapper AAX build applies Pro Tools automation with the block it was written
  for, caps every parameter at 2048 steps, reads fractional, delay-compensated beat
  positions with bars and loops in the time signature's beat unit, renders offline for
  bounces and AudioSuite passes, learns the track name, takes SysEx in, clamps MIDI
  timestamps into the block, follows `aax_always_process` and `aax_latency`, and on
  Windows passes the window's DPI scale to the editor.

[Unreleased]: https://github.com/FreqlabHQ/freqlab-nova/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/FreqlabHQ/freqlab-nova/releases/tag/v0.1.0
