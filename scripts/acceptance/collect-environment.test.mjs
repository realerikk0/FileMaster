import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFile } from 'node:child_process';
import { mkdtemp, readFile, realpath, rm, symlink, writeFile, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { classifyMacArchitecture, hashBinary, parseArguments, writeNewJson } from './collect-environment.mjs';

const execFileAsync = promisify(execFile);

async function withTemp(fn) {
  const directory = await mkdtemp(join(tmpdir(), 'filemaster-environment-test-'));
  try { await fn(directory); } finally { await rm(directory, { recursive: true, force: true }); }
}

test('arguments require explicit absolute binary/output paths and role', () => {
  assert.throws(() => parseArguments([]), /binary is required/);
  assert.throws(() => parseArguments(['--binary', '/tmp/app', '--output', '/tmp/new', '--role', 'other']), /controller or host/);
  assert.throws(() => parseArguments(['--binary', 'app', '--output', '/tmp/new', '--role', 'host']), /absolute/);
  assert.throws(() => parseArguments(['--binary', '/tmp/app', '--binary', '/tmp/another']), /repeated/);
  assert.throws(() => parseArguments(['--binary', '/tmp/app', '--output', '/tmp/new', '--role', 'host', '--force', 'true']), /Unknown/);
  assert.throws(() => parseArguments(['--binary', '/tmp/app', '--output', '/tmp/new', '--role', 'host', '--target-name', 'Notepad']), /together/);
  assert.equal(parseArguments(['--help']).help, true);
  assert.equal(parseArguments(['--binary', '/tmp/app', '--output', '/tmp/new', '--role', 'controller']).role, 'controller');
});

test('hash uses exact bytes and handles an explicit Unicode/space path without executing it', async () => {
  await withTemp(async (directory) => {
    const binary = join(directory, '测试 $(touch should-not-exist) FileMaster');
    const bytes = Buffer.from([0, 255, 1, 2, 3, 10]);
    await writeFile(binary, bytes);
    const result = await hashBinary(binary);
    assert.equal(result.sizeBytes, bytes.length);
    assert.equal(result.sha256, createHash('sha256').update(bytes).digest('hex'));
    assert.equal(result.binaryPath, binary);
    assert.equal(result.version, null);
    assert.equal(result.versionSource, null);
    assert.equal(Object.hasOwn(result, 'content'), false);
  });
});

test('missing binary and directory are rejected, not reported as empty or a successful hash', async () => {
  await withTemp(async (directory) => {
    await assert.rejects(hashBinary(join(directory, 'missing')), { code: 'ENOENT' });
    await assert.rejects(hashBinary(directory), /ordinary file/);
  });
});

test('a FIFO input is rejected without hanging or needing a writer', { skip: process.platform === 'win32' }, async () => {
  await withTemp(async (directory) => {
    const fifo = join(directory, 'named-pipe');
    await execFileAsync('mkfifo', [fifo]);
    // Run in a bounded child: a regression must not strand a blocked open in this test runner.
    const child = `const { hashBinary } = await import(process.argv[1]);
      try { await hashBinary(process.argv[2]); process.exitCode = 2; }
      catch (error) { console.log(error.message); }`;
    const { stdout } = await execFileAsync(process.execPath, [
      '--input-type=module', '-e', child, new URL('./collect-environment.mjs', import.meta.url).href, fifo,
    ], { timeout: 2000 });
    assert.match(stdout, /ordinary file/);
  });
});

test('explicit source symlink records the resolved ordinary file identity', { skip: process.platform === 'win32' }, async () => {
  await withTemp(async (directory) => {
    const binary = join(directory, 'binary');
    const link = join(directory, 'selected-link');
    await writeFile(binary, 'binary-bytes');
    await symlink(binary, link);
    const result = await hashBinary(link);
    assert.equal(result.normalizedSelectedPath, link);
    assert.equal(result.resolvedBinaryPath, await realpath(binary));
    assert.equal(result.sha256, createHash('sha256').update('binary-bytes').digest('hex'));
  });
});

test('Mac hardware detection does not confuse Rosetta process architecture with Intel hardware', () => {
  assert.equal(classifyMacArchitecture({ arm64: '0', translated: '1', machine: 'x86_64' }).architecture, 'arm64');
  assert.equal(classifyMacArchitecture({ arm64: '1', translated: null, machine: 'arm64' }).architecture, 'arm64');
  assert.equal(classifyMacArchitecture({ arm64: '0', translated: null, machine: 'x86_64' }).architecture, 'x64');
  assert.equal(classifyMacArchitecture({ arm64: null, translated: null, machine: 'x86_64' }).architecture, null);
  assert.equal(classifyMacArchitecture({ arm64: 'unexpected', translated: 'unexpected', machine: null }).architecture, null);
});

test('new JSON is UTF-8, private on POSIX, durable-close readable and refuses overwrite', async () => {
  await withTemp(async (directory) => {
    const output = join(directory, '观察.json');
    const observation = { schemaVersion: 1, unknown: null, note: '尚未实测 🧪' };
    await writeNewJson(output, observation);
    const original = await readFile(output, 'utf8');
    assert.deepEqual(JSON.parse(original), observation);
    await assert.rejects(writeNewJson(output, { modified: true }), { code: 'EEXIST' });
    assert.equal(await readFile(output, 'utf8'), original);
    if (process.platform !== 'win32') assert.equal((await stat(output)).mode & 0o777, 0o600);
  });
});

test('output symlinks are not followed or overwritten', { skip: process.platform === 'win32' }, async () => {
  await withTemp(async (directory) => {
    const original = join(directory, 'existing.json');
    const link = join(directory, 'linked.json');
    await writeFile(original, 'retain');
    await symlink(original, link);
    await assert.rejects(writeNewJson(link, { unexpected: true }), { code: 'EEXIST' });
    assert.equal(await readFile(original, 'utf8'), 'retain');
  });
});

test('collector does not create an unspecified output directory', async () => {
  await withTemp(async (directory) => {
    await assert.rejects(writeNewJson(join(directory, 'missing', 'result.json'), {}), { code: 'ENOENT' });
  });
});
