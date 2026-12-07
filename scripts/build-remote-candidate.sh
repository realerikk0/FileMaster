#!/usr/bin/env bash
# Build an isolated review candidate; never install, launch, or overwrite a release.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
platform="${1:-}"
out="${2:-}"
config="${3:-}"
if [[ $# -lt 2 || $# -gt 3 || ( "$platform" != macos && "$platform" != windows ) || "$out" != /* || -e "$out" ]]; then
  printf 'Usage: %s macos|windows /absolute/new-output-directory [/absolute/tauri-config.json]\n' "$0" >&2
  exit 2
fi
config_args=()
if [[ -n "$config" ]]; then
  if [[ "$config" != /* || ! -f "$config" ]]; then
    printf 'Additional Tauri config must be an existing absolute file path.\n' >&2
    exit 2
  fi
  config_args=(--config "$config")
fi
if [[ "$platform" == macos && "$(uname -s)" != Darwin ]]; then
  printf 'macOS candidates require a macOS build host.\n' >&2
  exit 2
fi
mkdir -p "$(dirname "$out")"
mkdir "$out"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/src-tauri/target}"
if [[ "$CARGO_TARGET_DIR" != /* ]]; then export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"; fi
if [[ "$(uname -s)" == Darwin ]]; then
  export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="${CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER:-$PWD/scripts/macos-clang-lld.sh}"
fi
if [[ "$platform" == macos ]]; then
  npm run tauri build -- --ci --bundles app ${config_args[@]+"${config_args[@]}"} -- --bin FileMaster --bin filemaster-mcp
  cp -R "$CARGO_TARGET_DIR/release/bundle/macos/FileMaster.app" "$out/FileMaster.app"
  cp "$CARGO_TARGET_DIR/release/filemaster-mcp" "$out/filemaster-mcp"
else
  export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-$PWD/artifacts/xwin-sdk}"
  export XWIN_ARCH=x86_64
  export XWIN_VARIANT=desktop
  export RUSTC="${RUSTC:-$(command -v rustc)}"
  npm run tauri build -- --ci --no-bundle --runner cargo-xwin --target x86_64-pc-windows-msvc --config src-tauri/tauri.windows.conf.json ${config_args[@]+"${config_args[@]}"} -- --bin FileMaster --bin filemaster-mcp
  cp "$CARGO_TARGET_DIR/x86_64-pc-windows-msvc/release/FileMaster.exe" "$out/FileMaster.exe"
  cp "$CARGO_TARGET_DIR/x86_64-pc-windows-msvc/release/filemaster-mcp.exe" "$out/filemaster-mcp.exe"
fi
cp docs/remote-mcp-api.md docs/verified-transfers.md "$out/"
node --input-type=module - "$out" "$platform" "$config" <<'JS'
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readdir,readFile,writeFile,lstat,readlink} from 'node:fs/promises';
import path from 'node:path';
const [out,platform,config]=process.argv.slice(2);
const entries=[];
async function walk(dir) {
  for(const name of (await readdir(dir)).sort()) {
    const full=path.join(dir,name), stat=await lstat(full),relativePath=path.relative(out,full);
    if(stat.isSymbolicLink()) entries.push({relativePath,symlink:await readlink(full)});
    else if(stat.isDirectory()) await walk(full);
    else entries.push({relativePath,bytes:stat.size,sha256:createHash('sha256').update(await readFile(full)).digest('hex')});
  }
}
await walk(out);
const additionalConfig=config?{path:config,sha256:createHash('sha256').update(await readFile(config)).digest('hex'),value:JSON.parse(await readFile(config,'utf8'))}:null;
await writeFile(path.join(out,'build-manifest.json'),JSON.stringify({kind:'local_review_candidate',createdAt:new Date().toISOString(),platform,additionalConfig,sourceCommit:execFileSync('git',['rev-parse','HEAD'],{encoding:'utf8'}).trim(),sourceDirty:Boolean(execFileSync('git',['status','--porcelain'],{encoding:'utf8'}).trim()),runtimeValidation:'not_run',windowsRequiresWebView2:platform==='windows',entries},null,2)+'\n',{flag:'wx'});
JS
printf 'Candidate prepared (not installed or runtime-validated): %s\n' "$out"
