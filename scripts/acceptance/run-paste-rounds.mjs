#!/usr/bin/env node
// Real stdio observations only: this runner does not pair, grant, or attest device identity.
import { createHash, randomUUID } from 'node:crypto';
import { lstat, mkdir, open, readFile } from 'node:fs/promises';
import { isAbsolute, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { pathToFileURL } from 'node:url';
import { StdioClient } from '../mcp-client.mjs';
import { textFixtures } from './make-test-files.mjs';

const normalize = (value) => value.replace(/\r\n?/g, '\n');
const sha256 = (value) => createHash('sha256').update(value).digest('hex');
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const utc = () => new Date().toISOString();
function requireThat(condition, message) { if (!condition) throw new Error(message); }

class ObservationError extends Error {
  constructor(message, status = 'fail', details = {}) { super(message); this.status = status; this.details = details; }
}
function successful(envelope, tool) {
  if (envelope.status !== 'succeeded') throw new ObservationError(`${tool}: ${envelope.error?.code ?? envelope.status}`, envelope.status === 'unknown' ? 'unknown' : 'fail', { operationId: envelope.operationId ?? null, requestId: envelope.requestId ?? null, code: envelope.error?.code ?? null });
  return envelope;
}
function textOf(node) {
  requireThat(node.password === false && node.textTruncated !== true && typeof node.text === 'string', 'Editor text is unavailable, protected, or truncated');
  return normalize(node.text);
}
function nodesOf(envelope) {
  successful(envelope, 'ui_tree');
  requireThat(Array.isArray(envelope.result?.nodes) && envelope.result.truncated !== true && envelope.result.textTruncated !== true && typeof envelope.result.treeRevision === 'string' && envelope.result.treeRevision, 'UIA tree is missing its revision or is truncated');
  return envelope.result.nodes;
}
function editorOf(envelope, config, runtimeId = null) {
  const nodes = nodesOf(envelope).filter((node) => ['ControlType.Edit', 'ControlType.Document'].includes(node.role)
    && node.enabled === true && node.visible === true && node.password === false && node.readOnly !== true
    && (!config.editorAutomationId || node.automationId === config.editorAutomationId)
    && (runtimeId === null || node.runtimeId === runtimeId));
  requireThat(nodes.length === 1, `Expected exactly one usable Notepad editor${runtimeId ? ' with the previous runtime identity' : ''}; found ${nodes.length}`);
  const node = nodes[0];
  requireThat(typeof node.runtimeId === 'string' && node.runtimeId && typeof node.nodeId === 'string' && node.nodeId, 'Editor runtime/node identity is unavailable');
  textOf(node);
  return node;
}

export async function loadPayload(file = null) {
  let bytes;
  if (file !== null) {
    requireThat(typeof file === 'string' && isAbsolute(file), '--payload-file must be an absolute path');
    const stat = await lstat(file);
    requireThat(stat.isFile() && !stat.isSymbolicLink() && stat.size > 0 && stat.size <= 65536, 'Payload must be a nonempty regular file of at most 64 KiB, not a symlink');
    bytes = await readFile(file);
  } else bytes = Buffer.from(textFixtures().get('剪贴板/复杂文本 LF.txt'), 'utf8');
  requireThat(bytes.length > 0 && bytes.length <= 65536, 'Payload exceeds 64 KiB');
  const original = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  const text = normalize(original);
  requireThat(text.length > 0 && !text.includes('\0'), 'Payload must be nonempty UTF-8 text without NUL');
  return {
    text,
    metadata: {
      id: file === null ? 'filemaster-public-test-data-v1-complex-lf' : `explicit-sha256-${sha256(text)}`,
      source: file === null ? 'public_fixture' : file,
      sourceBytes: bytes.length, sourceSha256: sha256(bytes),
      normalizedBytes: Buffer.byteLength(text), normalizedSha256: sha256(text), normalization: 'LF',
    },
  };
}

async function writeNewJson(path, value) {
  const file = await open(path, 'wx', 0o600);
  try { await file.writeFile(`${JSON.stringify(value, null, 2)}\n`); await file.sync(); }
  finally { await file.close(); }
}
function validate(config, options, payload) {
  for (const key of ['sessionId', 'sessionGeneration', 'expectedWindowId']) requireThat(typeof config[key] === 'string' && config[key].trim(), `Explicit ${key} is required`);
  for (const key of ['editorAutomationId', 'expectedPeerDeviceId', 'expectedPeerName']) if (config[key] !== undefined) requireThat(typeof config[key] === 'string' && config[key].trim(), `${key} must be a nonempty string`);
  requireThat(isAbsolute(options.output), '--output must be an absolute, new directory');
  requireThat(Number.isInteger(options.rounds) && options.rounds >= 1 && options.rounds <= 1000, 'rounds must be 1–1000');
  requireThat(options.rounds === 1 || options.allowOwnedTextCleanup === true, 'Multiple rounds require explicit --allow-owned-text-cleanup');
  const timeout = config.timeoutMs ?? 120000;
  requireThat(Number.isInteger(timeout) && timeout >= 1000 && timeout <= 600000, 'timeoutMs must be 1000–600000');
  requireThat(typeof payload.text === 'string' && payload.text.length > 0 && !payload.text.includes('\r') && !payload.text.includes('\0') && Buffer.byteLength(payload.text) <= 65536 && payload.metadata.normalizedSha256 === sha256(payload.text), 'Invalid normalized test payload or hash');
}

/** Uses one already constructed client, initializes it once, and never closes/reconnects it.
 * The caller owns close(). A test double is explicitly labelled in the output.
 */
export async function runPasteRounds(client, config, { output, rounds = 30, allowOwnedTextCleanup = false, payload, ...extra } = {}) {
  requireThat(Object.keys(extra).length === 0, 'Unknown runner option');
  payload ??= await loadPayload();
  validate(config, { output, rounds, allowOwnedTextCleanup }, payload);
  await mkdir(output, { recursive: false, mode: 0o700 });
  const runStarted = performance.now();
  const run = { schemaVersion: 1, kind: 'filemaster_mcp_paste_rounds', runId: randomUUID(), createdAt: utc(), transport: client instanceof StdioClient ? 'stdio' : 'test_double', topologyAttested: false, plannedRounds: rounds, target: config, payload: payload.metadata, allowOwnedTextCleanup, measurement: { clock: 'controller_performance.now', start: 'empty target and current focus verified; immediately before input_paste request', end: 'fresh UIA text from the same editor equals payload, before lease release', excludes: ['initialize', 'target preparation and owned-text cleanup', 'lease release'], includes: ['all tool calls and evidence journaling between the core boundaries'], stages: 'ack and osInjection are unavailable; raw native timings, when present, are retained without reinterpretation', acceptance: 'Does not automatically mark any A case or delivery phase passed.' } };
  await writeNewJson(join(output, 'run.json'), run);
  const journal = await open(join(output, 'events.jsonl'), 'wx', 0o600);
  let eventSequence = 0;
  const record = async (event) => { await journal.writeFile(`${JSON.stringify({ sequence: ++eventSequence, observedAt: utc(), ...event })}\n`); await journal.sync(); };
  const observed = [];
  let runError = null;
  let owned = null;
  try {
    await record({ type: 'initialize_intent' });
    const start = performance.now();
    const initialized = await client.initialize();
    await record({ type: 'initialize_result', response: initialized, durationMs: performance.now() - start });
    for (let round = 1; round <= rounds; round++) {
      const attemptStart = performance.now();
      const sample = { round, startedAt: utc(), finishedAt: null, status: 'unknown', reason: null, target: { sessionId: config.sessionId, sessionGeneration: config.sessionGeneration, windowId: config.expectedWindowId, runtimeId: null }, payloadSha256: payload.metadata.normalizedSha256, core: { startedOffsetMs: null, endedOffsetMs: null, completedReadback: false }, durationsMs: { total: null, ack: null, osInjection: null, visibleChange: null, filePersist: null, fileVerify: null }, unavailableStages: { ack: 'No independently timed remote receipt is observable through this compound call.', osInjection: 'No independently timed injection boundary is exposed to this controller; total RPC latency is not injection time.', filePersist: 'Not a file scenario.', fileVerify: 'Not a file scenario.' }, counts: { coreRoundTrips: 0, preparationRoundTrips: 0, cleanupRoundTrips: 0 }, observedUnknown: false, cleanup: { attempted: false, confirmed: false }, operationIds: [], requestIds: [], failureDetails: null };
      let phase = 'preparation';
      let lease = null;
      let coreStart = null;
      let verifiedEditor = null;
      let sampleError = null;
      let effectMayHaveOccurred = false;
      let callSequence = 0;
      const end = performance.now() + (config.timeoutMs ?? 120000);
      const common = { sessionId: config.sessionId, sessionGeneration: config.sessionGeneration, timeoutMs: 8000 };
      async function call(tool, args = {}, mutating = false) {
        const name = `filemaster_${tool}`, arguments_ = { ...common, ...args }, callId = `${round}-${++callSequence}`;
        await record({ type: 'tool_intent', round, phase, callId, tool: name, arguments: arguments_ });
        const started = performance.now();
        sample.counts[`${phase}RoundTrips`]++;
        let response;
        try { response = await client.tool(name, arguments_); }
        catch (error) {
          await record({ type: 'tool_transport_error', round, phase, callId, tool: name, arguments: arguments_, durationMs: performance.now() - started, error: error.message });
          throw new ObservationError(`${name} transport failed; do not replay requestId=${args.requestId ?? 'none'}`, mutating ? 'unknown' : 'fail', { requestId: args.requestId ?? null, transportError: error.message });
        }
        const finished = performance.now();
        await record({ type: 'tool_result', round, phase, callId, tool: name, arguments: arguments_, response, startedOffsetMs: started - runStarted, endedOffsetMs: finished - runStarted, durationMs: finished - started });
        const envelope = response?.structuredContent;
        if (!envelope || typeof envelope !== 'object' || envelope.sessionId !== config.sessionId || envelope.sessionGeneration !== config.sessionGeneration || (response.isError && envelope.status === 'succeeded')) throw new ObservationError(`${name} returned a missing, contradictory, or wrong-target envelope`, mutating ? 'unknown' : 'fail', { requestId: args.requestId ?? null });
        if (envelope.status === 'unknown') sample.observedUnknown = true;
        if (typeof envelope.operationId === 'string' && !sample.operationIds.includes(envelope.operationId)) sample.operationIds.push(envelope.operationId);
        return envelope;
      }
      async function operation(tool, args = {}) {
        const requestId = randomUUID(); sample.requestIds.push(requestId);
        let envelope = await call(tool, { ...args, requestId }, true);
        if (envelope.status === 'unknown') envelope = await call('operation_get', { requestId });
        while (['accepted', 'running'].includes(envelope.status)) {
          if (performance.now() >= end) throw new ObservationError(`Operation remains pending; query requestId=${requestId}, do not replay`, 'unknown', { requestId, operationId: envelope.operationId ?? null });
          await sleep(250); envelope = await call('operation_get', { requestId });
        }
        return successful(envelope, tool);
      }
      async function foreground() {
        const envelope = successful(await call('session_state'), 'session_state');
        const result = envelope.result, session = result?.session, window = result?.foreground?.foregroundWindow ?? result?.foreground;
        requireThat(session && [session.session_generation, session.sessionGeneration, session.generation].includes(config.sessionGeneration), 'Observed session generation changed');
        // The session view is produced on the host: its peer is the controller.
        // remoteDevice identifies the Windows machine actually executing the request.
        if (config.expectedPeerDeviceId) requireThat(result.remoteDevice?.deviceId === config.expectedPeerDeviceId, 'Observed remote device differs from the explicit target');
        if (config.expectedPeerName) requireThat(result.remoteDevice?.name === config.expectedPeerName, 'Observed remote name differs from the explicit target');
        requireThat(window?.windowId === config.expectedWindowId && /(?:^|[\\/])notepad\.exe$/i.test(window.executable ?? '') && Number.isSafeInteger(window.focusVersion), 'Explicit real Notepad target is not foreground or focus version is unavailable');
        return { controlLeaseId: lease, expectedWindowId: config.expectedWindowId, expectedFocusVersion: window.focusVersion };
      }
      const tree = () => call('ui_tree', { windowId: config.expectedWindowId, maxDepth: 16, maxNodes: 2000, maxTextLength: 65536 });
      try {
        await foreground();
        lease = (await operation('control_acquire', { leaseMs: 30000 })).result?.controlLeaseId;
        requireThat(typeof lease === 'string' && lease, 'No control lease was returned');
        let before = await tree();
        let editor = editorOf(before, config, owned?.runtimeId ?? null);
        sample.target.runtimeId = editor.runtimeId;
        if (owned !== null) {
          requireThat(allowOwnedTextCleanup && owned.windowId === config.expectedWindowId && editor.runtimeId === owned.runtimeId && textOf(editor) === owned.text, 'Owned-text cleanup refused: target identity or exact previous text changed');
          // Info() supplies readOnly=false only when the provider exposes ValuePattern.
          // TextPattern-only editors are deliberately not cleared by broad keyboard shortcuts.
          requireThat(editor.readOnly === false, 'Reliable cleanup is unavailable: this editor has no writable ValuePattern');
          await record({ type: 'owned_text_cleanup_authorized', round, windowId: owned.windowId, runtimeId: owned.runtimeId, previousTextSha256: sha256(owned.text), method: 'uia_set_value_empty' });
          const cleared = await operation('ui_action', { ...await foreground(), treeRevision: before.result.treeRevision, nodeId: editor.nodeId, action: 'set_value', value: '' });
          requireThat(cleared.verification === 'verified', 'Owned-text cleanup was not verified by the provider');
          before = await tree(); editor = editorOf(before, config, owned.runtimeId);
          requireThat(textOf(editor) === '', 'Owned-text cleanup fresh readback is not empty');
        } else requireThat(textOf(editor) === '', 'Initial Notepad editor is not empty; existing text will not be cleared');
        const input = await foreground();
        await record({ type: 'core_ready', round, windowId: config.expectedWindowId, runtimeId: editor.runtimeId, payloadSha256: payload.metadata.normalizedSha256 });
        phase = 'core'; coreStart = performance.now(); sample.core.startedOffsetMs = coreStart - runStarted;
        effectMayHaveOccurred = true;
        const pasted = await operation('input_paste', { ...input, text: payload.text, multilinePolicy: 'reject' });
        requireThat(pasted.verification === 'verified' && pasted.completedStage === 'postcondition_verified', 'Paste lacks application-content verification');
        const after = await tree();
        verifiedEditor = editorOf(after, config, editor.runtimeId);
        requireThat(textOf(verifiedEditor) === payload.text, 'Fresh UIA readback differs from the exact payload');
        const finished = performance.now();
        sample.core.endedOffsetMs = finished - runStarted; sample.core.completedReadback = true;
        sample.durationsMs.total = finished - coreStart;
        sample.durationsMs.visibleChange = finished - coreStart;
        // This is time until verified content is observed, not first pixel visibility.
        sample.visibleChangeMeaning = 'Controller elapsed time until fresh UIA content verification, not first rendered pixel.';
        sample.status = 'pass';
        await record({ type: 'core_finished', round, ...sample.core, durationMs: sample.durationsMs.total, contentReadbackMatches: true });
      } catch (error) {
        sampleError = error;
        sample.status = error.status ?? 'fail'; sample.reason = error.message; sample.failureDetails = error.details ?? null;
        if (sample.status === 'unknown') sample.observedUnknown = true;
        if (coreStart !== null && sample.core.endedOffsetMs === null) {
          const finished = performance.now(); sample.core.endedOffsetMs = finished - runStarted; sample.durationsMs.total = finished - coreStart;
        }
        if (effectMayHaveOccurred && !sample.core.completedReadback) sample.requiresObservationBeforeNewInput = true;
        await record({ type: 'round_failure', round, phase, status: sample.status, reason: sample.reason, details: sample.failureDetails, core: sample.core });
      } finally {
        phase = 'cleanup';
        if (lease) {
          sample.cleanup.attempted = true;
          try { await operation('control_release', { controlLeaseId: lease }); sample.cleanup.confirmed = true; }
          catch (error) {
            sample.cleanup.error = error.message;
            sample.cleanup.status = error.status ?? 'fail';
            if (sample.cleanup.status === 'unknown') sample.observedUnknown = true;
            if (!sampleError) { sample.status = error.status ?? 'fail'; sample.reason = `Lease release was not confirmed: ${error.message}`; sample.failureDetails = error.details ?? null; }
            await record({ type: 'lease_release_failure', round, error: error.message, details: error.details ?? null });
          }
        }
      }
      if (sample.observedUnknown && sample.status === 'pass') {
        sample.status = 'unknown';
        sample.reason = 'An unknown result was observed; retain the later query/readback evidence and stop before another round.';
      }
      if (sample.durationsMs.total === null) sample.unavailableStages.total = 'Preparation failed before the core measurement boundary.';
      if (sample.durationsMs.visibleChange === null) sample.unavailableStages.visibleChange = 'Fresh matching UIA content was not observed.';
      sample.attemptDurationMs = performance.now() - attemptStart;
      sample.finishedAt = utc();
      await writeNewJson(join(output, `round-${String(round).padStart(4, '0')}.json`), sample);
      observed.push(sample);
      await record({ type: 'round_saved', round, status: sample.status });
      if (sample.status !== 'pass') break;
      owned = { windowId: config.expectedWindowId, runtimeId: verifiedEditor.runtimeId, text: payload.text };
    }
  } catch (error) {
    runError = error.message;
    // If persistence failed, do not initiate another action to manufacture a completed run.
    try { await record({ type: 'run_failure', error: runError }); } catch { /* Preserve the original error. */ }
  } finally { await journal.close(); }
  const summary = { schemaVersion: 1, runId: run.runId, output, plannedRounds: rounds, attemptedRounds: observed.length, passedRounds: observed.filter((sample) => sample.status === 'pass').length, status: !runError && observed.length === rounds && observed.every((sample) => sample.status === 'pass') ? 'pass' : observed.some((sample) => sample.status === 'unknown') ? 'unknown' : 'fail', error: runError, finishedAt: utc(), elapsedMs: performance.now() - runStarted, acceptance: 'Only these paste/readback observations; ack/osInjection and full A01–A20 gates remain separately assessed.' };
  await writeNewJson(join(output, 'summary.json'), summary);
  return summary;
}

function options(argv) {
  const result = {};
  for (let i = 0; i < argv.length; i++) {
    const key = argv[i];
    if (['--help', '--allow-owned-text-cleanup'].includes(key)) { result[key.slice(2)] = true; continue; }
    requireThat(['--binary', '--config', '--scenario-config', '--output', '--rounds', '--payload-file'].includes(key) && argv[i + 1], `Unknown or missing argument: ${key}`);
    result[key.slice(2)] = argv[++i];
  }
  return result;
}
async function main() {
  const opt = options(process.argv.slice(2));
  if (opt.help) { console.log('node scripts/acceptance/run-paste-rounds.mjs --binary <absolute adapter> --config <desktop client.json> --scenario-config <target.json> --output <new absolute directory> [--rounds 30 --allow-owned-text-cleanup] [--payload-file <absolute UTF-8 text file>]'); return; }
  for (const key of ['binary', 'config', 'scenario-config', 'output']) requireThat(typeof opt[key] === 'string' && isAbsolute(opt[key]), `Absolute --${key} is required`);
  const config = JSON.parse(await readFile(opt['scenario-config'], 'utf8'));
  const payload = await loadPayload(opt['payload-file'] ?? null);
  const settings = { output: opt.output, rounds: opt.rounds === undefined ? 30 : Number(opt.rounds), allowOwnedTextCleanup: opt['allow-owned-text-cleanup'] === true, payload };
  validate(config, settings, payload);
  const client = new StdioClient(opt.binary, opt.config);
  try { const summary = await runPasteRounds(client, config, settings); console.log(JSON.stringify(summary, null, 2)); if (summary.status !== 'pass') process.exitCode = 2; }
  finally { client.close(); }
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main().catch((error) => { console.error(error.message); process.exitCode = 2; });
