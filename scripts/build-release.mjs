import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync, createReadStream, existsSync, mkdirSync, mkdtempSync,
  readFileSync, renameSync, rmSync, statSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const cargoManifest = "src-tauri/Cargo.toml";
const tauriCli = path.join(root, "node_modules/@tauri-apps/cli/tauri.js");
const windowsConfig = "src-tauri/tauri.windows.conf.json";
const macArchitectures = { arm64: "aarch64-apple-darwin", x86_64: "x86_64-apple-darwin" };
const archiveNames = process.platform === "win32"
  ? [path.join(process.env.ProgramFiles || "C:/Program Files", "7-Zip/7z.exe"), "7z"]
  : ["7zz", "7z"];

function run(command, args, env = process.env, capture = false) {
  return execFileSync(command, args, {
    cwd: root, env, stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit", encoding: "utf8",
  });
}

function git(...args) {
  return run("git", args, process.env, true).trim();
}

function readJson(relativePath) {
  return JSON.parse(readFileSync(path.join(root, relativePath), "utf8"));
}

function findArchiveTool() {
  for (const command of archiveNames) {
    try {
      execFileSync(command, ["i"], { stdio: "ignore" });
      return command;
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }
  throw new Error("7-Zip is required to verify release package contents (7z or 7zz).");
}

async function sha256(filePath) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(filePath)) hash.update(chunk);
  return hash.digest("hex");
}

function verifyWindowsBinary(binary) {
  const bytes = readFileSync(binary);
  const pe = bytes.length >= 64 ? bytes.readUInt32LE(60) : bytes.length;
  if (bytes.subarray(0, 2).toString() !== "MZ" || pe + 6 > bytes.length
      || bytes.readUInt32LE(pe) !== 0x4550 || bytes.readUInt16LE(pe + 4) !== 0x8664) {
    throw new Error(`Expected a Windows x64 PE binary: ${binary}`);
  }
}

async function verifyArchive(tool, archive, entries, verifyWebView) {
  const listing = run(tool, ["l", "-slt", archive], process.env, true);
  const paths = listing.split(/\r?\n/)
    .filter((line) => line.startsWith("Path = "))
    .map((line) => line.slice(7).replaceAll("\\", "/"));
  const selected = entries.map(({ suffix }) => {
    const matches = paths.filter((entry) => entry === suffix || entry.endsWith(`/${suffix}`));
    if (matches.length !== 1) throw new Error(`Expected one ${suffix} in ${archive}`);
    return matches[0];
  });
  if (verifyWebView && !paths.includes("$TEMP/MicrosoftEdgeWebView2RuntimeInstaller.exe")) {
    throw new Error(`Offline WebView2 installer is missing from ${archive}`);
  }
  if (path.posix.dirname(selected[0]) !== path.posix.dirname(selected[1])) {
    throw new Error(`FileMaster and its MCP adapter must share a directory in ${archive}`);
  }
  const extracted = mkdtempSync(path.join(tmpdir(), "filemaster-package-check-"));
  try {
    run(tool, ["x", "-y", `-o${extracted}`, archive, ...selected], process.env, true);
    for (const [index, entry] of entries.entries()) {
      if (await sha256(path.join(extracted, selected[index])) !== await sha256(entry.binary)) {
        throw new Error(`Packaged ${entry.suffix} differs from the build output`);
      }
    }
  } finally {
    rmSync(extracted, { recursive: true, force: true });
  }
}

async function main() {
  const args = process.argv.slice(2);
  if (args.length === 1 && ["--help", "-h"].includes(args[0])) {
    console.log("Usage: npm run package:release -- macos|windows [--portable-only]");
    return;
  }
  const [platform, option] = args;
  const portableOnly = option === "--portable-only";
  if (!["macos", "windows"].includes(platform) || args.length > 2
      || (option !== undefined && (platform !== "windows" || !portableOnly))) {
    throw new Error("Expected macos or windows [--portable-only]. See --help.");
  }
  if (platform === "macos" && process.platform !== "darwin") {
    throw new Error("macOS Universal packages require a macOS build host.");
  }

  const version = readJson("package.json").version;
  const lock = readJson("package-lock.json");
  const cargoVersion = run("cargo", ["pkgid", "--locked", "--manifest-path", cargoManifest], process.env, true)
    .trim().split("#").at(-1).split("@").at(-1);
  if (![readJson("src-tauri/tauri.conf.json").version, lock.version, lock.packages[""].version, cargoVersion]
    .every((declared) => declared === version)) {
    throw new Error("FileMaster versions disagree between npm, Cargo and Tauri.");
  }
  const sourceCommit = git("rev-parse", "HEAD");
  const sourceDirty = Boolean(git("status", "--porcelain"));
  const build = `${sourceCommit.slice(0, 12)}${sourceDirty ? "-dirty" : ""}`;
  const target = platform === "macos" ? "universal-apple-darwin" : "x86_64-pc-windows-msvc";
  const outputRoot = path.resolve(root, process.env.FILEMASTER_RELEASE_DIR || "artifacts/releases");
  const releaseName = `FileMaster_${version}_${target}_${build}${portableOnly ? "_portable" : ""}`;
  const output = path.join(outputRoot, releaseName);
  if (existsSync(output)) throw new Error(`Release already exists: ${output}`);
  const archiveTool = portableOnly ? undefined : findArchiveTool();

  const env = {
    ...process.env,
    CARGO_TARGET_DIR: path.resolve(root, process.env.CARGO_TARGET_DIR || "src-tauri/target"),
    VITE_FILEMASTER_BUILD: build,
  };
  const release = path.join(env.CARGO_TARGET_DIR, target, "release");
  const argsForTauri = ["build", "--ci", "--target", target];
  if (platform === "macos") {
    argsForTauri.push("--no-bundle");
  } else {
    argsForTauri.push("--config", windowsConfig);
    // The app has no updater. Preserve the same binaries for the installer and portable copy.
    argsForTauri.push(portableOnly ? "--no-bundle" : "--no-binary-patching");
    if (process.platform !== "win32") {
      argsForTauri.push("--runner", "cargo-xwin");
      env.XWIN_CACHE_DIR = path.resolve(root, process.env.XWIN_CACHE_DIR || "artifacts/xwin-sdk");
      env.XWIN_ARCH = "x86_64";
      env.XWIN_VARIANT = "desktop";
    }
  }
  const frontendDist = mkdtempSync(path.join(tmpdir(), "filemaster-release-frontend-"));
  try {
    env.FILEMASTER_FRONTEND_DIST = frontendDist;
    const frontendConfig = JSON.stringify({ build: { frontendDist } });
    run(process.execPath, [
      tauriCli, ...argsForTauri, "--config", frontendConfig,
      "--", "--locked", "--bin", "FileMaster", "--bin", "filemaster-mcp",
    ], env);
    if (platform === "macos") {
      // Tauri merges the main binary only. Prepare the adapter before signing the app bundle.
      const slices = Object.values(macArchitectures).map((triple) =>
        path.join(env.CARGO_TARGET_DIR, triple, "release/filemaster-mcp"));
      run("lipo", ["-create", ...slices, "-output", path.join(release, "filemaster-mcp")]);
      run(process.execPath, [
        tauriCli, "bundle", "--ci", "--target", target, "--bundles", "app,dmg", "--config", frontendConfig,
      ], env);
    }
  } finally {
    rmSync(frontendDist, { recursive: true, force: true });
  }

  mkdirSync(outputRoot, { recursive: true });
  const staging = mkdtempSync(path.join(outputRoot, ".filemaster-release-"));
  const files = [];
  function copy(source, relativePath) {
    copyFileSync(source, path.join(staging, relativePath));
    files.push(relativePath);
  }
  try {
    if (platform === "macos") {
      const app = path.join(release, "bundle/macos/FileMaster.app");
      const dmg = path.join(release, `bundle/dmg/FileMaster_${version}_universal.dmg`);
      run("codesign", ["--verify", "--deep", "--strict", app]);
      const entries = ["FileMaster", "filemaster-mcp"].map((name) => ({
        suffix: `Contents/MacOS/${name}`, binary: path.join(app, "Contents/MacOS", name),
      }));
      for (const { binary } of entries) {
        const architectures = run("lipo", ["-archs", binary], process.env, true).trim().split(/\s+/);
        if (!Object.keys(macArchitectures).every((arch) => architectures.includes(arch))) {
          throw new Error(`Expected a Universal binary with arm64 and x86_64: ${binary}`);
        }
      }
      await verifyArchive(archiveTool, dmg, entries, false);
      copy(dmg, `FileMaster_${version}_universal_${build}.dmg`);
    } else {
      const entries = ["FileMaster.exe", "filemaster-mcp.exe"].map((name) => ({
        suffix: name, binary: path.join(release, name),
      }));
      for (const { binary } of entries) verifyWindowsBinary(binary);
      if (!portableOnly) {
        const installer = path.join(release, `bundle/nsis/FileMaster_${version}_x64-setup.exe`);
        await verifyArchive(archiveTool, installer, entries, true);
        copy(installer, `FileMaster_${version}_x64_${build}-setup.exe`);
      }
      mkdirSync(path.join(staging, "portable"));
      for (const { suffix, binary } of entries) copy(binary, `portable/${suffix}`);
      for (const name of ["install-windows-portable.ps1", "install-windows-portable.cmd"]) {
        copy(path.join(root, "scripts", name), `portable/${name}`);
      }
    }

    const entries = [];
    for (const relativePath of files.sort()) {
      const file = path.join(staging, relativePath);
      const bytes = statSync(file).size;
      if (!bytes) throw new Error(`Empty release file: ${relativePath}`);
      entries.push({ relativePath, bytes, sha256: await sha256(file) });
    }
    if (git("rev-parse", "HEAD") !== sourceCommit
        || (!sourceDirty && git("status", "--porcelain", "--untracked-files=no"))) {
      throw new Error("Source changed during packaging. Rebuild from the intended revision.");
    }
    writeFileSync(path.join(staging, "build-manifest.json"), JSON.stringify({
      version, build, platform, target, sourceCommit, sourceDirty,
      runtimeValidation: "not_run", entries,
    }, null, 2) + "\n");
    writeFileSync(path.join(staging, "SHA256SUMS"), entries.map(({ sha256, relativePath }) =>
      `${sha256}  ${relativePath}\n`).join(""));
    if (existsSync(output)) throw new Error(`Release already exists: ${output}`);
    renameSync(staging, output);
    console.log(`Verified release files: ${output}`);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

main().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});
