#!/usr/bin/env node
/** A real stdio MCP client. No simulated responses and no implicit remote target. */
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { readFile, writeFile, mkdir, lstat } from 'node:fs/promises';
import { createReadStream } from 'node:fs';
import { createHash, randomUUID } from 'node:crypto';
import { isAbsolute, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

export class StdioClient {
  constructor(binary, config, timeoutMs = 45000) {
    this.sequence = 0;
    this.pending = new Map();
    this.timeoutMs = timeoutMs;
    this.child = spawn(binary, ['--config', config], { stdio: ['pipe', 'pipe', 'pipe'], shell: false });
    this.stderrBytes = 0;
    // Never persist stderr: a launch failure is reported without credential/config contents.
    this.child.stderr.on('data', (chunk) => { this.stderrBytes += chunk.length; });
    this.child.stdin.on('error', () => this.failAll(new Error('MCP stdin failed; query requestId before replay')));
    this.child.stdout.on('error', () => this.failAll(new Error('MCP stdout failed; execution state is unknown')));
    this.lines = createInterface({ input: this.child.stdout, crlfDelay: Infinity });
    this.lines.on('line', (line) => {
      let value;
      try { value = JSON.parse(line); } catch { this.failAll(new Error('Adapter emitted non-JSON stdout')); return; }
      if (!Object.hasOwn(value, 'id')) return;
      const item = this.pending.get(value.id);
      if (!item) return;
      clearTimeout(item.timer); this.pending.delete(value.id);
      if (value.error) item.reject(new Error(`MCP protocol error ${value.error.code}: ${value.error.message}`));
      else item.resolve(value.result);
    });
    this.child.on('error', () => this.failAll(new Error('Cannot start MCP adapter')));
    this.child.on('exit', (code) => this.failAll(new Error(`MCP adapter exited (${code}); stderr bytes=${this.stderrBytes}`)));
  }
  failAll(error) { for (const item of this.pending.values()) { clearTimeout(item.timer); item.reject(error); } this.pending.clear(); }
  request(method, params) {
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(new Error(`MCP response timeout for ${method}; do not replay side effects`)); }, this.timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, ...(params === undefined ? {} : { params }) })}\n`, (error) => {
        if (error) { clearTimeout(timer); this.pending.delete(id); reject(new Error('MCP stdin closed; execution state is unknown')); }
      });
    });
  }
  async initialize() {
    const result = await this.request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'filemaster-verification-client', version: '1.0.0' } });
    if (!['2025-06-18', '2025-11-25'].includes(result.protocolVersion)) throw new Error('Unsupported negotiated MCP protocol version');
    this.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
    return result;
  }
  tool(name, args) { return this.request('tools/call', { name, arguments: args }); }
  close() { this.child.stdin.end(); this.lines.close(); this.child.kill(); this.failAll(new Error('Client closed')); }
}

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const normalize = (text) => text.replace(/\r\n?/g, '\n');
const payload = 'FileMaster 中文验收 🌙 "引号" \\测试\\修复包\n\n第二行：没有追加回车';
function demand(condition, message) { if (!condition) throw new Error(message); }
function extract(response) { demand(response?.structuredContent && typeof response.structuredContent === 'object', 'Missing structuredContent'); return response.structuredContent; }
function passed(envelope) { demand(envelope.status === 'succeeded', `${envelope.error?.code ?? envelope.status}: ${envelope.error?.message ?? 'operation did not succeed'}`); return envelope; }
function one(nodes, predicate, label) { const found = nodes.filter(predicate); demand(found.length === 1, `${label}: expected one real UIA node, found ${found.length}`); return found[0]; }
function treeNodes(envelope) { passed(envelope); demand(Array.isArray(envelope.result?.nodes) && !envelope.result.truncated && !envelope.result.textTruncated, 'UIA tree unavailable or truncated'); return envelope.result.nodes; }
function nodeText(node) { demand(!node.password && !node.textTruncated, 'Cannot use password or truncated text as verification'); return normalize(node.text ?? node.name ?? ''); }

export async function runScenario(client, name, config, record = () => {}) {
  demand(['paste', 'file', 'uia'].includes(name), 'Unknown scenario');
  demand(typeof config.sessionId === 'string' && config.sessionId && typeof config.sessionGeneration === 'string' && config.sessionGeneration, 'Explicit sessionId and sessionGeneration are required');
  const common = { sessionId: config.sessionId, sessionGeneration: config.sessionGeneration, timeoutMs: 8000 };
  const timeoutMs = config.timeoutMs ?? 120000;
  demand(Number.isInteger(timeoutMs) && timeoutMs >= 1000 && timeoutMs <= 600000, 'Scenario timeout must be 1–600 seconds');
  const end = Date.now() + timeoutMs;
  async function call(tool, args = {}) {
    const started = Date.now();
    let response;
    try { response = await client.tool(`filemaster_${tool}`, { ...common, ...args }); }
    catch (error) { record({ tool: `filemaster_${tool}`, arguments: { ...common, ...args }, startedAt: started, durationMs: Date.now() - started, transportError: error.message }); throw new Error(`${error.message}; requestId=${args.requestId ?? 'none (read operation)'}`); }
    const envelope = extract(response); record({ tool: `filemaster_${tool}`, arguments: { ...common, ...args }, response, startedAt: started, durationMs: Date.now() - started });
    return envelope;
  }
  async function operation(tool, args = {}) {
    const requestId = randomUUID();
    let result = await call(tool, { ...args, requestId });
    // An unknown result is observed once, never reissued. Persistent unknown stops.
    if (result.status === 'unknown') result = await call('operation_get', { requestId });
    while (['accepted', 'running'].includes(result.status) && !result.result?.transferId) {
      demand(Date.now() < end, `Operation ${requestId} remains pending; query it before any new request`);
      await delay(250); result = await call('operation_get', { requestId });
    }
    return result;
  }
  async function state() { const result = passed(await call('session_state')).result; demand(result?.session, 'No remote session state'); return { ...result, foreground: result.foreground?.foregroundWindow ?? result.foreground }; }
  const initial = await state();
  demand([initial.session.session_generation, initial.session.sessionGeneration, initial.session.generation].includes(config.sessionGeneration), 'Observed session generation differs from explicit target');
  if (name === 'file') {
    demand(typeof config.filePath === 'string' && isAbsolute(config.filePath), 'An explicit absolute filePath is required');
    const stat = await lstat(config.filePath); demand(stat.isFile() && !stat.isSymbolicLink(), 'File demo requires a real regular file');
    const hash = createHash('sha256'); for await (const part of createReadStream(config.filePath)) hash.update(part); const sourceSha256 = hash.digest('hex');
    const args = { paths: [config.filePath], conflictPolicy: 'error', strictResume: true };
    if (config.targetDirectory !== undefined) args.targetDirectory = config.targetDirectory;
    const started = await operation('file_transfer_start', args);
    demand(['running', 'succeeded'].includes(started.status) && started.result?.transferId, 'No queryable transferId returned');
    const transferId = started.result.transferId;
    let result = started;
    while (['accepted', 'running'].includes(result.status)) { demand(Date.now() < end, `Transfer ${transferId} remains pending; query status, do not restart`); await delay(500); result = await call('file_transfer_status', { transferId }); }
    passed(result);
    const receipt = result.result?.remoteReceipt;
    demand(result.verification === 'verified' && receipt?.allVerified === true && receipt.files?.length === 1, 'Missing complete receiver verification receipt');
    demand(receipt.transferId === transferId && typeof result.result.manifestDigest === 'string' && /^[a-f0-9]{64}$/i.test(result.result.manifestDigest) && receipt.manifestDigest === result.result.manifestDigest, 'Receiver receipt does not belong to the requested transfer and manifest');
    const file = receipt.files[0];
    demand(file.hashesMatch && file.sourceSha256 === sourceSha256 && file.destinationSha256 === sourceSha256 && file.bytes === stat.size, 'Independent source hash/size and destination receipt differ');
    demand(typeof file.absolutePath === 'string' && /^(?:[A-Za-z]:[\\/]|\\\\|\/)/.test(file.absolutePath), 'Receipt does not contain an absolute remote path');
    return { status: 'pass', scenario: name, transferId, sourceSha256, bytes: stat.size, absoluteRemotePath: file.absolutePath, receipt };
  }
  demand(typeof config.expectedWindowId === 'string' && config.expectedWindowId, 'Explicit expectedWindowId is required');
  demand(initial.foreground?.windowId === config.expectedWindowId, 'The explicit test window is not currently foreground; no input was sent');
  if (name === 'paste') demand(/(?:^|[\\/])notepad\.exe$/i.test(initial.foreground.executable ?? ''), 'Paste demo only targets verified Notepad executable');
  let lease;
  let outcome;
  let scenarioError;
  try {
    lease = passed(await operation('control_acquire', { leaseMs: 30000 })).result?.controlLeaseId;
    demand(lease, 'No control lease returned');
    async function focused() { const current = await state(); demand(current.foreground?.windowId === config.expectedWindowId, 'focus_changed: target window changed'); demand(Number.isInteger(current.foreground.focusVersion), 'Focus version is unavailable'); return { controlLeaseId: lease, expectedWindowId: config.expectedWindowId, expectedFocusVersion: current.foreground.focusVersion }; }
    async function readTree() { return call('ui_tree', { windowId: config.expectedWindowId, maxDepth: 16, maxNodes: 2000, maxTextLength: 65536 }); }
    const before = await readTree();
    const nodes = treeNodes(before);
    if (name === 'paste') {
      const editable = (node) => ['ControlType.Edit', 'ControlType.Document'].includes(node.role) && node.enabled && !node.password && !node.readOnly && (!config.editorAutomationId || node.automationId === config.editorAutomationId);
      const editor = one(nodes, editable, 'Notepad editor');
      demand(typeof editor.runtimeId === 'string' && editor.runtimeId.length > 0, 'Notepad editor runtime identity is unavailable');
      demand(nodeText(editor) === '', 'Notepad editor must be empty; existing content will not be cleared');
      const pasted = passed(await operation('input_paste', { ...await focused(), text: payload, multilinePolicy: 'reject' }));
      demand(pasted.verification === 'verified' && pasted.completedStage === 'postcondition_verified', 'Paste was injected but application content was not verified');
      const after = treeNodes(await readTree());
      const actual = one(after, (node) => node.runtimeId === editor.runtimeId, 'Same Notepad editor runtime identity');
      demand(nodeText(actual) === payload, 'Fresh Notepad UIA readback differs from exact test text');
      outcome = { status: 'pass', scenario: name, operationId: pasted.operationId, text: payload, contentId: createHash('sha256').update(payload).digest('hex'), readbackMatches: true };
    } else {
      one(nodes, (node) => node.automationId === 'fixture.window', 'Isolated FileMaster WPF fixture');
      const editor = one(nodes, (node) => node.automationId === 'fixture.editor' && !node.password && !node.readOnly, 'Fixture editor');
      const counter = one(nodes, (node) => node.automationId === 'fixture.counter', 'Fixture counter');
      const match = /^Count: (\d+)$/.exec(nodeText(counter)); demand(match, 'Fixture counter format is unavailable'); const count = Number(match[1]);
      const set = passed(await operation('ui_action', { ...await focused(), treeRevision: before.result.treeRevision, nodeId: editor.nodeId, action: 'set_value', value: payload }));
      demand(set.verification === 'verified', 'UIA SetValue did not verify readback');
      const changed = await readTree(); const changedNodes = treeNodes(changed);
      demand(nodeText(one(changedNodes, (node) => node.automationId === 'fixture.editor', 'Fixture editor readback')) === payload, 'Fixture editor readback differs');
      const button = one(changedNodes, (node) => node.automationId === 'fixture.increment' && node.enabled && node.visible, 'Fixture increment button');
      const invoked = passed(await operation('ui_action', { ...await focused(), treeRevision: changed.result.treeRevision, nodeId: button.nodeId, action: 'invoke' }));
      // Invoke success itself remains unverified. A separate fresh tree supplies the proof.
      let actual;
      const verifyUntil = Math.min(end, Date.now() + 3000);
      do { const observed = treeNodes(await readTree()); actual = nodeText(one(observed, (node) => node.automationId === 'fixture.counter', 'Fixture counter readback')); if (actual === `Count: ${count + 1}`) break; await delay(100); } while (Date.now() < verifyUntil);
      demand(actual === `Count: ${count + 1}`, `Invoke effect not verified: ${actual}`);
      outcome = { status: 'pass', scenario: name, setOperationId: set.operationId, invokeOperationId: invoked.operationId, textReadbackMatches: true, beforeCount: count, afterCount: count + 1, verificationMethod: 'fresh UIA tree after each action' };
    }
  } catch (error) { scenarioError = error; }
  finally {
    if (lease) { try { passed(await operation('control_release', { controlLeaseId: lease })); } catch (error) { if (!scenarioError) scenarioError = new Error(`Release not confirmed: ${error.message}`); else record({ cleanupError: error.message }); } }
  }
  if (scenarioError) throw scenarioError;
  return outcome;
}

function options(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const key = argv[i]; if (key === '--list-tools' || key === '--help') { out[key.slice(2)] = true; continue; }
    demand(['--binary', '--config', '--request-file', '--scenario', '--scenario-config', '--output'].includes(key) && argv[i + 1], `Unknown/missing argument: ${key}`);
    out[key.slice(2)] = argv[++i];
  }
  return out;
}
async function main() {
  const opt = options(process.argv.slice(2));
  if (opt.help) { console.log('node scripts/mcp-client.mjs --binary <absolute adapter> --config <desktop client.json> [--list-tools | --request-file <tool+arguments.json> | --scenario paste|file|uia --scenario-config <json>] [--output <new evidence directory>]'); return; }
  demand(opt.binary && opt.config && isAbsolute(opt.binary) && isAbsolute(opt.config), 'Absolute --binary and --config paths are required');
  demand([Boolean(opt['list-tools']), Boolean(opt['request-file']), Boolean(opt.scenario)].filter(Boolean).length <= 1, 'Choose one client mode');
  const evidence = { startedAt: new Date().toISOString(), actualTransport: 'stdio', events: [] };
  let output;
  if (opt.output) { output = resolve(opt.output); await mkdir(output, { recursive: false, mode: 0o700 }); }
  const client = new StdioClient(opt.binary, opt.config);
  try {
    evidence.initialize = await client.initialize();
    if (opt['list-tools']) evidence.result = await client.request('tools/list');
    else if (opt.scenario) {
      demand(opt['scenario-config'], '--scenario-config is required');
      const config = JSON.parse(await readFile(opt['scenario-config'], 'utf8'));
      evidence.result = await runScenario(client, opt.scenario, config, (event) => evidence.events.push(event));
    } else {
      const request = opt['request-file'] ? JSON.parse(await readFile(opt['request-file'], 'utf8')) : { tool: 'filemaster_sessions_list', arguments: {} };
      demand(typeof request.tool === 'string' && request.arguments && typeof request.arguments === 'object' && !Array.isArray(request.arguments), 'Request file must contain tool and arguments');
      evidence.request = request;
      evidence.result = await client.tool(request.tool, request.arguments);
      if (evidence.result.isError) process.exitCode = 2;
    }
  } catch (error) { evidence.result = { status: 'fail', error: error.message, recovery: 'Inspect/query existing operation IDs before any new side-effecting request.' }; process.exitCode = 2; }
  finally { client.close(); }
  evidence.completedAt = new Date().toISOString();
  let imageIndex = 0;
  async function redactImages(value) {
    if (!value || typeof value !== 'object') return;
    if (value.type === 'image' && typeof value.data === 'string') {
      const data = value.data; delete value.data;
      if (output && ['image/png', 'image/jpeg', 'image/webp'].includes(value.mimeType)) {
        const ext = { 'image/png': 'png', 'image/jpeg': 'jpg', 'image/webp': 'webp' }[value.mimeType];
        const path = resolve(output, `capture-${++imageIndex}.${ext}`); await writeFile(path, Buffer.from(data, 'base64'), { flag: 'wx', mode: 0o600 }); value.savedPath = path;
      } else value.imageOmitted = true;
    }
    for (const child of Object.values(value)) if (child && typeof child === 'object') await redactImages(child);
  }
  await redactImages(evidence);
  if (output) await writeFile(resolve(output, 'result.json'), JSON.stringify(evidence, null, 2), { flag: 'wx', mode: 0o600 });
  console.log(JSON.stringify(evidence, null, 2));
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error) => { console.error(error.message); process.exitCode = 2; });
}
