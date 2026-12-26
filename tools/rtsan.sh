#!/usr/bin/env bash
# Runs the in-process processing tests under RealtimeSanitizer (RTSan): every
# `nova_alloc_check::assert_no_alloc` scope (the processor's `process`, `flush_params`,
# `reset` and the other audio-thread callbacks) becomes a real-time context, so a lock,
# blocking syscall, sleep or file access inside it aborts with a stack trace, besides an
# allocation.
# Development only: it turns on `nova_alloc_check`'s `rtsan` feature for these tests, never
# for a plugin build.
#
#   RTSAN_LIB_PATH=/path/to/libclang_rt.rtsan_osx_dynamic.dylib tools/rtsan.sh [cargo test args]
#
# RTSAN_LIB_PATH is the RTSan runtime (LLVM 20 or newer), which rtsan-standalone links:
#   - macOS: Homebrew's LLVM ships it (`brew install llvm`), at
#     $(brew --prefix llvm)/lib/clang/<version>/lib/darwin/libclang_rt.rtsan_osx_dynamic.dylib
#   - Linux: an LLVM 20+ package's compiler-rt, libclang_rt.rtsan-x86_64.a (or -aarch64.a),
#     e.g. /usr/lib/llvm-20/lib/clang/20/lib/linux/ from apt.llvm.org, or a release of
#     https://github.com/realtime-sanitizer/rtsan-libs.
# Without it, rtsan-standalone's build script would clone llvm-project and build compiler-rt
# (or, with its default features, which Nova turns off, download a prebuilt one), so this
# script refuses to run.
#
# The native VST3, AU and AAX render paths aren't in these tests (they need a host to
# load the bundle): on macOS, `nova validate` runs pluginval with `--rtcheck enabled`,
# which is RTSan inside pluginval's process over the bundle's render calls.
#
# Build output goes to $NOVA_RTSAN_TARGET (default: target/rtsan); delete it afterwards.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
if [ -z "${RTSAN_LIB_PATH:-}" ] || [ ! -f "$RTSAN_LIB_PATH" ]; then
  echo "error: set RTSAN_LIB_PATH to the RTSan runtime library (see the top of $0)" >&2
  exit 2
fi
export RTSAN_ENABLE=1
export CARGO_TARGET_DIR="${NOVA_RTSAN_TARGET:-$root/target/rtsan}"
export CARGO_INCREMENTAL=0
# Abort at the first violation with its stack (halt_on_error=false lists them all instead).
export RTSAN_OPTIONS="${RTSAN_OPTIONS:-halt_on_error=true}"

cd "$root"
# The examples' test hosts drive process, flushes and resets with notes, automation and
# state loads, through the CLAP adapter and the core API alike.
args=(--features nova_alloc_check/rtsan -p nova_alloc_check -p nova_gain -p nova_synth
  -p nova_latency_probe)
cargo test --no-run "${args[@]}" "$@"
if [ "$(uname)" = Darwin ]; then
  # rtsan-standalone-sys's build script rewrites the runtime's install name in its copy,
  # which voids the copy's code signature, and macOS kills a process that loads it
  # (SIGKILL before any test runs). Sign the copy again, ad hoc.
  # Build scripts' output is in build/<package>/<hash>/out (build/<package>-<hash>/out
  # before Cargo 1.101's layout).
  for lib in "$CARGO_TARGET_DIR"/debug/build/rtsan-standalone-sys{/*,-*}/out/*.dylib; do
    # Nothing matched (the runtime is linked another way): the pattern itself comes back.
    [ -e "$lib" ] || continue
    codesign --force --sign - "$lib"
  done
fi
cargo test --no-fail-fast "${args[@]}" "$@"
