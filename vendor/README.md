# Vendored code

Freqlab Nova owns these copies. Each keeps its upstream license, and files changed by Nova
carry a `[Freqlab Nova]` comment. Diff a directory against the upstream version in the table
below to see every change.

| Directory | Upstream | Version | License |
| --- | --- | --- | --- |
| `wxp/` | [novonotes/wxp](https://github.com/novonotes/wxp) `crates/wxp` | commit `de6975a0c9e0` (imported at `099806003be8`, then updated) | MIT (`../licenses/wxp-LICENSE-MIT.txt`) |
| `wry/` | wxp's embedded fork of [tauri-apps/wry](https://github.com/tauri-apps/wry) 0.55.1 | same commit as `wxp/` | Apache-2.0 or MIT (`wry/LICENSE-*`) |
| `run_loop/` (`novonotes_run_loop`) | wxp `crates/run_loop` | commit `099806003be863e2a26c7c5b25f0a54b73130b8f` (unchanged by `de6975a`) | MIT |
| `run_loop_timer/` | wxp `crates/run_loop_timer` | same as `run_loop/` | MIT |
| `run_loop_test_utils/` | wxp `crates/run_loop_test_utils` | same as `run_loop/` | MIT |
| `host_window/` | wxp `crates/host_window` | same as `run_loop/` | MIT |
| `webview-bridge/` | wxp `packages/webview-bridge` | same as `run_loop/` | MIT (see `VENDORED.md`) |
| `clap_wrapper_builder/` | WRAC `clap_wrapper_builder` (builder CMake, tests); `clap-wrapper/` is [free-audio/clap-wrapper](https://github.com/free-audio/clap-wrapper) v0.18.0 plus the patches below | WRAC `e415a72`; clap-wrapper `c3a2531` (tag v0.18.0) | MIT, plus each SDK submodule's license |

Package names are kept as upstream (`wxp`, `wry`, `novonotes_run_loop`, ...) so rebases on
upstream stay small. Nova's own crates (`crates/nova_*`) wrap them.

## Rebasing

When rebasing `wry` on upstream, keep Nova's patches small and marked: diff the vendored
directory against its upstream version to list them first.

## Patches to wry

Each is marked `[Freqlab Nova]`. Fixes from upstream wry are cherry-picked rather than
rebased onto 0.57.3: wxp's fork rewrote much of `webview2/mod.rs`, which upstream also
reworked, so a rebase is a manual merge.

| File | Change | Why |
| --- | --- | --- |
| `src/wkwebview/mod.rs` | Dropping a child webview also removes its `WryWebViewParent` from the host's view | Upstream left an empty view behind after an editor closed (caught by `cargo test -p nova_plugin_host --test editor`) |
| `src/webview2/mod.rs`, `src/webview2/util.rs` | The container window class is registered and its windows created under this module's HINSTANCE (`module_instance`), a stale registration from an unloaded DLL at the same address is replaced, and the class is unregistered when the last webview goes | wry #1933 (0.57.3): the class was registered under the host EXE with a window procedure in the plugin DLL, so a host that unloaded and reloaded the DLL crashed at the next editor |
| `src/webview2/mod.rs` | The parent subclass is removed before its controller is freed on `WM_DESTROY` | wry #1795 (0.56.1): a message arriving during teardown dereferenced the freed controller |
| `src/webview2/mod.rs`, `src/webview2/util.rs` | The thread's DPI awareness is saved when a webview is created and restored after the environment and controller creation steps (`ThreadDpiAwareness`) | Another framework's fix: WebView2 leaves the thread at the process's awareness, which breaks bounds in Ableton Live's "Auto-Scale Plug-In Window" and would move Nova's next editor to another data folder |
| `src/wkwebview/navigation.rs`, `download.rs`, `mod.rs` (`url_from_webview`), `class/wry_web_view_ui_delegate.rs` | Nil `URL`, `originalRequest`, window or screen cancel the navigation, download or new window instead of unwrapping | wry #1857 (0.57.2): a panic inside a WebKit callback can't unwind and aborts the host |
| `src/wkwebview/class/wry_web_view_ui_delegate.rs` | A nil `+[NSOpenPanel openPanel]` cancels the upload | wry #1881: objc2's non-optional binding panicked inside the callback |
| `src/wkwebview/mod.rs` | `NSApplication::activate` only for a visible, focused, top-level webview; never for a child | wry #1866 (0.57.1) activates for visible, focused webviews; a plugin editor (a child) must not pull focus to the plugin's process, as in Logic's AUHostingService |
| `src/wkwebview/keyboard_routing.rs`, `src/webview2/keyboard_routing.rs` | A key-up goes where its key-down went; the macOS WebView is retained while a key is forwarded to the host | A routing change mid-press (a text field taking focus) left the host a hanging note or an orphan key-up; a host closing the editor on a forwarded key (Escape) released the WebView mid-call |
| `src/lib.rs`, `src/webview2/mod.rs` | `with_host_input_processing` (`AllowHostInputProcessing` on the controller options) and `with_on_render_process_terminate_handler` (`ProcessFailed` with a render-process exit) | WebView2 input otherwise bypasses the host's message loop, so plain keys never reach a plug-in host; a dead renderer otherwise leaves the editor blank |
| `src/webview2/container_background.rs`, `src/webview2/mod.rs` | The container window is painted in the webview's background colour | Until the controller exists (up to a second on a cold start) the editor showed black or stale pixels |
| `src/shared_environment.rs`, `src/webview2/environment.rs`, `src/webview2/mod.rs` | One environment per data folder and options on the thread, shared by every webview and released with the last; a failed controller retries once on a fresh environment; a data folder in use by another process retries once in a `-pid<N>` sibling; the runtime version and `NewBrowserVersionAvailable` are logged; `with_on_creation_failed` reports a creation that won't complete | Microsoft's guidance (retry from a new environment; the runtime version may have been removed by an update), two hosts contending for one data folder (reported against another framework), and a failed creation otherwise left the editor blank with only a log line |
| `src/webview2/mod.rs` | `ProcessFailed` by kind: browser exit retires the environment and calls `with_on_browser_process_exit_handler`, renderer exit calls the render handler, helper exits and an unresponsive renderer are logged with reason and exit code; none is called once the webview is being dropped | wry never surfaces process failures (caskade #3, wry PR #1862 pending); after a browser exit the webview is closed for good and must be rebuilt by its owner, outside the event (Wails #6002) |
| `src/webview2/mod.rs`, `src/lib.rs` (`with_external_drops`, Windows and macOS; `WebViewExtMacOS::set_external_drops`), `src/wkwebview/drag_drop.rs`, `class/wry_web_view.rs` | External drops refused on request: `AllowExternalDrop` off on WebView2; on macOS drags without a source in this process get `NSDragOperation::None`, a switch the webview's owner can turn while it runs | A dropped `.html` or link navigated the webview; drags inside the page keep working; an editor lets dropped files in only while its page takes them |
| `src/webview2/position_watch.rs`, `Cargo.toml` (`Win32_UI_Accessibility`, `Win32_System_Threading`) | A WinEvent hook on top-level window moves calls `NotifyParentWindowPositionChanged` for child webviews | A child webview has no parent subclass, so after the host moved or re-docked the editor's window, popups and tooltips opened at the old position |
| `src/wkwebview/class/wry_web_view.rs`, `class/url_scheme_handler.rs`, `mod.rs` | Scheme task records live outside the view's ivars and are cleared in `Drop`; a task arriving after the webview closed is finished (503) | wry #1733: objc2 frees the ivars before WKWebView's `dealloc` stops in-flight tasks, so `stopURLSchemeTask:` read freed memory |
| `src/wkwebview/mod.rs` (`keep_image_loaded`), `Cargo.toml` (`log` on Apple) | The binary marks itself `RTLD_NODELETE` at its first webview | The CLAP and VST3/AU builds of one product version share Objective-C class names and objc2 reuses an existing class, so unloading one format while the other had an editor open left objects calling into unmapped code |
| `src/wkwebview/class/wry_web_view_parent.rs`, `keyboard_routing.rs` (`has_keyboard_focus`) | Key equivalents are routed to the page only while the webview has keyboard focus | AppKit offers key equivalents to every view of the key window; a host's focused text field lost its Cmd+Z to the page |
| `src/wkwebview/mod.rs` | `allowsMagnification` follows the zoom setting | Pinch-zoom stays off in plug-in editors without relying on WebKit's default |
| `src/wkwebview/mod.rs` (`share_process_pool`) | Every WebView a plugin binary creates shares one `WKProcessPool` | WebKit rebuilt per-pool state on the host's main thread for every editor, mostly the map of user-installed fonts each new web process gets (15 to 20 ms per open in a Time Profiler trace) |
| `src/wkwebview/class/first_paint.rs`, `mod.rs` | With a background colour, the WKWebView is transparent over its painted container until its page reports its first contentful paint (or a second after `load`) | Until then WebKit draws its default page background, white or dark grey, not the editor's colour: a flash on every open, longest on the first |
| `src/wkwebview/drag_out.rs`, `src/lib.rs` (`WebViewExtMacOS::start_file_drag`), `Cargo.toml` (`NSDragging`, `NSDraggingItem`, `NSDraggingSession`, `NSImage`, `NSWorkspace`) | A drag of files out of the webview to other apps, from the mouse event being handled, with each file's icon | An editor drags a sample it rendered onto a DAW's track |
| `src/webview2/drag_out.rs`, `src/webview2/mod.rs`, `src/lib.rs` (`WebViewExtWindows::start_file_drag`, `set_external_drops`, `with_message_files_handler`), `Cargo.toml` (`Win32_UI_Shell_Common`) | Windows: a drag of files out as a shell data object, while a mouse button is held, by `DoDragDrop` on a thread of its own with OLE initialised there (the library is pinned while it runs); external drops switched on and off while the webview runs (`SetAllowExternalDrop`); the paths of `File`s a page posts with `postMessageWithAdditionalObjects` go to their own handler, with the page's URL | The same drags out as on macOS (`DoDragDrop`'s modal loop on the UI thread would run the host's and the editor's messages inside the call that started it, and it needs `OleInitialize`, which a host may not have called); a dropped file's path reaches the editor while the page's own drag and drop keeps working |
| `src/wkwebview/mod.rs` (`detach_child`, `attach_child`), `src/lib.rs` (`WebViewExtMacOS`) | A child webview's container can leave its parent view and go into another, the webview and its page alive | A plugin keeps a closed editor running hidden and puts it in the host's next view (`[ui] keep_alive`) |
| `src/wkwebview/mod.rs` (`paint_layer`, `set_frame_if_changed`) | The WKWebView and a child's container get layers filled with the background colour; `set_bounds` sets a frame only when it changes, and the webview's only when the container's autoresizing hasn't already | WebKit bug 323132: WebKit repaints late during a live resize, and the uncovered area showed the host's view; every frame change is a round trip to the WebContent process (`a_clap_editor_embeds_in_an_offscreen_window` checks the container's colour) |

## Patches to clap-wrapper and its tests

`clap_wrapper_builder/clap-wrapper` is upstream v0.18.0 with four layers on top; `diff -r`
against the v0.18.0 tag lists every change. Nova-only code carries a `[Freqlab Nova]`
comment. The general fixes in the first table carry none: they fix clap-wrapper's own
behaviour rather than add something for Nova, and the table is their record. Nova keeps
its fixes vendored and doesn't submit them upstream.

### The native VST3 backend and these patches

Every `vst3/*` row below, the VST3 parts of `host/audio-ports`, and the Nova-only VST3
rows (short titles, function names, automation state, remap, default-inactive buses,
`IParameterFinder`, attach before `getSize`) are reimplemented in Rust by `crates/nova_vst3`,
the default VST3 backend, and checked against both builds by the same regression host
(`cargo xtask test-wrapper`, and `--backend vst3=wrapper` for the wrapper's) and
`crates/nova_plugin_host/tests/vst3_parity.rs`. The patches stay because the wrapper is
still a VST3 backend (`backends = { vst3 = "wrapper" }`). `vst3/preset-list-wait` has no native counterpart: the native program
list is static.

### The native AU backend and these patches

Every `auv2/*` row below, the AU parts of `host/audio-ports`, the inherited AU rows
(state recall against queued edits, unnamed parameters, the bypass property and its
parameter, `SupportedNumChannels` from the main buses, the editor living as long as its
view, `AUHostIdentifier` written late) and the Nova-only AU rows (`-setFrame:` through
`adjust_size`, `IsGlobalMeta`, the dispose that waits for the main thread only with an
editor open, the reported tail) are reimplemented in Rust by `crates/nova_auv2`, the
default AU backend, without the AudioUnitSDK. The same AU regression hosts check both
builds (`cargo xtask test-wrapper`, and `--backend au=wrapper` for the wrapper's), as does
`crates/nova_plugin_host/tests/au_parity.rs`. The patches stay because the wrapper is still
an AU backend (`backends = { au = "wrapper" }`). `auv2/ausdk-have-midi2` has no native counterpart (no SDK macro to
set).

### General fixes (unmarked)

| Topic | Files under `src/` | Change |
| --- | --- | --- |
| `core/thread-override-no-tls` | `clap_proxy.{h,cpp}` | Main/audio-thread override counters use pthread keys on Apple, not `thread_local` (macOS allocated it on a new audio thread's first `process`; pluginval); the keys are deleted when the bundle unloads |
| `vst3/midi-proxy-params-hidden` | `detail/vst3/parameter.cpp` | IMidiMapping proxy parameters are hidden and not automatable (pluginval's discrete-state test; ~2000 host list entries) |
| `vst3/midi-mapping-bounds` | `wrapasvst3.cpp` | `getMidiControllerAssignment` answers only for channels with proxies; channel count capped at 16 |
| `vst3/poly-pressure-unknown-note` | `detail/vst3/process.cpp` | Poly pressure for no sounding note is dropped (was queued with its fields unset) |
| `vst3/note-expression-volume-scale` | `detail/vst3/process.cpp` | Inbound volume expression at the host's level (was 12 dB low) |
| `vst3/midi-controller-every-point` | `detail/vst3/process.cpp` | Every queued point of an IMidiMapping proxy becomes MIDI at its offset, with the SDK's discrete conversion (0.5 is CC 64) |
| `vst3/process-context-requirements` | `wrapasvst3.{h,cpp}`, `detail/vst3/process.cpp` | `getProcessContextRequirements` asks for the transport (was 0); `steady_time` from `continousTimeSamples` |
| `vst3/tail-change-no-restart` | `wrapasvst3.cpp` | A tail change sends no `restartComponent` (it restarted the plugin, from the audio thread) |
| `vst3/param-rescan-utf8-names` | `wrapasvst3.cpp` | Rescanned names converted as UTF-8; the short title follows |
| `vst3/idle-while-inactive` | `wrapasvst3.cpp` | The idle timer runs from `initialize` to `terminate`, not only while active (an inactive plugin's parameter flush, `on_main_thread` and timers never ran, so an editor's drag reached the host as nothing); an editor's edit sets the controller's value before `performEdit` (`getParamNormalized` answered the old one) |
| `vst3/preset-list-wait` | `wrapasvst3.cpp` | The program list waits up to 1 s for the preset crawl, as AUv2 does |
| `vst3/context-menu-popup` | `wrapasvst3.cpp` | `context_menu_popup` through `IComponentHandler3::createContextMenu` while an editor is open |
| `vst3/note-expression-out` | `detail/vst3/process.{h,cpp}` | Outbound note expressions as VST3 note expression values (pressure as poly pressure), with wrapper note IDs for notes sent without one |
| `vst3/midi2-out` | `detail/vst3/process.cpp` | Outbound MIDI 2.0 scaled to MIDI 1.0 events |
| `vst3/factory-thread-safe` | `wrapasvst3_entry.cpp` | `GetPluginFactory` builds the library, factory and class list under a lock (concurrent first calls could build two factories and race on the class list); the SDK's singleton lock is created while the image loads (concurrent first instances registered a singleton twice, and static destruction crashed releasing it again) |
| `vst3/hidden-params-not-automatable` | `detail/vst3/parameter.cpp` | Hidden and read-only parameters don't get `kCanAutomate` (the SDK: `kIsHidden` implies it isn't set) |
| `vst3/silence-unrendered-block` | `detail/vst3/process.{h,cpp}` | A block the plugin can't render (fewer busses or other channel counts than declared) leaves silence in the host's outputs, not what they held |
| `vst3/null-channels` | `detail/vst3/process.{h,cpp}`, `wrapasvst3.{h,cpp}` | A channel the host passes as null (a switched-off bus arrives with its channel count and null channels) reaches the plugin as scratch: zeroed and constant for an input, discarded for an output. CLAP has no null channels, and the plugin refused the block |
| `vst3/aliased-inputs` | `detail/vst3/process.{h,cpp}` | An input channel on an output channel's memory other than its in-place partner (a host rendering in one buffer, past a switched-off bus) is copied to the port's scratch before the plugin runs. CLAP pairs an input with its in-place partner only, and the plugin refused the block |
| `os/idle-list-lock` | `detail/os/windows.cpp`, `detail/os/macos.mm` | The list of instances the idle timer ticks is locked across each pass, as on Linux, and an instance detached during a pass is cleared from it and dropped when the pass ends; macOS stops its timer when that leaves the list empty. Instances made and destroyed on other threads than the timer's raced the unlocked list (access violations in Windows hosting tests) |
| `vst3/ambisonic-orders-4-to-7` | `detail/vst3/channelmap.cpp` | Speaker arrangements for ambisonic orders 4 to 7 |
| `host/audio-ports` | `clap_proxy.{h,cpp}`, `wrapasvst3.{h,cpp}` | Host side of `clap.audio-ports`; VST3 rebuilds its busses on a rescan (`kIoChanged`, names alone `kIoTitlesChanged`), a rescan from inside `deactivate` applied after it |
| `vst3/bus-sets` | `clap_proxy.{h,cpp}`, `wrapasvst3.{h,cpp}` | Every bus of the largest audio-ports-config set is a VST3 bus, matched by port id, the added ones not `kDefaultActive`; null buffers for inactive busses |
| `auv2/midi-out-port-index`, `auv2/midi-out-sample-offset` | `wrapasauv2.cpp`, `detail/auv2/auv2_base_classes.h` | MIDI out finds its port by index, not id; packets carry each event's sample offset |
| `auv2/ausdk-have-midi2` | `detail/auv2/auv2_base_classes.h` | `AUSDK_MIDI2_AVAILABLE` from the SDK's `AUSDK_HAVE_MIDI2` |
| `auv2/tail-change-from-idle` | `wrapasauv2.cpp`, `detail/auv2/auv2_base_classes.h` | A tail change is announced from the idle timer, not the audio thread |
| `auv2/readonly-params-are-meters` | `wrapasauv2.cpp`, `detail/auv2/parameter.cpp` | Read-only parameters are `MeterReadOnly`, their values sent from the idle timer |
| `auv2/bend-pressure-stay-midi` | `detail/auv2/process.{h,cpp}` | Pitch bend and pressure stay MIDI for a plugin that reads MIDI |
| `auv2/supports-mpe` | `wrapasauv2.cpp` | `kAudioUnitProperty_SupportsMPE` from the MIDI-MPE dialect |
| `auv2/bus-count` | `wrapasauv2.cpp`, `detail/auv2/auv2_base_classes.h` | Writable element count selects a bus set (`BusCountWritable`/`SetBusCount`); port rescans reach the host; LIST rescans only while uninitialized; a rescan from inside `Cleanup` applied after it; re-entrant rescans dropped |
| `auv2/channel-layout-tags`, `auv2/wide-layout-probe` | `wrapasauv2.cpp`, `detail/auv2/*`, `detail/shared/coreaudio_channellayout.*`, `detail/auv3/auv3_channellayout.*`, `cmake/wrap_auv*.cmake` | Channel layout tags, a writable AudioChannelLayout, the 7.1-family channel order, LCRS/6.0/6.1; the probe asks for every width from 9 to 64 channels (surround past 7.1, ambisonics, discrete) and two layouts of one width, and describes a scope without a main port by its first (an instrument's audio input, element 0), verifies the tag order and restores the original layout |
| `standalone/transport`, `standalone/launch-options`, `standalone/no-audio` | `detail/standalone/*`, `wrapasstandalone.cpp` | A transport (120 bpm 4/4, playing); `--tempo`, `--timesig`, `--stopped`, `--sample-rate`, `--period-size`, `--audio-api`, `--input-device`, `--output-device`, `--midi-input`/`--midi-output` (hot-plugged ports included), `--dpi-scale`, Linux JACK connections; `--no-audio` |
| `aax/midi-node-guard`, `aax/port-routing` | `detail/aax/*` | MIDI only through described nodes; only the main ports meet the stems, others read silence and write scratch |
| `aax/sidechain`, `aax/surround-stems`, `aax/aux-outputs`, `aax/meters`, `aax/audiosuite-pagetable-transport` | `include/clapwrapper/aax.h`, `detail/aax/*` | Side-chain, surround stems in the plugin's channel order, mono/stereo aux outputs, host meters, AudioSuite, page tables and `ObservesTransportState`, all through the new `clap.plugin-factory-aax-extensions/1` factory (the info structs keep upstream's ABI); stem formats are the SDK's own values (`CLAP_AAX_STEM_*`) |

### Inherited (unmarked, as they came)

| Files under `src/` | Change |
| --- | --- |
| `include/clapwrapper/wrac.h`, `detail/clap/fsutil.{h,cpp}`, `wrapasvst3*.cpp`, `wrapasauv2.cpp`, `detail/aax/wrapper.cpp` | `com.novonotes.wrac.plugin-main-thread-hook/0` (attach/detach around plugin creation) and `com.novonotes.wrac.au-host-identifier/1` (`kAudioUnitProperty_AUHostIdentifier` written late) |
| `detail/aax/{wrapper,process,parameter}.*` | AAX master bypass (CLAP bypass parameter on the SDK's bypass ID, or wrapper bypass); restart of the plugin underneath the instance from the idle timer, the render outputting silence meanwhile; latency published once; text conversions normalized; null-safe display delegate |
| `detail/auv2/{process,parameter}.*`, `wrapasauv2.cpp` | Parameter edits queued during a state recall are kept back from the load and survive it, and those made before it are dropped once it succeeds, active or not; a restore announces the present preset only when it changes it, and after the load; an unnamed parameter gets a name; the bypass property notifies parameter listeners; `SupportedNumChannels` from the main busses only |
| `detail/auv2/wrappedview.asinclude.mm`, `auv2_shared.h`, `wrapasauv2.cpp` | The CLAP GUI lives as long as the Cocoa view: a view detached from its window keeps it, `Cleanup` doesn't destroy it, a replacement view reuses it, a stale view's destroy is ignored |
| `wrapasvst3.{h,cpp}`, `detail/vst3/process.{h,cpp}`, `detail/vst3/categories.cpp` | 64-bit processing when every port supports it; `setComponentState`/`setEditorState`/`getEditorState` route to the state; latency remembered across deactivation (Studio Pro offline render); a restart asked for from inside `setActive` or the idle tick's own work goes to the host from the next idle tick, after the main-thread lock is released (pluginval's `prepareToPlay` holds the lock its `kIoChanged` answer takes, and hung; on macOS its bus listing holds that lock while `activateBus` waits for the main-thread lock, and an idle tick restarting with it held hung); `setActive` takes the main-thread lock, as `setupProcessing` and `activateBus` do (the Linux idle thread ran `on_main_thread` beside an `activate`, which Nova refuses); `gui_request_resize` direct without a main-thread id (Audacity); note effects are `Fx`; MIDI output to the VST3 event bus of its CLAP port |
| `detail/standalone/*` | `CLAP_WRAPPER_STANDALONE_ALLOW_AUDIO_INPUT` (no microphone request without physical input) |

### Nova-only (`[Freqlab Nova]`)

| Files | Change | Why |
| --- | --- | --- |
| `include/clapwrapper/nova.h`, `src/clap_proxy.{h,cpp}` | Plugin extensions `com.freqlab.nova.param-short-names/1`, `param-roles/1`, `audio-ports-default-active/1`, `automation-state/1`, `vst3-param-remap/1`, `param-info/1`, `response-curve/1`, `param-at-point/1`, `param-release-order/1`, `au-param-unit/1`, `midi-mapping/1`, `midi-learn/1`, `keyswitches/1`, `midnam/1`, `user-preset-file/1`, `audio-workgroup/1`, `transport-context/1`; host extensions `com.freqlab.nova.host-param-control-click/1`, offered when the wrapper's `IHost::nova_takes_param_control_clicks` says so, and `host-midi-mapping/1`; the host side of `clap.note-name`; the plugin's `clap.remote-controls` and `clap.note-name` read | What VST3/AU/AAX ask of a plugin and CLAP cannot carry; answered by `crates/nova_clap_adapter` |
| `src/wrapasauv2.cpp`, `src/detail/auv2/{auv2_base_classes.h,parameter.{h,cpp},nova_properties.asinclude.cpp}` | Units, display curves and custom unit names; `ExpertMode` for hidden and generic-UI-hidden parameters; `ParameterIDName` from the short names; the release order with hidden placeholders that drop their values; `ParameterValueFromString`; `AllParameterMIDIMappings`, `Add`/`RemoveParameterMIDIMapping` and `HotMapParameterMIDIMapping`; `MIDIXMLNames`; `ContextName` to the plugin's track info; `RenderContextObserver`; `.aupreset` files that name a user preset (`nova-preset`) | What Nova's own AU backend reports, so the wrapper build shows hosts the same plugin |
| `src/wrapasvst3{.h,.cpp,_entry.cpp}`, `src/detail/vst3/{nova_controller.cpp,process.{h,cpp},parameter.cpp}`, `cmake/wrap_vst3.cmake` | `IMidiMapping` from the plugin's own map before the proxies, `IMidiLearn`, `IKeyswitchController`, `IXmlRepresentationController` from the remote pages, pitch names from `clap.note-name` (re-read on its `changed`), `kIsWrapAround` for periodic parameters, the process context's chord, scale, timecode, system time and MIDI clock (`transport-context`, with the context requirements that ask for them), gain reduction clamped to 0 dB or below | What Nova's own VST3 backend answers |
| `include/clapwrapper/aax.h`, `src/detail/aax/{wrapper.{h,cpp},process.cpp,util.h,plugview.cpp}` | `clap.plugin-aax-processing/1` (`Constraint_AlwaysProcess`, `LatencyContribution`) and the effect's own property map; automation released by a packet `GenerateCoefficients` posts to `mCurrentStateNum` (a value no packet releases goes after 16384 frames); at most 2048 steps, 2048 for continuous parameters; the transport read at the block's timeline sample (selection start while stopped), beats from ticks, bars in the time signature's beat unit, loop bounds from ticks, the play flag from its value, flags reset each block; offline render mode for bounces and AudioSuite passes; the track name; SysEx input assembled from 4-byte packets; MIDI timestamps clamped into the block; on Windows, `set_scale` from the host window's DPI | What Nova's own AAX backend does; Pro Tools sends automation early, the AAX Validator fails more than 2048 steps |
| `src/detail/vst3/plugview.{h,cpp}` | `IParameterFinder` from `param-at-point`; `attached()` before `getSize()` starts from the plugin's size, and stores the adjusted size without upstream's extra pixel | Cubase Quick Controls and control-surface learn ask the view for the parameter under the mouse; a view attached first opened at the plugin's minimum size (`checkParameterFinder`, `checkEditorSizeOnAttach`) |
| `src/detail/auv2/wrappedview.asinclude.mm` | `-setFrame:` and `-setFrameSize:` from the host take the nearest size `gui.adjust_size` allows | AU hosts resize the view without asking (`au_wrapper.cpp` `checkEditorResize`) |
| `src/wrapasvst3.{h,cpp}` | Short titles (8 characters) from short names, also on rescan; `IParameterFunctionName` from roles; `IAutomationState` kept and forwarded; `IRemapParamID`; default-inactive buses without `kDefaultActive` | What VST3 hosts read from a plugin that offers it, as other frameworks' VST3 wrappers do |
| `src/wrapasvst3.{h,cpp}` | A title change (`kParamTitlesChanged`) the plugin asks for during `setState` is sent from the next idle tick, with the values; the rest at once | Ableton Live ignores title changes from inside `setState`, so parameters named after the plugin's state (`Dsp::param_name`) kept their old names after a project load. The native backend's `quirks::titles_wait_for_the_state_load` does the same |
| `src/detail/aax/wrapper.{h,cpp}`, `process.cpp` | Names of a length from the short names first; `SetOrientation` from `param-info`; `GetCurveData`/`GetCurveDataDisplayRange` from `response-curve`; gain-reduction meters read the distance from the parameter's default; control clicks to `AAX_IViewContainer::HandleParameterMouseDown` and `HandleParameterMouseUp` with the host's modifiers | What Pro Tools asks of a plugin, answered as other frameworks' AAX wrappers do; plugin.toml's meter rule |
| `src/wrapasauv2.cpp`, `src/detail/auv2/parameter.h` | `kAudioUnitParameterFlag_IsGlobalMeta` from `param-info`; the destructor waits for the main thread only while an editor is open | A parameter that changes others is flagged for the host, as other frameworks' AU wrappers do; upstream 0.18 waited for the main thread on every off-main dispose, which deadlocks a host whose main thread waits for the disposing thread (a general fix) |
| `src/wrapasauv2.cpp` (`ValidFormat`) | Stream formats other than Float32 (non-interleaved, or mono) are refused | The plugin is handed `data32` pointers whatever the format, so a host that chose Float64 got its samples read and written as floats; a host refused Float64 converts at its end |
| `src/wrapasauv2.cpp`, `src/detail/auv2/auv2_base_classes.h` (tail) | `SupportsTail` is true: `kAudioUnitProperty_TailTime` reports the plugin's tail, 0 without one, infinity for CLAP's infinite tail | Upstream left the property unsupported, so AU hosts saw no tail at all |
| `src/detail/shared/fixedqueue.h` | Slots are left uninitialized rather than zero-filled | The VST3 and AUv2 UI queues (8192 events) zero-filled about 450 KiB per instance at construction, which was most of what a VST3 instance cost over the CLAP one. A general fix |
| `src/detail/standalone/{entry.cpp,standalone_host.h,standalone_host_audio.cpp}` | `--report-param <name>`: with `--no-audio`, about a second in, prints blocks processed, the transport and the named parameters | How `standalone_smoke` reads what the plugin received |
| `CMakeLists.txt` (the builder's own) | `CLAP_WRAPPER_BUILDER_NATIVE_LIBS`: the final link names the native libraries and frameworks rustc reports for the plugin's static library | A Rust staticlib doesn't carry what its crates link |
| `CMakeLists.txt` | `CLAP_WRAPPER_BUILDER_LINK_WEBVIEW` (default on) links AppKit and WebKit on macOS, with `-dead_strip_dylibs` | A plugin without an editor loads no WebKit; one with an editor loads it when the editor first opens, not at a scan or a headless render |
| `CMakeLists.txt` | The generated entry source declares `get_clap_entry()` as returning the address of `clap_entry` as an integer | It is how `nova_clap_adapter` exports it; called through a struct-returning prototype it was undefined behaviour |
| `CMakeLists.txt` | macOS release builds export only the entry points hosts look up, plus `clap_entry` (`-exported_symbols_list` per format) | Every Rust and C++ symbol was exported, so two plugins in one host could bind each other's code |
| `CMakeLists.txt` | AAX page tables (`CLAP_WRAPPER_BUILDER_PRODUCT_<N>_AAX_PAGE_TABLE`) are copied into the bundle's `Resources` | Where Pro Tools looks for `AAX_eResourceType_PageTable` |
| `CMakeLists.txt` | Windows links the compiled resource files Nova writes (`CLAP_WRAPPER_BUILDER_WINDOWS_RESOURCE`, `CLAP_WRAPPER_BUILDER_PRODUCT_<N>_WINDOWS_RESOURCE`) into the plugin binaries and the standalone apps | Version information in each binary, and the app's icon |
| `CMakeLists.txt` | `CLAP_WRAPPER_BUILDER_WINDOWS_SYMBOLS`: MSVC release binaries are linked with a PDB (`/Z7`, `/DEBUG` with `/OPT:REF` and `/OPT:ICF`), staged beside each as `<file name>.pdb` | `nova bundle --symbols` keeps the symbols of the wrapper-built VST3, AAX and standalone apps for crash reports |

### Dropped for upstream's own fix

- The AU saved-state preset name (upstream #631), `IPrefetchableSupport` (upstream #627; now
  offered only to a plugin with CLAP's render extension), and VST3 raw MIDI and SysEx out
  (upstream #630 and the SysEx pool #637; Nova's note-expression output sits on upstream's).
- The inherited AU values-only rescan, mark_dirty-during-gesture hold, loop start and beat-0 fixes,
  AAX continuous step count (now upstream's #641) and the "IMidiMapping only with parameters"
  guard (upstream #634 sets the proxies up for a plugin without parameters).
- The inherited VST3 system-message MIDI out (clock, song position, ...): upstream's MIDI out drops
  them. The Japanese copies of upstream's READMEs.
- The `IPlugInterfaceSupport` query: nothing read the answer.

Also in 0.18.0 and relied on: AU state before `Initialize` (#642), AU `Reset` reaching the
plugin (#614), offline render through `clap.render` (#640), the editor destroyed on the main
thread (#628), fewer VST3 busses than declared (#621), a null VST3 `initialize` context
(a10964c), failed plugin init reported (#625).

### Tests (`clap_wrapper_builder/tests`, `cargo xtask test-wrapper`)

| File | Covers |
| --- | --- |
| `au_state_recall.cpp` | Runs against the wrapper AU and the native one, as do the three below. Recall vs queued edits; a restore announces the present preset only when it changes it, after the load; a state restored before `AudioUnitInitialize` (Logic's order) keeps its parameters; input bus only when the AU has one |
| `au_latency_restart.cpp` | Latency restarts; `AudioUnitReset` clears the plugin's delay line (Latency Probe); skips instruments |
| `au_channel_layouts.cpp` | Layout tags and the channel order, LCRS, 6.0 and 6.1 |
| `au_wrapper.cpp`, `au_view_mac.mm` | MIDI out with offsets on both callbacks, host-callback tempo, SupportsMPE, CocoaUI, the Cocoa view resized by the host past the plugin's limits (offscreen), clumps, bus sets, plugin-picked bus sets, the meta flag, MPE and MIDI 2.0 input |
| `vst3_wrapper.cpp` | Runs against the wrapper VST3 and the native one (a separate controller is created and connected as hosts do). Interfaces, short titles, function names, IMidiMapping, controllers and program changes reaching the plugin, note expression in and out, pitch bend, MIDI/SysEx out, preset load reaching the host, track info, bus sets (their `kIoChanged` from the next idle tick, not from inside `setActive`), `process()` with fewer busses than declared with switched-off busses' null channels, and with an input bus on another bus's output memory (Ducker side-chain, Synth Dry Out), IRemapParamID, IParameterFinder with the editor open offscreen (`test_view_mac.mm`; a hidden window on Windows), a view attached before `getSize`; builds on macOS too |
| `standalone_smoke.cpp` | Launch, then `--no-audio` with launch flags and `--report-param` |
| `standalone_device_lookup.cpp` | A saved audio device is found by its stable ID, then the name an older build saved, then the display name, among devices with channels in the direction asked for |
| `vst3_latency_cache/main.cpp` | Latency asked for after a switch to offline mode and before reactivation (Studio Pro's order), and latency changes with the plugin's state |

wxp's own changes are marked `[Freqlab Nova]` in place; besides the IPC origin allowlist,
navigation handler and keyboard routing they are: content-process recovery that hands an
exhausted reload budget to the owner, the WebView2 browser-exit and creation-failure hooks,
`with_external_drops`, `with_ephemeral_storage` (a non-persistent WebKit data store),
back/forward gestures off, `custom_scheme_origin` (the one per-OS origin rule, also used by
the channel script instead of user-agent sniffing), a public `PageLoadMonitor`, and
`WxpWebView::detach` and `attach` on macOS (over wry's `detach_child` and `attach_child`),
and file drags: `set_external_drops` and `start_file_drag` on macOS and Windows,
`with_drag_drop_handler` on macOS and `with_message_files_handler` on Windows.

wxp's `with_serve_zip` and `with_serve_dir` are removed (Nova serves its bundle through
`with_custom_scheme` and nova_webview's asset server), and with them the `zip` and
`mime_guess` dependencies; the unused Windows `directories` dependency is gone too. wxp is
marked `publish = false`.

## Linux patches

Each is marked `[Freqlab Nova]`.

| File | Change | Why |
| --- | --- | --- |
| `run_loop/src/platform/linux/mod.rs`, `run_loop/Cargo.toml` | A host-driven backend (an eventfd and a timer list, no GLib or GTK) replaces wxp's GLib one; `RunLoopLocal::dispatch` and `wake_fd` (Linux only, `run_loop/src/run_loop.rs`) let the embedder drive it | wxp's backend initialised GTK on "the first thread that touched the library" and assumed something pumps the GLib default context, which Bitwig, Renoise and clap-wrapper's standalone don't, and GTK in a GTK2 host (Ardour) breaks it; Nova drives the loop from CLAP timer-support and posix-fd-support |
| `run_loop/src/util/mod.rs` | `get_timestamp_suffix` only on macOS and Windows | Only their backends use it |
| `run_loop_test_utils/src/lib.rs` | `run_gui_tests` skips on Linux | wxp's in-process WebView tests need a GTK loop; Nova's Linux editor runs out of process |
| `host_window/src/linux.rs` | Xlib's constant names allowed, an unused atom and import removed, C string literals | Clippy with `-D warnings` on Linux |
| `wxp/src/builder.rs` | `with_external_drops` allows its unused `mut` on Linux | As above |
| `wxp/Cargo.toml`, `wxp/src/lib.rs` and every module that names wry | A `webview` feature (default on) owns the wry dependency and the in-process WebView (builder, `WxpWebView`, `WebContext`, the channel and IPC protocol hooks); without it wxp is the command, channel and keyboard-routing layer. `Rect` and the `dpi` and `raw_window_handle` re-exports come from their own crates | On Linux the WebView runs in a helper process and the plugin must link no GTK or WebKit, while its commands, channels and routing stay in the plugin. Nova's crates ask for `webview` only off Linux; the examples and wxp's own tests require it |
| `wxp/src/webview.rs` | `WebViewDispatch` posts to a wry WebView or to a `RemoteWebView` (`WebViewDispatch::remote`), as a `WebViewOperation` | The plugin's commands and channels answer a page in another process through the same handle |
| `wxp/src/wxp_command/setup.rs`, `handler.rs`, `wxp_channel/internals.rs`, `initialization.rs` | `receive_ipc`, a public `set_webview`, `respond_to_channel_fetch` (with `CHANNEL_SCHEME` and `CHANNEL_ID_HEADER`) and `initialization_script`: what wxp's builder did for its own WebView, callable for one built elsewhere | The helper relays the page's IPC and channel fetches; the plugin answers them with wxp's own code |
| `wxp/src/keyboard.rs` | The routing types are `Serialize`/`Deserialize`; `KeyboardRouting::key_event_destination` and `accelerator_destination`, `KeyboardChord::matches` and `KeyboardModifiers::held` decide a key without wry | The helper applies the plugin's routing itself on X11 |
| `clap_wrapper_builder/CMakeLists.txt` | On Linux the wrappers link `pthread;dl;m;rt` instead of webkit2gtk, GTK and GDK | Plugins link no GTK or WebKit, so a host without them can load and scan them |
| `clap_wrapper_builder/clap-wrapper/src/detail/os/linux.cpp` | `LinuxHelper`'s destructor stops and joins the idle thread (detaches it if the process ends on that thread) | A host that ends without `ModuleExit` destroyed the thread joinable at static destruction, and `std::terminate` aborted it after its work was done (`nova_plugin_host`'s VST3 tests ended in SIGABRT) |
| `clap_wrapper_builder/CMakeLists.txt` | Linux release VST3s get a version script exporting only `GetPluginFactory`, `ModuleEntry`, `ModuleExit` and `clap_entry`, and link libstdc++ and libgcc statically | Without it the `.so` exported every C++ symbol and bound to whichever libstdc++ the host loaded first; macOS has had the same export list (`-exported_symbols_list`) |

## Toolchain updates

Each is marked `[Freqlab Nova]`.

| File | Change | Why |
| --- | --- | --- |
| `run_loop/src/platform/darwin/mod.rs`, `win32/mod.rs`, `android/mod.rs` | `std::mem::take` instead of draining the callbacks into a new vector | Clippy 1.101's `drain_collect` |
| `run_loop_timer/Cargo.toml` | `[lints.cargo] missing_lints_inheritance = "allow"` | Cargo 1.101 warns when a workspace member doesn't inherit `[workspace.lints]`; vendored code keeps its own lints |
| `run_loop/tests/task_test.rs` | The aborted task's handle is pinned with `pin!` rather than `Box::pin` | Clippy 1.101's `box_pin_local` |
| `host_window/Cargo.toml` | The unused `core-graphics` and `foreign-types` dependencies are removed | Cargo 1.101's `unused_dependencies` |
