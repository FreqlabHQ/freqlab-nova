# Contributing

Freqlab Nova is developed in the open, but **outside pull requests are not accepted**.
Pull requests from people outside the project will be closed without review.

You're welcome to:

- read, fork and use the code under the terms of the MIT or Apache-2.0 license, and
- open an issue to report a bug, if issues are enabled on the repository.

## Checks

`cargo xtask ci` runs the checks CI runs on a push: formatting, the file-length limit (no
Rust, C, C++ or Objective-C source over 1,000 lines, unless its crate's `quality.toml`
says why), the minimum Rust version, unused dependencies, clippy, tests, rustdoc, the
feature and WebAssembly builds, plugin hosting without VST3, and the UI packages'
typecheck, lint, formatting and unit tests. Run it before every commit.

```sh
cargo xtask ci                          # every step
cargo xtask ci --list                   # the steps
cargo xtask ci --only fmt,clippy        # some steps
cargo xtask ci --skip tests             # all but some
cargo xtask ci --exclude-test vst3,au   # the tests step without these test binaries
```

The UI steps need the Node version in `.nvmrc`, which CI uses too (`nvm use`); the
packages' unit tests don't run on Node 20.

Each step prints `ok`, `FAIL` or `skip`. A failed step prints the lines that say what
failed and keeps its full output in `ci/<step>.log` in the cargo target folder;
`--verbose` shows everything as it runs.

The steps are defined once, in `xtask/src/ci/steps.rs`. `.github/workflows/ci.yml` calls
them by name, the workspace's members are globs (`crates/*`, `examples/*/src-plugin`) and
package lists come from `cargo metadata`, so a new crate is built, formatted, linted,
tested and documented without being added to a list. Tests in `xtask` fail if the
workflow and the steps disagree, if a crate has no row in ARCHITECTURE.md, if the API page
and the public crates differ, or if a file in `docs/` is not a site page.

Three steps depend on the machine: `clippy-asio` runs on Windows only; `clippy-windows`
(elsewhere) checks what compiles for `x86_64-pc-windows-msvc` without a Windows C++
compiler, once `rustup target add x86_64-pc-windows-msvc` has installed the target; and
`docs-rs` documents the crates with `[package.metadata.docs.rs]` the way docs.rs would
(nightly, `--cfg docsrs`), once `rustup toolchain install nightly` has. The `machete` step
needs `cargo install cargo-machete@0.9.2 --locked`.

CI also builds every plugin and runs the format validators, the browser tests, Miri, loom
and `cargo deny`. Those aren't part of `cargo xtask ci`; the workflow file has the
commands. Pull requests and pushes to `main` run the fast lane, everything but the macOS
and Windows plugin builds, their validators and the native backends. Those run nightly on
`main`, by hand (`gh workflow run ci.yml --ref <branch>`), and on a pull request labelled
`full-ci`. Other branch pushes run nothing.

## Lints

Lints are set once, in `[workspace.lints]` in the root `Cargo.toml`, and every crate
inherits them. CI denies warnings.

Code outside tests doesn't `unwrap`: it returns the error, or calls `expect("why it can't
fail")` under a scoped `#[expect(clippy::expect_used, reason = "...")]`. A program that
prints (a command-line tool, an example, a benchmark) says so with a scoped `#[expect]`
on `clippy::print_stdout` or `clippy::print_stderr`. Tests may unwrap, expect and print:
`clippy.toml` exempts `#[test]` functions and `#[cfg(test)]` modules, and the rest of
test code (an integration test's helpers, a shared `tests/` module, a test with its own
`main`, a benchmark) says so at its top with a reason.

To silence a lint at one place, use `#[expect(lint, reason = "...")]` rather than
`#[allow]`: the compiler says when the expectation is no longer needed. `#[allow]` is for
a case that differs by platform or feature, where an expectation would go unmet on one of
them. Either way the reason is required (`clippy::allow_attributes_without_reason`).
A crate with no `unsafe` says so with `#![forbid(unsafe_code)]` at the top of its
`lib.rs`. Every `unsafe` block has a `// SAFETY:` comment, except in the hosting tests'
hand-written plugins.

Modules are `foo.rs` beside `foo/`, never `foo/mod.rs` (`clippy::mod_module_files`), and a
file is named for what it holds: no `util.rs`. A third-party crate that more than one
manifest names has its version in `[workspace.dependencies]`.

Every public item has a doc comment (`missing_docs`) saying what it does or guarantees:
the thread it runs on, whether it is real-time safe, units and ranges. A public function
that returns a `Result` says when it fails in an `# Errors` section, one that can panic
says when in `# Panics` (`clippy::missing_errors_doc`, `clippy::missing_panics_doc`), and
every public type implements `Debug` (`missing_debug_implementations`): derived, or
written by hand with `finish_non_exhaustive` where a field is a raw pointer, a closure, a
large buffer or a secret, which it leaves out.

TypeScript modules are kebab-case (`browser-transport.ts`), except a file named for the
React component it holds (`Knob.tsx`). Tests are vitest, in `test/` beside `src/`, named
for the module (`browser-transport.test.ts`) and type-checked with it.

## Public API

- **Errors are `#[non_exhaustive]`**, always.
- **An enum plugin code matches, or one that will gain members, is `#[non_exhaustive]`.**
  One that Nova's own backends translate (`ParamKind`, the event enums, `NoteExpression`)
  stays exhaustive, so a new variant fails each backend's build until it is handled, as
  does a set that is closed by definition (a direction, a byte order).
- **Structs that plugin or generated code builds with a literal stay exhaustive**
  (`PluginInfo`, `ParamSpec`, `Transport`); ones Nova builds and hands over
  (`DspContext`, `ProcessContext`) are `#[non_exhaustive]` with a constructor.
- **Every public type has `Debug`**: derived, or written by hand with a few telling
  fields and `finish_non_exhaustive()` when a field has none or would print a block of
  samples.
- **A default trait method that ignores its arguments** names them and discards them
  with `let _ = (a, b);`, so the documentation shows the names an implementor will use.

## Never commit

- The AAX SDK, the AAX Validator or DSH, or any PACE / iLok / Eden material.
- Signing credentials, certificates, provisioning profiles or notarisation keys.
- Secrets of any kind, including the contents of `.env`.

Paths to private SDKs and tools are read from a local `.env` (see `.env.example`), and
`.gitignore` covers the usual file names. Check `git status` before every commit anyway.
