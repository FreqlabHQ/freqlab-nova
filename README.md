# Freqlab Nova

A framework for building audio plugins with Rust DSP and web editors.

**Status: 0.1.0, the first release.** The API may change in later 0.x releases. AAX is a
preview.

You describe the plugin in a `plugin.toml`, write the DSP in Rust and, if you want one, an
editor in React. Nova generates the parameter code for both sides and builds CLAP, VST3,
AU, AUv3 and AAX plugins, plus a standalone app. The editor can also be a native view, or
you can leave it out.

Nova runs on macOS and Windows. Linux (X11) support is in beta. Nova doesn't build LV2
plugins; it hosts them, along with CLAP, VST3 and AU.

## Make a plugin

```sh
git clone --branch v0.1.0 --recurse-submodules https://github.com/FreqlabHQ/freqlab-nova
cd freqlab-nova && pnpm install && cargo install --path crates/nova_cli --locked
cd .. && nova new my-plugin --kind effect --ui dom --vendor "Your Company"
cd my-plugin && nova validate
```

`--ui` takes `dom`, `r3f-hybrid`, `r3f-full`, `native` or `none`.

Where to go next:

- [docs/setup.md](docs/setup.md): install Nova and build a first plugin
- [docs/cli.md](docs/cli.md): the `nova` command
- [docs/plugin-toml.md](docs/plugin-toml.md): every `plugin.toml` field
- [docs/cookbook.md](docs/cookbook.md): recipes for common plugin tasks
- [docs/modules.md](docs/modules.md): which crate and features to depend on

The docs also build as a site with live examples: run `pnpm --filter site build:all`, then
`pnpm --filter site preview`.

## Repository

```text
crates/      the nova_* crates (`nova` is the one you depend on)
packages/    the editor's TypeScript packages
templates/   what `nova new` copies
examples/    example plugins
vendor/      third-party code Nova patches
xtask/       build tasks and CI checks
docs/        guides and reference
tools/       benchmarks and other tooling
```

[ARCHITECTURE.md](ARCHITECTURE.md) explains how the crates fit together.

## Build from source

You need Rust (the version in `rust-toolchain.toml`), CMake, pnpm 10, the Node version in
`.nvmrc`, and Xcode on macOS.

```sh
git submodule update --init --recursive
pnpm install

cargo xtask build -p nova_gain --release --target clap,vst3,au
cargo xtask validate -p nova_gain --release --target clap,vst3,au
cargo xtask install -p nova_gain --release --target clap,vst3,au
```

`cargo xtask ci` runs the same checks as CI. See [CONTRIBUTING.md](CONTRIBUTING.md).
Outside pull requests aren't accepted.

## License

MIT or Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`. A few crates
are MIT only. `NOTICE` lists them, along with the third-party code.
