#!/usr/bin/env bash
# Run the shared Windows release process on a macOS/Linux build host.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

usage() {
  printf 'Usage: %s [--portable]\n' "$0"
  printf 'Default: NSIS installer with offline WebView2 and a portable directory.\n'
  printf '%s\n' '--portable: only the portable directory; requires an existing WebView2 Runtime.'
}
if [[ $# -gt 1 ]]; then
  usage >&2
  exit 2
fi
mode=installer
case "${1:-}" in
  '') ;;
  --portable) mode=portable ;;
  -h|--help) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac

build_tools=(cargo rustc cargo-xwin clang-cl lld-link llvm-rc node npm)
if [[ "$mode" == installer ]]; then
  build_tools+=(makensis)
fi
for tool in "${build_tools[@]}"; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    printf 'Missing build tool: %s. See docs/windows-build.md.\n' "$tool" >&2
    exit 1
  fi
done

default_target="$PWD/artifacts/windows-target"
if [[ "$mode" == portable ]]; then
  # Keep the unbundled executable separate from binaries patched by the NSIS bundler.
  default_target="$PWD/artifacts/windows-portable-target"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$default_target}"
case "$CARGO_TARGET_DIR" in
  /*) ;;
  *) export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;;
esac
if [[ "$(uname -s)" == Darwin ]]; then
  export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="${CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER:-$PWD/scripts/macos-clang-lld.sh}"
  export CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER="${CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER:-$PWD/scripts/macos-clang-lld.sh}"
fi

npm ci
if [[ "$mode" == portable ]]; then
  exec npm run package:release -- windows --portable-only
fi
exec npm run package:release -- windows
