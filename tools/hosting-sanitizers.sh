#!/usr/bin/env bash
# Runs the plugin-hosting and graph tests under AddressSanitizer or ThreadSanitizer
# (nightly Rust, -Zsanitizer). Local only: the builds are large and slow.
#
#   tools/hosting-sanitizers.sh address [extra cargo test args]
#   tools/hosting-sanitizers.sh thread  [extra cargo test args]
#
# Build output goes to $NOVA_SANITIZER_TARGET (default: target/sanitizer-<kind>); delete
# it afterwards, it is several GB. ThreadSanitizer rebuilds std (build-std, needs the
# nightly rust-src component) so std's own atomics are instrumented too.
set -euo pipefail

kind="${1:-}"
shift || true
case "$kind" in
  address | thread) ;;
  *)
    echo "usage: $0 address|thread [cargo test args]" >&2
    exit 2
    ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
host="$(rustc +nightly -vV | sed -n 's/^host: //p')"
export CARGO_TARGET_DIR="${NOVA_SANITIZER_TARGET:-$root/target/sanitizer-$kind}"
export CARGO_INCREMENTAL=0
export RUSTFLAGS="-Zsanitizer=$kind ${RUSTFLAGS:-}"
export RUSTDOCFLAGS="-Zsanitizer=$kind"
# The tests build plugin cdylibs with `cargo`/`rustc` themselves: same toolchain, same flags.
export RUSTUP_TOOLCHAIN=nightly
# An explicit target keeps RUSTFLAGS off build scripts and proc macros, in the nested
# builds too.
export CARGO_BUILD_TARGET="$host"
# Plugin libraries are never unloaded (on purpose, see library.rs), so what they keep
# allocated would drown real leaks: leak checking is off; the soak test checks the heap.
export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=0:abort_on_error=1}"
export TSAN_OPTIONS="${TSAN_OPTIONS:-halt_on_error=1:second_deadlock_stack=1}"
if [ "$kind" = thread ]; then
  # std must be instrumented too, in the builds the tests run themselves as well: the
  # environment form of -Zbuild-std reaches them.
  export CARGO_UNSTABLE_BUILD_STD=std,panic_abort
fi

cd "$root"
# The VST3/AU tests need wrapped bundles and run C++ the sanitizer doesn't see; the
# CLAP, misbehaving-plugin, remote, soak and graph tests exercise Nova's own code.
cargo +nightly test --no-fail-fast -p nova_plugin_host \
  --lib --test hosting --test misbehaving --test remote --test soak --test plugin_side "$@"
cargo +nightly test --no-fail-fast -p nova_graph --features dsp \
  --lib --test graph --test stress --test dsp_nodes "$@"
# A plugin's DSP as a graph node (`nova_plugin::graph::DspNode`) is tested from the
# plugins it wraps.
cargo +nightly test --no-fail-fast -p nova_gain -p nova_synth --test graph_node "$@"
