# Setup

## Requirements

- Rust, at the version in `rust-toolchain.toml`. rustup installs it, along with the
  `wasm32-unknown-unknown` target that `nova web` uses.
- Node 22.12 or newer, and pnpm 10.
- CMake 3.21 or newer and a C++ toolchain: Xcode or its Command Line Tools on macOS,
  Visual Studio 2022 with the C++ build tools on Windows, GCC or Clang on Linux. Only
  clap-wrapper builds (AAX, or a format set to `"wrapper"`) and the VST3 validator need
  them.
- On Linux (beta), the development packages for GTK 3, WebKitGTK 4.1, X11 and the audio
  APIs. On Debian or Ubuntu:

  ```sh
  sudo apt install build-essential pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev \
    libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libx11-dev libx11-xcb-dev libxcb1-dev \
    libxkbcommon-dev libxdo-dev libasound2-dev libjack-jackd2-dev libpipewire-0.3-dev \
    libgtkmm-3.0-dev
  ```
- For AAX only (a preview in 0.1): your own AAX SDK, set with `NOVA_AAX_SDK` in the
  environment or the project's `.env`.
- For `nova validate`: clap-validator and pluginval. On macOS, auval is built in and the
  VST3 validator is built from the SDK.

`nova doctor` checks what's installed and tells you how to fix anything missing.

## Install `nova`

Nova is used from a checkout of its repository, at a release tag:

```sh
git clone --branch v0.1.0 --recurse-submodules https://github.com/FreqlabHQ/freqlab-nova
cd freqlab-nova
pnpm install
cargo install --path crates/nova_cli --locked
```

The submodules are the plugin SDKs the wrapper builds use. `nova` remembers the checkout
it was built from. If you move the checkout, set `NOVA_HOME` to its new path.

Projects that `nova new` makes depend on the checkout by path, its crates and its editor
packages alike, so they build against the Nova you installed. To update, check out a
newer tag, run `pnpm install`, and install `nova` again; `nova doctor` says when `nova`
and the checkout are different releases.

## Create a project

```sh
nova new tape-drive --vendor "Your Company"
cd tape-drive
```

This makes an effect with a React editor. Use `--kind instrument` for an instrument, and
`--ui` to pick another editor: `r3f-hybrid` or `r3f-full` for a 3D scene, `native` for a
native view, or `none` for no editor. [cli.md](cli.md#a-new-plugin) lists every option.

The project looks like this:

```text
tape-drive/
  Cargo.toml       the workspace
  package.json     the pnpm workspace
  src-plugin/      plugin.toml, src/lib.rs (the DSP), tests/
  src-gui/         the editor
```

`src-plugin/plugin.toml` holds the plugin's name, IDs, parameters and everything else
hosts see. Nova generates the Rust and TypeScript bindings from it.
[plugin-toml.md](plugin-toml.md) covers every field. Parameter IDs are recorded in
`src-plugin/params.lock`; commit it.

## Work on the editor

```sh
nova dev --open
```

This opens the editor in a browser, with mock parameters and signals, and reloads it as
you edit. Projects with a native editor or none don't have `src-gui/` and don't use
`nova dev`.

## Check, build and install

```sh
nova check        # regenerate bindings, run the tests, typecheck the editor
nova install      # build a debug plugin and install it where your DAW finds it
```

Open your DAW and load the plugin. Debug builds load the editor from the `nova dev`
server, so keep it running. Release builds (`--release`) embed the editor.

## Validate

```sh
nova validate
```

This builds the plugin and runs it through every validator installed: clap-validator,
the VST3 validator, auval and pluginval. Run it before you share a build.

## Debugging

- `nova launch` builds and runs the plugin as a standalone app. A debugger is easier to
  attach to it than to a DAW. Use headphones, since feedback is possible.
- `nova dev --hot` rebuilds the DSP when you save and swaps it into a running debug
  build. See [cli.md](cli.md#dsp-hot-reload).
- Debug builds write logs to `.log/` in the project. `.log/<plugin name> Latest.log` is
  always the newest one, so you can `tail -f` it.
- In a CLAP host, warnings and errors the plugin logs while the host calls it also go to
  the host's log, and so does a panic in the DSP.
- `nova record` captures what a running plugin sends its editor, and `nova replay` plays
  it back in the browser.

## ASIO on Windows

The Windows standalone app uses WASAPI. Set `NOVA_STANDALONE_ASIO=1` when you build to add
ASIO. ASIO is licensed by Steinberg, so shipping a standalone with it means signing
Steinberg's ASIO licence agreement or releasing under GPLv3. The plugin formats never
include ASIO.

## The standalone app on Linux

The Linux standalone app opens an X11 window (Xwayland on a Wayland desktop) with the same
menus as on Windows, drawn by the app. Its file dialogs are the desktop's `zenity` or
`kdialog`: install one to load and save states and presets. Without a display it runs
without a window, with its audio and MIDI, until Ctrl+C.

## Next steps

- [cookbook.md](cookbook.md): add parameters, meters, presets and more
- [plugin-toml.md](plugin-toml.md): every manifest field
- [cli.md](cli.md): every command and flag
- [modules.md](modules.md): which crate features to turn on
