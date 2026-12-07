#!/usr/bin/env node
// Read-only environment observation. This does not run FileMaster or a test case.
import { createHash, randomUUID } from 'node:crypto';
import { execFile } from 'node:child_process';
import { constants as fsConstants } from 'node:fs';
import { open, lstat, realpath } from 'node:fs/promises';
import { dirname, isAbsolute, resolve } from 'node:path';
import { hostname, release, arch, type } from 'node:os';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const MAX_NOTE = 4096;
const OPTIONS = new Set([
  'binary', 'output', 'role', 'repository', 'network', 'target-name', 'target-version',
]);

export function parseArguments(argv) {
  if (argv.length === 1 && ['--help', '-h'].includes(argv[0])) return { help: true };
  const options = {};
  for (let i = 0; i < argv.length; i += 2) {
    const name = argv[i]?.startsWith('--') ? argv[i].slice(2) : '';
    if (!OPTIONS.has(name) || Object.hasOwn(options, name)) throw new Error(`Unknown or repeated option: ${argv[i]}`);
    const value = argv[i + 1];
    if (!value || value.startsWith('--') || value.includes('\0') || value.length > MAX_NOTE) {
      throw new Error(`Missing or invalid value for --${name}`);
    }
    options[name] = value;
  }
  for (const name of ['binary', 'output', 'role']) {
    if (!options[name]) throw new Error(`--${name} is required`);
  }
  if (!['controller', 'host'].includes(options.role)) throw new Error('--role must be controller or host');
  if (Boolean(options['target-name']) !== Boolean(options['target-version'])) {
    throw new Error('--target-name and --target-version must be supplied together');
  }
  for (const name of ['binary', 'output', 'repository']) {
    if (options[name] && !isAbsolute(options[name])) throw new Error(`--${name} must be an absolute path`);
  }
  return options;
}

export async function hashBinary(binaryPath) {
  const resolvedPath = await realpath(binaryPath);
  const selected = await lstat(resolvedPath, { bigint: true });
  if (!selected.isFile()) throw new Error('--binary must refer to an ordinary file, not a directory or special file');
  // Reject a FIFO before opening it. NONBLOCK prevents a regular-file -> FIFO
  // replacement from hanging open(), and NOFOLLOW rejects a last-component link.
  const flags = fsConstants.O_RDONLY | (process.platform === 'win32' ? 0 : fsConstants.O_NONBLOCK | fsConstants.O_NOFOLLOW);
  const handle = await open(resolvedPath, flags);
  try {
    const before = await handle.stat({ bigint: true });
    if (!before.isFile()) throw new Error('--binary must refer to an ordinary file, not a directory or special file');
    if (selected.dev !== before.dev || selected.ino !== before.ino) throw new Error('Binary identity changed before hashing; collect again');
    if (before.size > BigInt(Number.MAX_SAFE_INTEGER)) throw new Error('Binary size exceeds safe JSON integer range');
    const hash = createHash('sha256');
    for await (const chunk of handle.createReadStream({ autoClose: false })) hash.update(chunk);
    const after = await handle.stat({ bigint: true });
    // Detect ordinary concurrent writes and path replacement; do not claim a hash of a different version.
    const current = await lstat(resolvedPath, { bigint: true });
    if (await realpath(binaryPath) !== resolvedPath || ['dev', 'ino', 'size', 'mtimeNs', 'ctimeNs'].some((key) => before[key] !== after[key] || after[key] !== current[key])) {
      throw new Error('Binary changed while hashing; close the updater and collect again');
    }
    return {
      binaryPath: resolve(binaryPath),
      normalizedSelectedPath: resolve(binaryPath),
      resolvedBinaryPath: resolvedPath,
      sizeBytes: Number(after.size),
      sha256: hash.digest('hex'),
      modifiedAt: new Date(Number(after.mtimeMs)).toISOString(),
      version: null,
      versionSource: null,
    };
  } finally {
    await handle.close();
  }
}

async function command(file, args) {
  const { stdout } = await execFileAsync(file, args, {
    encoding: 'utf8', timeout: 20_000, maxBuffer: 1024 * 1024,
    env: { ...process.env, LC_ALL: 'C' },
  });
  return stdout.trim();
}

export function classifyMacArchitecture({ arm64, translated, machine }) {
  if (translated === '1') return { architecture: 'arm64', architectureSource: 'sysctl.proc_translated=1 (Rosetta runs on Apple Silicon)' };
  if (arm64 === '1') return { architecture: 'arm64', architectureSource: 'sysctl hw.optional.arm64=1' };
  if (arm64 === '0' && machine === 'x86_64') {
    return { architecture: 'x64', architectureSource: 'sysctl hw.optional.arm64=0 and hw.machine=x86_64' };
  }
  if (machine === 'arm64' && arm64 !== '0') return { architecture: 'arm64', architectureSource: 'sysctl hw.machine=arm64' };
  return { architecture: null, architectureSource: null };
}

async function macArchitecture() {
  const value = async (key) => {
    try { return await command('/usr/sbin/sysctl', ['-n', key]); } catch { return null; }
  };
  const [arm64, translated, machine] = await Promise.all([
    value('hw.optional.arm64'), value('sysctl.proc_translated'), value('hw.machine'),
  ]);
  return classifyMacArchitecture({ arm64, translated, machine });
}

const MAC_DISPLAYS = String.raw`
import CoreGraphics
import Foundation
var ids = [CGDirectDisplayID](repeating: 0, count: 64)
var count: UInt32 = 0
guard CGGetActiveDisplayList(64, &ids, &count) == .success else {
    fputs("CGGetActiveDisplayList failed\n", stderr); exit(1)
}
var result = [[String: Any]]()
for id in ids.prefix(Int(count)) {
    let b = CGDisplayBounds(id)
    let mode = CGDisplayCopyDisplayMode(id)
    let width: Any = mode.map { $0.pixelWidth as Any } ?? NSNull()
    let height: Any = mode.map { $0.pixelHeight as Any } ?? NSNull()
    let sx: Any = mode.flatMap { b.width > 0 ? (Double($0.pixelWidth) / b.width) as Any : nil } ?? NSNull()
    let sy: Any = mode.flatMap { b.height > 0 ? (Double($0.pixelHeight) / b.height) as Any : nil } ?? NSNull()
    result.append([
        "id": String(id), "primary": CGDisplayIsMain(id) != 0,
        "origin": ["x": b.origin.x, "y": b.origin.y, "unit": "desktop_point"],
        "logicalSize": ["width": b.width, "height": b.height, "unit": "desktop_point"],
        "pixelSize": ["width": width, "height": height, "unit": "physical_pixel"],
        "scale": ["x": sx, "y": sy, "source": "CGDisplayMode pixel dimensions / CGDisplayBounds"],
        "effectiveDpi": NSNull(),
        "dpiSource": "not_applicable: macOS uses points/backing scale, not Windows effective DPI",
        "geometrySource": "CGDisplayBounds + CGDisplayCopyDisplayMode",
        "refreshHz": mode.flatMap { $0.refreshRate > 0 ? $0.refreshRate as Any : nil } ?? NSNull()
    ])
}
let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
print(String(data: data, encoding: .utf8)!)
`;

async function sourceObservation(repository) {
  if (!repository) return null;
  const root = await command('git', ['-C', repository, 'rev-parse', '--show-toplevel']);
  const commit = await command('git', ['-C', repository, 'rev-parse', 'HEAD']);
  if (!/^[a-f0-9]{40,64}$/.test(commit)) throw new Error('Git did not return a full commit identifier');
  const status = await command('git', ['-C', repository, 'status', '--porcelain=v1', '--untracked-files=normal']);
  return {
    repository: root, commit, dirty: status.length !== 0,
    binaryRelationship: 'unverified',
    note: 'Repository state does not prove which source built the inspected binary. Bind it using the build manifest.',
  };
}

export async function collectEnvironment(options) {
  const binary = await hashBinary(options.binary);
  const limitations = [
    'Environment observation only; this does not establish a live FileMaster session or pass any acceptance case.',
    'Binary hash is checked for ordinary concurrent changes, not protected against a privileged concurrent writer.',
  ];
  const platform = process.platform;
  const os = { platform, name: type(), version: release(), build: null, architecture: null, architectureSource: null };
  let displays = null;
  if (platform === 'darwin') {
    os.name = 'macOS';
    os.version = await command('/usr/bin/sw_vers', ['-productVersion']);
    os.build = await command('/usr/bin/sw_vers', ['-buildVersion']);
    Object.assign(os, await macArchitecture());
    if (os.architecture === null) limitations.push('Mac hardware architecture could not be established; architecture is null. Node process architecture is reported separately and may differ under Rosetta.');
    const contents = dirname(dirname(binary.resolvedBinaryPath));
    if (dirname(binary.resolvedBinaryPath).endsWith('/Contents/MacOS')) {
      try {
        binary.version = await command('/usr/libexec/PlistBuddy', ['-c', 'Print :CFBundleShortVersionString', `${contents}/Info.plist`]);
        binary.versionSource = 'containing app Info.plist; not inferred from source package.json';
      } catch {
        limitations.push('Containing app version could not be read; version is null.');
      }
    } else {
      limitations.push('Binary is outside an app bundle; FileMaster version is null.');
    }
    try {
      displays = JSON.parse(await command('/usr/bin/swift', ['-e', MAC_DISPLAYS]));
      if (!Array.isArray(displays)) throw new Error('Invalid CoreGraphics response');
    } catch {
      displays = null;
      limitations.push('CoreGraphics display query failed or Swift command-line tools are unavailable; displays is null. No display settings were inferred.');
    }
    limitations.push('macOS origins are desktop points; per-display pixel dimensions and scale are separate. There is no single global physical-pixel coordinate system for mixed-scale displays.');
  } else {
    limitations.push('This Node collector only implements native display/version observations on macOS. On Windows use Collect-Environment.ps1; displays and binary version are null here.');
  }
  return {
    schemaVersion: 1,
    kind: 'filemaster_environment',
    observationId: randomUUID(),
    observedAt: new Date().toISOString(),
    role: options.role,
    collector: { name: 'collect-environment.mjs', nodeVersion: process.version, powerShellVersion: null, processArchitecture: arch() },
    machine: { name: hostname(), identitySource: 'OS hostname; not a FileMaster certificate identity' },
    os,
    filemaster: binary,
    source: await sourceObservation(options.repository),
    displays,
    network: options.network ? { description: options.network, source: 'operator_supplied' } : null,
    targetApplication: options['target-name'] ? {
      name: options['target-name'], version: options['target-version'], source: 'operator_supplied',
    } : null,
    limitations,
  };
}

export async function writeNewJson(outputPath, data) {
  // The caller selects an existing directory. O_EXCL also refuses a pre-existing symlink.
  const handle = await open(outputPath, 'wx', 0o600);
  try {
    await handle.writeFile(`${JSON.stringify(data, null, 2)}\n`, 'utf8');
    await handle.sync();
  } finally {
    await handle.close();
  }
}

const HELP = `Usage:
  node scripts/acceptance/collect-environment.mjs --binary /absolute/FileMaster.app/Contents/MacOS/FileMaster \\
    --role controller --output /absolute/existing-directory/mac-environment.json \\
    [--repository /absolute/source] [--network "test LAN description"] \\
    [--target-name "Notepad" --target-version "observed version"]

Reads only local OS/display metadata and the explicitly selected binary/source.
Never launches FileMaster, reads the clipboard/screen, connects remotely, or changes settings.
Creates a new JSON file (0600); refuses overwrite and does not create directories.
Output is raw environment evidence, not an acceptance pass or an installed-build source attestation.
On Windows use Collect-Environment.ps1 in Windows PowerShell 5.1.
`;

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  try {
    const options = parseArguments(process.argv.slice(2));
    if (options.help) process.stdout.write(HELP);
    else {
      const result = await collectEnvironment(options);
      await writeNewJson(options.output, result);
      process.stdout.write(`Environment observation saved: ${options.output}\n`);
    }
  } catch (error) {
    process.stderr.write(`Environment collection failed: ${error.message}\n`);
    process.exitCode = 1;
  }
}
