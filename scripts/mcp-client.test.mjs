import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { runScenario } from './mcp-client.mjs';

// These are refusal-policy unit tests, not remote acceptance evidence.
const config = { sessionId: 's', sessionGeneration: 'g', expectedWindowId: 'w' };
const ok = (result, extra = {}) => ({ structuredContent: { status: 'succeeded', verification: 'verified', result, ...extra } });
const state = (id = 'w') => ok({ session: { session_generation: 'g' }, foreground: { foregroundWindow: { windowId: id, focusVersion: 1, executable: 'C:\\Windows\\System32\\notepad.exe' } } });
function client(handler) { const calls = []; return { calls, async tool(name, args) { calls.push({ name, args }); return handler(name, args); } }; }

test('missing explicit target and changed foreground send no input', async () => {
  const c = client(() => state('other'));
  await assert.rejects(() => runScenario(c, 'paste', {}), /Explicit sessionId/);
  assert.equal(c.calls.length, 0);
  await assert.rejects(() => runScenario(c, 'paste', config), /not currently foreground/);
  assert.deepEqual(c.calls.map((v) => v.name), ['filemaster_session_state']);
});

test('existing Notepad text is never cleared and the lease is released', async () => {
  const c = client((name) => {
    if (name === 'filemaster_session_state') return state();
    if (name === 'filemaster_control_acquire') return ok({ controlLeaseId: 'l' });
    if (name === 'filemaster_ui_tree') return ok({ treeRevision: 't', nodes: [{ runtimeId: '42.1', role: 'ControlType.Edit', enabled: true, password: false, readOnly: false, text: 'user-owned content' }] });
    if (name === 'filemaster_control_release') return ok({});
    throw new Error(`Unexpected mutation ${name}`);
  });
  await assert.rejects(() => runScenario(c, 'paste', config), /must be empty/);
  assert(!c.calls.some((v) => v.name === 'filemaster_input_paste'));
  assert.equal(c.calls.at(-1).name, 'filemaster_control_release');
});

test('missing editor runtime identity cannot establish a safe readback target', async () => {
  const c = client((name) => {
    if (name === 'filemaster_session_state') return state();
    if (name === 'filemaster_control_acquire') return ok({ controlLeaseId: 'l' });
    if (name === 'filemaster_ui_tree') return ok({ treeRevision: 't', nodes: [{ role: 'ControlType.Edit', enabled: true, password: false, readOnly: false, text: '' }] });
    if (name === 'filemaster_control_release') return ok({});
    throw new Error(`Unexpected mutation ${name}`);
  });
  await assert.rejects(() => runScenario(c, 'paste', config), /runtime identity is unavailable/);
  assert(!c.calls.some((v) => v.name === 'filemaster_input_paste'));
  assert.equal(c.calls.at(-1).name, 'filemaster_control_release');
});

test('ambiguous fixture cannot trigger a UIA write', async () => {
  const c = client((name) => {
    if (name === 'filemaster_session_state') return state();
    if (name === 'filemaster_control_acquire') return ok({ controlLeaseId: 'l' });
    if (name === 'filemaster_ui_tree') return ok({ treeRevision: 't', nodes: [{ automationId: 'fixture.window' }, { automationId: 'fixture.window' }] });
    if (name === 'filemaster_control_release') return ok({});
    throw new Error(`Unexpected mutation ${name}`);
  });
  await assert.rejects(() => runScenario(c, 'uia', config), /found 2/);
  assert(!c.calls.some((v) => v.name === 'filemaster_ui_action'));
});

test('unknown control result is queried once and never replayed', async () => {
  const unknown = { structuredContent: { status: 'unknown', error: { code: 'result_unknown' }, result: null } };
  const c = client((name) => name === 'filemaster_session_state' ? state() : unknown);
  await assert.rejects(() => runScenario(c, 'paste', config), /result_unknown/);
  assert.equal(c.calls.filter((v) => v.name === 'filemaster_control_acquire').length, 1);
  assert.equal(c.calls.filter((v) => v.name === 'filemaster_operation_get').length, 1);
  assert.equal(c.calls.length, 3);
});

test('a claimed verified file receipt cannot pass an independent hash mismatch', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'filemaster-mcp-client-test-'));
  try {
    const path = join(dir, '测试.bin'); await writeFile(path, 'independent content');
    const c = client((name) => name === 'filemaster_session_state' ? state() : ok({ transferId: 'transfer', manifestDigest: 'a'.repeat(64), remoteReceipt: { transferId: 'transfer', manifestDigest: 'a'.repeat(64), allVerified: true, files: [{ hashesMatch: true, sourceSha256: '0'.repeat(64), destinationSha256: '0'.repeat(64), bytes: 19, absolutePath: 'C:\\Inbox\\测试.bin' }] } }));
    await assert.rejects(() => runScenario(c, 'file', { ...config, filePath: path }), /hash\/size.*differ/);
    assert.equal(c.calls.filter((v) => v.name === 'filemaster_file_transfer_start').length, 1);
  } finally { await rm(dir, { recursive: true, force: true }); }
});

test('matching file bytes from another transfer cannot satisfy this transfer receipt', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'filemaster-mcp-client-test-'));
  try {
    const path = join(dir, 'same-content.bin'); const content = 'independent content'; await writeFile(path, content);
    const sha256 = createHash('sha256').update(content).digest('hex');
    for (const mismatch of [{ transferId: 'other-transfer', manifestDigest: 'a'.repeat(64) }, { transferId: 'transfer', manifestDigest: 'b'.repeat(64) }]) {
      const c = client((name) => name === 'filemaster_session_state' ? state() : ok({ transferId: 'transfer', manifestDigest: 'a'.repeat(64), remoteReceipt: { ...mismatch, allVerified: true, files: [{ hashesMatch: true, sourceSha256: sha256, destinationSha256: sha256, bytes: Buffer.byteLength(content), absolutePath: 'C:\\Inbox\\same-content.bin' }] } }));
      await assert.rejects(() => runScenario(c, 'file', { ...config, filePath: path }), /does not belong to the requested transfer and manifest/);
      assert.equal(c.calls.filter((v) => v.name === 'filemaster_file_transfer_start').length, 1);
    }
  } finally { await rm(dir, { recursive: true, force: true }); }
});
