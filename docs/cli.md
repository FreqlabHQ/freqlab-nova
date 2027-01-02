# The `nova` command

`nova` creates, runs, builds, validates and packages Nova plugins. It runs the same build
tasks as `cargo xtask`.

## Install

From your freqlab-nova checkout, at a release tag (see [setup.md](setup.md#install-nova)):

```sh
cargo install --path crates/nova_cli --locked
```

`nova` finds the checkout it was built from, which holds the templates, crates and
packages it needs. If you move the checkout, set `NOVA_HOME` to its new path.

## A new plugin

```sh
nova new tape-drive --vendor "Your Company"
nova new pulse-synth --kind instrument --ui r3f-hybrid --vendor "Your Company"
```

`nova new <dir>` creates the project, generates its bindings and runs `pnpm install`.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--kind` | `effect` | `effect`, `instrument` or `rack` (a plugin that hosts other plugins; its editor is always `dom`) |
| `--rack-variant` | `effect` | With `--kind rack`: `effect` (mono or stereo, with a sidechain), `surround` (any speaker or ambisonic layout) or `note-effect` (MIDI only, no audio) |
| `--ui` | `dom` | `dom` (HTML, CSS and SVG), `r3f-hybrid` (a 3D scene with DOM controls), `r3f-full` (controls in the scene), `native` (your own AppKit, Win32 or X11 view) or `none` (hosts show generic controls) |
| `--vendor` | `My Company` | Your company, used in the plugin ID and AU manufacturer code |
| `--name` | from the directory | The display name |
| `--id` | `com.<vendor>.<name>` | The reverse-DNS plugin ID |
| `--no-install` | | Skip `pnpm install`. The editor won't build until you run it |

A web project looks like this:

```text
tape-drive/
  Cargo.toml       workspace; depends on nova by path
  package.json     pnpm workspace root
  src-plugin/      plugin.toml, src/lib.rs (the DSP), tests/
  src-gui/         the editor, linked to Nova's packages in the checkout
```

Projects with `--ui native` or `--ui none` have no `src-gui/` or pnpm workspace, and
`nova new` doesn't install anything for them.

## Commands

| Command | What it does |
| --- | --- |
| `new <dir>` | Create a project (see above) |
| `dev` | Run the editor in a browser with mock parameters and signals. `--open` opens the browser. `--hot` also rebuilds the DSP on change (see [DSP hot reload](#dsp-hot-reload)) |
| `replay <file>` | Run the editor in a browser, replaying a recording. `--open` opens the browser |
| `build` | Build the plugin. With no `--target`, builds every format in plugin.toml this platform supports, plus the standalone app. See [build flags](#build-flags) |
| `validate` | Build, then run clap-validator, the VST3 validator, auval, pluginval and the AAX Validator (if `AAX_VALIDATOR_DSH_ARCHIVE` is set). Also checks that hosts see every factory preset |
| `install` | Build, then copy the plugin to where DAWs find it |
| `uninstall` | Remove the installed plugin |
| `codegen` | Regenerate `params.lock` and the editor bindings from plugin.toml |
| `launch` | Build and run the standalone app |
| `clean` | Remove build outputs |
| `check` | Regenerate bindings, run `cargo test` and typecheck the editor. Doesn't run the validators |
| `inspect` | Show the plugin as Nova reads plugin.toml: parameter IDs, ranges, defaults, groups, signals, buses, layouts and presets |
| `record` | Record signals and parameter changes from a running debug build (see [recording](#recording-and-replay)) |
| `render` | Render audio through the built CLAP plugin, offline (see [render](#render)) |
| `export <kind>...` | Write DAW preset files from the factory presets and remote pages (see [export](#export)) |
| `bundle` | Make release bundles and an installer (see [bundle](#bundle)) |
| `web` | Build a static web page that runs the plugin in a browser (see [web](#web)) |
| `doctor` | Check this machine's tools and the Nova checkout (its release, SDK submodules and packages), and print a fix for anything missing |
| `errors` | List the error codes |

Every command takes `--json` (see [JSON output](#json-output-and-error-codes)) and
`--project <dir>`, to act on a project other than the one around the current directory.

Commands that act on a plugin take `-p <package>` to pick one in a workspace with several.
This also works in the Nova repository: `nova validate -p nova_gain`.

### Build flags

`build`, `validate`, `install`, `uninstall`, `launch`, `clean` and `codegen` take these
flags, which are the same as `cargo xtask`'s:

| Flag | Commands | Meaning |
| --- | --- | --- |
| `-p, --package` | all | The plugin package. Defaults to the workspace's only one |
| `-a, --all` | all but `launch` | Every plugin package in the workspace |
| `-t, --target` | build, validate, install, uninstall | Formats, comma-separated: `clap`, `vst3`, `au`, `aax`, `lv2`. `build` also takes `standalone` and `auv3`. Only clap-wrapper builds need CMake |
| `--release` | build, validate, install, launch | An optimized, stripped build with the editor embedded. Debug builds load the editor from `nova dev` |
| `--symbols` | build | With `--release`, also write debug symbols beside each bundle for crash reports (`.dSYM`, `.debug` or the PDB) |
| `--backend fmt=native\|wrapper,...` | build, validate, install, launch | Override [`[build] backends`](plugin-toml.md#build) for `vst3`, `au`, `standalone` or `aax` |
| `--platform` | build | For `-t auv3`: `macos` (default), `ios` or `ios-simulator` |
| `--plugin-id` | build, launch | Only this plugin, for crates with several |
| `--features` | build | Cargo features for the plugin crate, comma-separated |
| `--clean` | build | Remove previous outputs first |
| `-s, --scope` | install, uninstall | For `install`: `default`, `user` or `system` (see [install folders](#install-folders)). For `uninstall`: `all` (default), `user` or `system` |
| `--dry-run` | build, validate, install, uninstall | Print what would run without running it |
| `--continue-on-error` | build, validate, install, uninstall | Keep going when one target fails |
| `--checks` | validate | `build-artifacts`, `external-validators` or both (default) |
| `--pluginval-strictness` | validate | pluginval levels to run, each separately. Default `5,10` |
| `--pluginval-rtcheck` | validate | pluginval's real-time checks: `enabled` (default), `relaxed` or `disabled`. macOS only |
| `--no-pluginval` | validate | Skip pluginval |
| `--skip-gui-tests` | validate | Skip validator tests that open the editor |

VST3, AU and the standalone app build with Nova's native backends unless plugin.toml or
`--backend` picks `wrapper`; AAX builds with clap-wrapper unless it picks `native`. Native
builds don't need CMake. Their bundles go to `nova/plugins/<profile>/native/`, next to the
wrapper builds. `-t auv3` builds the AUv3 app extension inside its container
app. It's never built by default and needs `"au"` in `formats`.

LV2 has only Nova's own backend. `-t lv2` builds `nova/plugins/<profile>/<slug>.lv2`: the
plugin's binary and the Turtle files describing it, written from plugin.toml and
params.lock. Each parameter is a control port in its own units, at an index that never
moves, so hosts keep automation across releases (see [`[ids] lv2_uri`](plugin-toml.md#ids)
and [`[build] lv2_bundle`](plugin-toml.md#build)). `validate` runs no LV2 validator yet,
and `bundle` leaves LV2 out of installers for now.

### Install folders

`install` puts each format in your own plug-in folders by default, and AAX in the system's,
the only place Pro Tools looks. On Windows the default is the system's folders for every
format (`%COMMONPROGRAMFILES%\CLAP`, `\VST3`): FL Studio scans CLAP only there, and
Steinberg calls the per-user VST3 folder one for development. Without administrator rights
`install` puts them in your own folders instead (`%LOCALAPPDATA%\Programs\Common`) and warns.
Run it from a terminal opened as administrator to reach every host, or pass
`--scope=user` to choose your own folders. On macOS, FL Studio also scans CLAP only in
`/Library/Audio/Plug-Ins/CLAP`: use `--scope=system` for it.

Logic and GarageBand cache an AU's buses and parameters by its version. `install` warns
when they changed since the last install but the version didn't: bump it, or use Logic's
Plug-in Manager › Reset & Rescan Selection.

LV2 installs to `~/.lv2` on Linux (`/usr/lib/lv2` system-wide), `~/Library/Audio/Plug-Ins/LV2`
on macOS (`/Library/Audio/Plug-Ins/LV2`), and `%APPDATA%\LV2` on Windows
(`%COMMONPROGRAMFILES%\LV2`), the folders LV2 hosts search. Hosts list a new plugin after
their next scan.

`validate` explains the auval failures it recognises. "a Meta Param Flag is NOT set"
means a parameter changes others: mark it `meta = true` (see
[plugin-toml.md](plugin-toml.md#param)).

### Render

```text
nova render (--input in.wav | --notes notes.json|song.mid) --out out.wav
            [--param key=value]... [--preset name] [--seconds N] [--release] [--no-build]
```

`render` runs audio through the plugin and writes a WAV file.

- `--input` is the audio for an effect. `--notes` is the notes for an instrument, as a
  MIDI file or JSON like `[{"time": 0.0, "key": 60, "velocity": 0.8, "length": 0.5}]`
  (times in seconds; `velocity` and `length` are optional).
- `--param` sets a parameter as you'd type it in a host: `cutoff=2kHz`, `gain=-6dB`,
  `mode=Warm`. Repeat it for each parameter.
- `--preset` loads a factory preset by name, or a `.novapreset` file.
- `--seconds` defaults to the input's length, or 4 seconds.
- `--release` renders the release build instead of the debug build.
- `--no-build` skips the rebuild. Otherwise `render` rebuilds the CLAP bundle first if
  it's missing or older than `src-plugin/`.

The result reports peak, RMS and DC levels, the parameter values used and the plugin's
read-only outputs.

### Export

```sh
nova export vst3,au,reaper --out presets/
```

`export` writes DAW files from the factory presets and `[[remote_page]]` tables. The
kinds are `vst3`, `au`, `reaper`, `ableton`, `nks`, `lv2` and `all`, repeated or
comma-separated. `lv2` writes a preset bundle (`<name>-presets.lv2`) that LV2 hosts find
in their LV2 folders beside the plugin; the plugin's own bundle already carries the same
presets.
`ableton` needs a template saved from Live, and fails with `template_missing` (and the
steps to make one) without it; `all` skips it instead. Output goes to
`<target>/nova-plugins/<project>/nova/export/<kind>/` unless you pass `--out`.

### Bundle

```sh
nova bundle
```

`bundle` makes release bundles of the formats in plugin.toml, leaving out any listed in
`development_only`. It adds third-party notices and an installer: a `.pkg` on macOS or an
Inno Setup installer on Windows. Bundles are signed when you've set up signing (see
[environment](#environment)).

| Flag | Meaning |
| --- | --- |
| `--native` | Build for this machine's architecture only. macOS builds universal binaries by default |
| `--no-installer` | Skip the installer |
| `--symbols` | Also keep the release binaries' debug symbols for crash reports (`.dSYM`, `.debug` or `.pdb`) in `<package>-<version>-symbols/` beside the bundle folder. Nothing there is installed or archived |
| `--export <kinds>` | Also write DAW preset files into the bundle's `presets/` folder, as `nova export` does. The installer puts the VST3 and AU ones in the system's preset folders, for the formats it installs; users' own presets there are left alone |

A plugin with `[resources] shared` gets its content copied to the bundle's `content/`
folder. The installer places it in the system's shared data folder (see
[plugin-toml.md](plugin-toml.md#resources)), and uninstalling removes only the files it
installed.

With `ship_standalone = true` in plugin.toml, each plugin's standalone app goes in the
bundle's `apps/` folder, universal on macOS like the plugins and signed the same way. On
macOS an app with `standalone_audio_input` is signed with the audio-input entitlement, so
it can hear its input under the hardened runtime. The installer puts the apps in
`/Applications` on macOS, and under Program Files with a Start menu entry on Windows. On
Linux, `install.sh` puts them in `~/.local/lib/<vendor>/<name>`, or
`/opt/<vendor>/<name>` with `--system`, with an entry in the applications menu. Each
app shows plugin.toml's `icon`.

On macOS, the backend that builds each format, native or wrapper, makes it universal. On
Windows, every binary carries version information: the name, vendor, version and
copyright, shown in Explorer's Properties > Details.

A Windows installer needs `iscc` on `PATH`, and the WebView2 bootstrapper if the plugin
has a web editor. If either is missing, `bundle` fails.

### Web

```sh
nova web --input demo.wav --serve
```

`web` builds a static page that runs the plugin in a browser, with the DSP compiled to
WebAssembly and the plugin's own editor. Output goes to `<target>/web/<package>` unless you
pass `--out`.

| Flag | Meaning |
| --- | --- |
| `--out <dir>` | The output folder. It's emptied first, so it must be empty or an earlier web build |
| `--input <file>` | Audio an effect plays through (WAV, MP3, OGG or FLAC) |
| `--serve` | Serve the page on `http://127.0.0.1:4173` until you stop it |
| `--wam` | Also package a WAM 2.0 module (`wam.js` and `descriptor.json`) |
| `--no-toolbar` | Leave out the input and MIDI toolbar |

### Environment

These are read from the environment. The project's `.env` file is only read for
`NOVA_AAX_SDK`, `AAX_SDK_ROOT`, `AAX_VALIDATOR_DSH_ARCHIVE`,
`AAX_VALIDATOR_TIMEOUT_SECS` and the five install folders.

| Variable | Meaning |
| --- | --- |
| `NOVA_HOME` | The freqlab-nova checkout, if you moved it |
| `CARGO_TARGET_DIR` | Respected, as is `build.target-dir` in `.cargo/config.toml` |
| `NOVA_CMAKE_GENERATOR` | The CMake generator, on Windows |
| `NOVA_WINDOWS_ARCH` | `x64` (default) or `arm64` |
| `NOVA_AAX_SDK`, `AAX_SDK_ROOT` | The AAX SDK |
| `AAX_VALIDATOR_DSH_ARCHIVE` | The AAX Validator, for `validate` |
| `AAX_VALIDATOR_TIMEOUT_SECS` | How long `validate` waits for the AAX Validator |
| `NOVA_CLAP_DIR`, `NOVA_VST3_DIR`, `NOVA_AU_DIR`, `NOVA_AAX_DIR`, `NOVA_LV2_DIR` | Where `install` puts that format when `--scope` isn't given, in place of the system's plug-in folder; `uninstall` looks there too. A relative path is from the project root |
| `NOVA_STANDALONE_ASIO` | `1` adds ASIO to the Windows standalone app |
| `NOVA_HOT_RELOAD` | `0` turns off DSP hot reload |
| `NOVA_WEBVIEW2_BOOTSTRAPPER` | For `bundle` on Windows with a web editor: the path to a local copy of the WebView2 bootstrapper, or `skip` to leave it out. By default it's downloaded |
| `NOVA_MACOS_SIGN_IDENTITY` | For `bundle` on macOS: the `codesign` identity for the bundles. Default: ad hoc |
| `NOVA_MACOS_INSTALLER_IDENTITY` | For `bundle` on macOS: the identity that signs the `.pkg`. Default: unsigned |
| `NOVA_NOTARY_PROFILE` | For `bundle` on macOS: an `xcrun notarytool` keychain profile, to notarize the `.pkg`. Needs both identities above |
| `NOVA_WINDOWS_SIGN_COMMAND` | For `bundle` on Windows: a command run on each binary and on the installer to sign it |
| `NOVA_PACE_WRAPTOOL`, `NOVA_PACE_ACCOUNT`, `NOVA_PACE_WCGUID` | For `bundle`: AAX signing with PACE's `wraptool` |
| `NOVA_PACE_SIGNID` | For `bundle` on Windows: the thumbprint of the certificate `wraptool` signs AAX with, from the Windows certificate store. Use this for a certificate on a token, an HSM or a cloud signing service |
| `NOVA_PACE_SIGNTOOL` | With `NOVA_PACE_SIGNID`: the `signtool.exe` `wraptool` runs, if it doesn't find one |
| `NOVA_PACE_KEYFILE`, `NOVA_PACE_KEYPASSWORD` | For `bundle` on Windows, instead of `NOVA_PACE_SIGNID`: a `.pfx` certificate and its password |
| `NOVA_PACE_EXTRA_SIGNING_OPTIONS` | For `bundle`: passed to `wraptool --extrasigningoptions`, for example `digest_sha256` |

`NOVA_WINDOWS_ARCH=arm64` needs `rustup target add aarch64-pc-windows-msvc` and Visual
Studio's ARM64 build tools. Output goes to an `arm64` folder next to the x64 build. AAX
has no Windows on Arm build.

## JSON output and error codes

With `--json`, stdout carries exactly one JSON document. Everything else, including the
output of cargo, pnpm and the validators, goes to stderr.

```json
{ "schema": "nova-cli/1", "command": "validate", "ok": false,
  "error": { "code": "validation_failed", "exit": 11, "message": "…" } }
```

On success, `ok` is true and `result` holds the command's data. On failure,
`error.details` lists what went wrong, most relevant first: compiler errors with their
file and line, failing tests, TypeScript errors, or the allocation checker's report.

`dev`, `replay` and `web --serve` print their document once the server is up, with its
`url` and `"running": true`, then keep running. If the server fails later, an error
document follows.

Codes and exit statuses keep their meaning; new ones may be added. `nova errors --json`
lists them.

| Exit | Code |
| --- | --- |
| 2 | `usage` |
| 3 | `nova_home_not_found` |
| 4 | `project_not_found` |
| 5 | `manifest_invalid` |
| 6 | `target_exists` |
| 7 | `tool_missing` |
| 10 | `build_failed` |
| 11 | `validation_failed` |
| 12 | `install_failed` |
| 13 | `codegen_failed` |
| 14 | `recording_invalid` |
| 15 | `render_failed` |
| 16 | `record_timeout` |
| 17 | `test_failed` |
| 18 | `typecheck_failed` |
| 19 | `rt_allocation` |
| 21 | `template_missing` |
| 22 | `template_invalid` |
| 30 | `io` |
| 70 | `internal` |

## Recording and replay

You can record what a plugin sends its editor while it runs in a DAW, then replay it in
the browser to work on the editor with real data.

```sh
nova install                 # install a debug build
# open the plugin in your DAW and play some audio
nova record --seconds 20     # writes src-gui/public/recordings/recording-<time>.json
nova replay src-gui/public/recordings/recording-<time>.json
```

`--seconds` defaults to 10 and can be up to 3600. `--out` sets the file to write. Only
debug builds can record. A sandboxed host, such as Logic running AUs out of process, may
not be reachable; load the plugin in process or use `nova launch` instead.

## DSP hot reload

A debug build can reload its DSP code when you rebuild it, while the host keeps running.

```sh
nova install                 # once: install a debug build
nova dev --hot               # editor in the browser, DSP rebuilt on every save
```

When the library changes, the plugin asks the host to restart it. The next time the host
activates it, the new DSP code runs with the same parameter values and plugin data. Until
the host restarts the plugin, the old DSP keeps playing. This has been tested in Nova's
CLAP test host, not in DAWs.

- If you built with `nova build --features a,b`, pass the same list:
  `nova dev --hot --features a,b`.
- CLAP, VST3 and AU builds reload. AAX and standalone builds don't; restart them.
- Only methods on your `Dsp` value use the new code, such as `process`, `reset` and
  `message`. `prepare_data`, `run_task` and `migrate_state` keep the code that was first
  loaded.
- Changes to plugin.toml, `params.lock` or Nova itself need a DAW restart. The plugin
  logs why it skipped the reload.
- Release builds don't include hot reload.
