#!/usr/bin/env bash
# Scoped host linker for Rust build scripts/proc macros on macOS.
# Xcode 27's ld can produce a LINKEDIT string pool rejected by the local dyld.
set -euo pipefail
linker="${FILEMASTER_LD64_LLD:-$(command -v ld64.lld || true)}"
if [[ -z "$linker" ]]; then
  printf 'ld64.lld is missing. Add the Homebrew lld bin directory to PATH.\n' >&2
  exit 1
fi
exec /usr/bin/clang "-fuse-ld=$linker" "$@"
