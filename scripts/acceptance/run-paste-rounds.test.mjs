import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, writeFile, rm, symlink } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { loadPayload, runPasteRounds } from './run-paste-rounds.mjs';
import { textFixtures } from './make-test-files.mjs';

// Explicit test double: these tests exercise evidence/refusal policy, never Windows acceptance.
const fixtureDevice = { deviceId: 'windows-fixture-id', name: 'FILEMASTER-WINDOWS-TEST' };
const config = {
  sessionId: 'session',
  sessionGeneration: 'generation',
  expectedWindowId: 'window',
  expectedPeerDeviceId: fixtureDevice.deviceId,
  expectedPeerName: fixtureDevice.name,
};
class FakeClient {
  constructor() { this.calls = []; this.initializes = 0; this.text = ''; this.runtimeId = '42.1'; this.windowId = 'window'; this.executable = 'C:\\Windows\\System32\\notepad.exe'; this.readOnly = false; this.releases = 0; this.hook = null; }
  async initialize() { this.initializes++; return { protocolVersion: '2025-11-25', serverInfo: { name: 'explicit-test-double' } }; }
  ok(result, args, extra = {}) { return { structuredContent: { sessionId: 'session', sessionGeneration: 'generation', requestId: args.requestId ?? null, operationId: args.requestId ? `op-${args.requestId}` : null, status: 'succeeded', verification: 'verified', completedStage: 'postcondition_verified', result, ...extra } }; }
  async tool(name, args) {
    this.calls.push({ name, args });
    const custom = await this.hook?.(name, args, this); if (custom !== undefined) return custom;
    if (name === 'filemaster_session_state') return this.ok({ session: { session_generation: 'generation', peer_device_id: 'controller-mac-id', peer_name: 'Controller Mac' }, remoteDevice: fixtureDevice, foreground: { foregroundWindow: { windowId: this.windowId, executable: this.executable, focusVersion: 1 } } }, args);
    if (name === 'filemaster_control_acquire') return this.ok({ controlLeaseId: 'lease' }, args);
    if (name === 'filemaster_control_release') { this.releases++; return this.ok({}, args); }
    if (name === 'filemaster_ui_tree') return this.ok({ treeRevision: `tree-${this.calls.length}`, nodes: [{ role: 'ControlType.Edit', enabled: true, visible: true, password: false, readOnly: this.readOnly, text: this.text, runtimeId: this.runtimeId, nodeId: `node-${this.calls.length}`, textTruncated: false }], truncated: false, textTruncated: false }, args);
    if (name === 'filemaster_input_paste') { this.text = args.text; return this.ok({ timings: { clock: 'monotonic', exampleOnly: true } }, args); }
    if (name === 'filemaster_ui_action') { assert.equal(args.action, 'set_value'); assert.equal(args.value, ''); this.text = ''; return this.ok({ valueReadbackMatches: true }, args); }
    throw new Error(`Unexpected fake tool ${name}`);
  }
}
async function temporary(fn) {
  const root = await mkdtemp(join(tmpdir(), 'filemaster-paste-rounds-test-'));
  try { await fn(root, join(root, 'evidence')); } finally { await rm(root, { recursive: true, force: true }); }
}
const json = async (path) => JSON.parse(await readFile(path, 'utf8'));
const events = async (output) => (await readFile(join(output, 'events.jsonl'), 'utf8')).trim().split('\n').map((line) => JSON.parse(line));
const count = (client, name) => client.calls.filter((call) => call.name === `filemaster_${name}`).length;

test('30 rounds reuse one initialized client, persist each round, and finish core before release', async () => temporary(async (_, output) => {
  const client = new FakeClient();
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'pass'); assert.equal(summary.passedRounds, 30); assert.equal(client.initializes, 1);
  assert.equal(count(client, 'input_paste'), 30); assert.equal(count(client, 'ui_action'), 29); assert.equal(count(client, 'control_release'), 30);
  assert.equal(count(client, 'input_key'), 0);
  const manifest = await json(join(output, 'run.json')); assert.equal(manifest.transport, 'test_double'); assert.equal(manifest.topologyAttested, false);
  assert.equal(manifest.payload.id, 'filemaster-public-test-data-v1-complex-lf');
  const journal = await events(output);
  const mutations = client.calls.filter((call) => call.args.requestId && call.name !== 'filemaster_operation_get');
  assert.equal(new Set(mutations.map((call) => call.args.requestId)).size, mutations.length);
  for (let round = 1; round <= 30; round++) {
    const sample = await json(join(output, `round-${String(round).padStart(4, '0')}.json`));
    assert.equal(sample.status, 'pass'); assert.equal(sample.core.completedReadback, true); assert.equal(sample.cleanup.confirmed, true);
    assert.equal(sample.counts.coreRoundTrips, 2); assert.equal(sample.counts.cleanupRoundTrips, 1);
    assert.equal(sample.durationsMs.ack, null); assert.equal(sample.durationsMs.osInjection, null);
    assert(sample.unavailableStages.ack && sample.unavailableStages.osInjection);
    assert(sample.durationsMs.total >= 0); assert.equal(sample.durationsMs.visibleChange, sample.durationsMs.total);
    assert(Math.abs(sample.core.endedOffsetMs - sample.core.startedOffsetMs - sample.durationsMs.total) < 0.00001);
    const core = journal.find((event) => event.type === 'core_finished' && event.round === round);
    const release = journal.find((event) => event.type === 'tool_intent' && event.round === round && event.tool === 'filemaster_control_release');
    assert(core.sequence < release.sequence);
    assert.equal(journal.find((event) => event.type === 'round_saved' && event.round === round).status, 'pass');
  }
  assert(journal.some((event) => event.response?.structuredContent?.result?.timings?.exampleOnly === true));
  for (const result of journal.filter((event) => event.type === 'tool_result')) assert(journal.some((intent) => intent.type === 'tool_intent' && intent.callId === result.callId && intent.sequence < result.sequence));
}));

test('existing text is never cleared and rejection is immediately retained', async () => temporary(async (_, output) => {
  const client = new FakeClient(); client.text = 'user-owned text';
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'fail'); assert.equal(summary.attemptedRounds, 1); assert.equal(client.text, 'user-owned text');
  assert.equal(count(client, 'ui_action'), 0); assert.equal(count(client, 'input_paste'), 0); assert.equal(count(client, 'control_release'), 1);
  const sample = await json(join(output, 'round-0001.json'));
  assert.match(sample.reason, /not empty/); assert.equal(sample.durationsMs.total, null); assert(sample.unavailableStages.total);
}));

test('wrong foreground or executable never acquires an input lease', async () => {
  for (const field of ['windowId', 'executable']) await temporary(async (_, output) => {
    const client = new FakeClient(); client[field] = 'unexpected';
    const summary = await runPasteRounds(client, config, { output, rounds: 1 });
    assert.equal(summary.status, 'fail'); assert.equal(client.calls.length, 1); assert.equal(count(client, 'control_acquire'), 0);
  });
});

test('changed text or runtime identity stops before the next cleanup and paste', async () => {
  for (const field of ['text', 'runtimeId']) await temporary(async (_, output) => {
    const client = new FakeClient();
    client.hook = (name, args, c) => {
      if (name === 'filemaster_control_release' && c.releases === 0) { c.releases++; c[field] = 'user changed this'; return c.ok({}, args); }
    };
    const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
    assert.equal(summary.status, 'fail'); assert.equal(summary.attemptedRounds, 2); assert.equal(summary.passedRounds, 1);
    assert.equal(count(client, 'ui_action'), 0); assert.equal(count(client, 'input_paste'), 1);
    assert.equal((await json(join(output, 'round-0002.json'))).core.startedOffsetMs, null);
  });
});

test('host identity must match even when its controller peer has the expected name', async () => temporary(async (_, output) => {
  const client = new FakeClient();
  client.hook = (name, args, c) => name === 'filemaster_session_state' ? c.ok({
    session: { session_generation: 'generation', peer_device_id: fixtureDevice.deviceId, peer_name: fixtureDevice.name },
    remoteDevice: { deviceId: 'wrong-host', name: 'Unexpected Windows' },
    foreground: { foregroundWindow: { windowId: 'window', executable: c.executable, focusVersion: 1 } },
  }, args) : undefined;
  const summary = await runPasteRounds(client, config, { output, rounds: 1 });
  assert.equal(summary.status, 'fail'); assert.equal(count(client, 'control_acquire'), 0);
  assert.match((await json(join(output, 'round-0001.json'))).reason, /remote device differs/);
}));

test('a TextPattern-only editor stops when reliable ValuePattern cleanup is unavailable', async () => temporary(async (_, output) => {
  const client = new FakeClient(); client.readOnly = null;
  const summary = await runPasteRounds(client, config, { output, rounds: 2, allowOwnedTextCleanup: true });
  assert.equal(summary.passedRounds, 1); assert.equal(summary.status, 'fail'); assert.equal(count(client, 'ui_action'), 0);
  assert.match((await json(join(output, 'round-0002.json'))).reason, /ValuePattern/);
}));

test('persistent unknown is queried once, saved, and never replayed or followed by another round', async () => temporary(async (_, output) => {
  const client = new FakeClient();
  client.hook = (name, args, c) => ['filemaster_input_paste', 'filemaster_operation_get'].includes(name)
    ? c.ok(null, args, { status: 'unknown', verification: 'unavailable', error: { code: 'result_unknown' } }) : undefined;
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'unknown'); assert.equal(summary.attemptedRounds, 1);
  assert.equal(count(client, 'input_paste'), 1); assert.equal(count(client, 'operation_get'), 1); assert.equal(count(client, 'control_release'), 1);
  const sample = await json(join(output, 'round-0001.json'));
  assert.equal(sample.observedUnknown, true); assert.equal(sample.requiresObservationBeforeNewInput, true);
  assert(sample.failureDetails.requestId); assert.equal(sample.durationsMs.visibleChange, null);
}));

test('lost mutation response retains a durable intent and request ID without resending', async () => temporary(async (_, output) => {
  const client = new FakeClient(); client.hook = (name) => { if (name === 'filemaster_input_paste') throw new Error('simulated disconnected transport'); };
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'unknown'); assert.equal(count(client, 'input_paste'), 1); assert.equal(count(client, 'operation_get'), 0);
  const sample = await json(join(output, 'round-0001.json')); assert(sample.failureDetails.requestId);
  const journal = await events(output), error = journal.find((entry) => entry.type === 'tool_transport_error');
  assert(journal.some((entry) => entry.type === 'tool_intent' && entry.callId === error.callId && entry.sequence < error.sequence));
}));

test('a later successful query cannot erase an observed unknown or start another round', async () => temporary(async (_, output) => {
  const client = new FakeClient();
  client.hook = (name, args, c) => {
    if (name === 'filemaster_input_paste') { c.text = args.text; return c.ok(null, args, { status: 'unknown' }); }
    if (name === 'filemaster_operation_get') return c.ok({}, args);
  };
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'unknown'); assert.equal(summary.attemptedRounds, 1);
  assert.equal(count(client, 'input_paste'), 1); assert.equal(count(client, 'operation_get'), 1);
  const sample = await json(join(output, 'round-0001.json'));
  assert.equal(sample.core.completedReadback, true); assert.equal(sample.cleanup.confirmed, true);
  assert.equal(sample.observedUnknown, true); assert.equal(sample.status, 'unknown');
}));

test('unconfirmed release preserves completed core evidence but cannot report a passing round', async () => temporary(async (_, output) => {
  const client = new FakeClient(); client.hook = (name, args, c) => name === 'filemaster_control_release' ? c.ok(null, args, { status: 'failed', error: { code: 'permission_denied' } }) : undefined;
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'fail'); assert.equal(summary.attemptedRounds, 1);
  const sample = await json(join(output, 'round-0001.json'));
  assert.equal(sample.core.completedReadback, true); assert.equal(sample.cleanup.confirmed, false); assert.match(sample.reason, /Lease release/);
  assert(sample.durationsMs.total !== null);
}));

test('a claimed verified paste still fails when fresh UIA text differs and sends no cleanup write', async () => temporary(async (_, output) => {
  const client = new FakeClient(); client.hook = (name, args, c) => {
    if (name === 'filemaster_input_paste') { c.text = 'different text'; return c.ok({ claimed: 'verified' }, args); }
  };
  const summary = await runPasteRounds(client, config, { output, rounds: 30, allowOwnedTextCleanup: true });
  assert.equal(summary.status, 'fail'); assert.equal(summary.attemptedRounds, 1);
  assert.equal(count(client, 'input_paste'), 1); assert.equal(count(client, 'ui_action'), 0);
  const sample = await json(join(output, 'round-0001.json'));
  assert.equal(sample.core.completedReadback, false); assert.equal(sample.requiresObservationBeforeNewInput, true);
  assert.equal(sample.durationsMs.visibleChange, null); assert.match(sample.reason, /Fresh UIA readback differs/);
}));

test('preflight refuses implicit cleanup and reused evidence directories before initializing', async () => temporary(async (root, output) => {
  const client = new FakeClient();
  await assert.rejects(() => runPasteRounds(client, config, { output, rounds: 2 }), /explicit/);
  await assert.rejects(() => runPasteRounds(client, config, { output: root, rounds: 1 }), /EEXIST/);
  assert.equal(client.initializes, 0); assert.equal(client.calls.length, 0);
}));

test('payload is the declared public LF fixture or strictly decoded explicit bytes with both hashes', async () => temporary(async (root) => {
  const payload = await loadPayload(); assert.equal(payload.text, textFixtures().get('剪贴板/复杂文本 LF.txt'));
  const path = join(root, 'explicit.txt'); const content = Buffer.from('中文\r\n\r\n🌙'); await writeFile(path, content);
  const explicit = await loadPayload(path); assert.equal(explicit.text, '中文\n\n🌙');
  assert.equal(explicit.metadata.sourceSha256, createHash('sha256').update(content).digest('hex'));
  assert.equal(explicit.metadata.normalizedSha256, createHash('sha256').update(explicit.text).digest('hex'));
  const invalid = join(root, 'invalid.txt'); await writeFile(invalid, Buffer.from([0xff])); await assert.rejects(() => loadPayload(invalid));
  const alias = join(root, 'alias.txt'); await symlink(path, alias); await assert.rejects(() => loadPayload(alias), /symlink/);
}));
