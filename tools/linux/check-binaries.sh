#!/usr/bin/env bash
# Linux binary hygiene for built plugins: every ELF file under the given
# directories must need nothing newer than glibc 2.35 (Ubuntu 22.04) and must not link GTK,
# GDK, WebKitGTK or libsoup, so a host without them can still load and scan the plugin. A
# plugin exports only its entry points: `clap_entry` (and Nova's `get_clap_entry`) from a
# `.clap`, the VST3 module functions (and `clap_entry`, for clap-wrapper) from a VST3's
# `.so`, so two plugins in one host can't bind each other's code.
#
#   tools/linux/check-binaries.sh target/nova-plugins/*/nova/plugins/release
set -euo pipefail

# With no directory `find` would search the current one.
if [[ $# -eq 0 ]]; then
  echo "usage: $0 <directory>..." >&2
  exit 2
fi

glibc_floor="2.35"
forbidden='libwebkit2gtk|libjavascriptcoregtk|libgtk-|libgdk-|libsoup'
status=0
checked=0

while IFS= read -r -d '' file; do
  file -b "$file" | grep -q '^ELF' || continue
  checked=$((checked + 1))
  needed="$(readelf -d "$file" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')"
  if bad="$(grep -E "$forbidden" <<<"$needed")"; then
    echo "error: $file links $(tr '\n' ' ' <<<"$bad")" >&2
    status=1
  fi
  # No versioned glibc symbol at all is fine (grep then finds nothing, which is not a failure).
  newest="$(objdump -T "$file" | { grep -o 'GLIBC_[0-9.]*' || true; } | sed 's/GLIBC_//' | sort -uV | tail -n 1)"
  if [[ -n "$newest" && "$(printf '%s\n%s\n' "$glibc_floor" "$newest" | sort -V | tail -n 1)" != "$glibc_floor" ]]; then
    echo "error: $file needs GLIBC_$newest (the floor is $glibc_floor)" >&2
    status=1
  fi
  case "$file" in
    *.clap) allowed='^(clap_entry|get_clap_entry)$' ;;
    *.vst3/Contents/*.so) allowed='^(GetPluginFactory|ModuleEntry|ModuleExit|clap_entry)$' ;;
    *) allowed='' ;;
  esac
  if [[ -n "$allowed" ]]; then
    extra="$(nm -D --defined-only "$file" | awk '{print $3}' | grep -vE "$allowed" || true)"
    if [[ -n "$extra" ]]; then
      echo "error: $file exports $(wc -l <<<"$extra") symbols beyond its entry points, e.g. $(head -n 3 <<<"$extra" | tr '\n' ' ')" >&2
      status=1
    fi
  fi
  echo "$file: glibc ${newest:-none}, needs $(tr '\n' ' ' <<<"$needed")"
done < <(find "$@" -type f -print0)

if [[ $checked -eq 0 ]]; then
  echo "error: no ELF files under $*" >&2
  exit 1
fi
exit $status
