// Test transport only. This module never interprets tunneled FileMaster bytes.
import { constants } from 'node:fs';
import { lstat, open } from 'node:fs/promises';
import { dirname, isAbsolute, resolve } from 'node:path';
import { timingSafeEqual } from 'node:crypto';
import { performance } from 'node:perf_hooks';

export const monotonicNow = () => performance.now();

export const PROTOCOL = 'filemaster-test-bridge-v2';
export const AUTH_PREFIX = 'fm-auth.';
export const HOST = '127.0.0.1';
// Listeners use the peer's advertised FileMaster port: discovery reconstructs
// callback endpoints from connection IP + advertised port.
export const PORTS = Object.freeze({ macListen: 39873, windowsTarget: 39873, windowsListen: 39872, macTarget: 39872 });
export const LIMITS = Object.freeze({ streams: 32, pending: 8, poolSize: 4, poolRefillMs: 250, downloads: 2, sockets: 64, frameBytes: 65536, windowBytes: 262144, queueBytes: 1048576, connectMs: 15000, idleMs: 120000, heartbeatMs: 15000, controlIdleMs: 45000 });
export const DIRECTIONS = Object.freeze(['mac_to_windows', 'windows_to_mac']);
export const isId = (value) => typeof value === 'string' && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(value);
export function demand(ok, code) { if (!ok) throw new Error(code); }
export function exactKeys(value, keys) {
  demand(value && typeof value === 'object' && !Array.isArray(value) && Object.keys(value).every((key) => keys.includes(key)), 'invalid_config_keys');
}
export function validateShared(config) {
  demand(typeof config.token === 'string' && /^[0-9a-f]{64}$/.test(config.token), 'invalid_256bit_token');
  demand(Number.isSafeInteger(config.expiresAtMs) && config.expiresAtMs > Date.now() && config.expiresAtMs <= Date.now() + 8 * 3600_000, 'invalid_expiration');
}
export function equalSecret(actual, expected) {
  if (typeof actual !== 'string') return false;
  const a = Buffer.from(actual); const b = Buffer.from(expected);
  return a.length === b.length && timingSafeEqual(a, b);
}
export function protocols(token) { return [PROTOCOL, `${AUTH_PREFIX}${token}`]; }
export function authenticatedProtocol(header, token) {
  if (typeof header !== 'string') return false;
  const parts = header.split(',').map((part) => part.trim());
  return parts.length === 2 && parts.includes(PROTOCOL) && parts.filter((part) => part.startsWith(AUTH_PREFIX)).length === 1
    && equalSecret(parts.find((part) => part.startsWith(AUTH_PREFIX)).slice(AUTH_PREFIX.length), token);
}
export function logEvent(event) { console.log(JSON.stringify({ at: new Date().toISOString(), ...event })); }
export function safeClose(ws, code = 1000) {
  try { if (ws.readyState < 2) ws.close(code, 'bridge closed'); } catch { /* No exception text: it may contain a URL. */ }
  if (typeof ws.terminate === 'function') {
    const timer = setTimeout(() => { if (ws.readyState !== 3) ws.terminate(); }, 1000); timer.unref();
  }
}

// A pool socket carries no application bytes and never opens a target TCP.
// Only the source side may claim it. Claim is single-use, and listeners are
// synchronously detached before its owner attaches the byte bridge.
export function poolSocket(ws, { id, generation, direction, serverSide, limits = LIMITS, logger = logEvent, onReady, onClaim, onClosed }) {
  let state = 'opening'; let timer; const started = monotonicNow();
  // ws is also an EventEmitter: malformed frames can emit an error after the
  // pool listeners detach and before its close handshake has finished.
  ws.addEventListener('error', () => {});
  const initiator = serverSide === (direction === 'mac_to_windows');
  ws.binaryType = 'arraybuffer';
  const envelope = (type, extra = {}) => ({ type, id, generation, direction, ...extra });
  function detach() {
    clearTimeout(timer);
    ws.removeEventListener('open', opened); ws.removeEventListener('message', message);
    ws.removeEventListener('error', failed); ws.removeEventListener('close', closed);
  }
  function close(reason = 'pool_closed') {
    if (state === 'closed' || state === 'claimed') return;
    state = 'closed'; detach(); safeClose(ws, 1011);
    logger({ event: 'pool_closed', poolId: id, direction, reason, durationMs: monotonicNow() - started }); onClosed(reason);
  }
  function send(value) {
    if (ws.readyState !== 1 || ws.bufferedAmount > 4096) { close('pool_send_failed'); return false; }
    try { ws.send(JSON.stringify(value)); return true; } catch { close('pool_send_failed'); return false; }
  }
  function idle() {
    state = 'idle'; clearTimeout(timer);
    timer = setTimeout(() => close('pool_idle_timeout'), limits.idleMs); timer.unref();
    logger({ event: 'pool_ready', poolId: id, direction, durationMs: monotonicNow() - started });
    onReady();
  }
  function opened() {
    if (ws.protocol !== PROTOCOL) { close('wrong_protocol'); return; }
    if (serverSide) send(envelope('park'));
  }
  function failed() { close('pool_ws_error'); }
  function closed() { close('pool_ws_closed'); }
  function message(event) {
    if (typeof event.data !== 'string' || Buffer.byteLength(event.data) > 512) { close('invalid_pool_message'); return; }
    let value; try { value = JSON.parse(event.data); } catch { close('invalid_pool_message'); return; }
    if (!value || value.id !== id || value.generation !== generation || value.direction !== direction) { close('invalid_pool_claim'); return; }
    if (state === 'opening' && Object.keys(value).length === 4 && value.type === (serverSide ? 'parked' : 'park')) {
      if (!serverSide && !send(envelope('parked'))) return;
      idle(); return;
    }
    if (state !== 'idle' || initiator || value.type !== 'claim' || Object.keys(value).length !== 5 || !isId(value.streamId)) { close('invalid_pool_claim'); return; }
    state = 'claimed'; detach();
    logger({ event: 'pool_claimed', poolId: id, id: value.streamId, direction, durationMs: monotonicNow() - started });
    try { if (onClaim(value.streamId) !== true) safeClose(ws, 1011); } catch { safeClose(ws, 1011); }
  }
  ws.addEventListener('open', opened); ws.addEventListener('message', message);
  ws.addEventListener('error', failed); ws.addEventListener('close', closed);
  timer = setTimeout(() => close('pool_handshake_timeout'), limits.connectMs); timer.unref();
  if (ws.readyState === 1) opened();
  return {
    close,
    isIdle: () => state === 'idle',
    claim(streamId) {
      if (state !== 'idle' || !initiator || !isId(streamId)) return false;
      if (!send(envelope('claim', { streamId }))) return false;
      state = 'claimed'; detach();
      logger({ event: 'pool_claimed', poolId: id, id: streamId, direction, durationMs: monotonicNow() - started });
      return true;
    },
  };
}

export async function noLinkPath(path) {
  demand(typeof path === 'string' && isAbsolute(path) && resolve(path) === path, 'absolute_normal_path_required');
  for (let part = path;; part = dirname(part)) {
    const metadata = await lstat(part);
    demand(!metadata.isSymbolicLink(), 'linked_path_rejected');
    if (dirname(part) === part) break;
  }
}
export async function readPrivateConfig(path) {
  await noLinkPath(path);
  const handle = await open(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0));
  try {
    const metadata = await handle.stat();
    demand(metadata.isFile() && metadata.size > 0 && metadata.size <= 32768, 'invalid_config_file');
    if (process.platform !== 'win32') demand((metadata.mode & 0o077) === 0 && metadata.uid === process.getuid(), 'private_config_permissions_required');
    const bytes = Buffer.alloc(32769); const { bytesRead } = await handle.read(bytes, 0, bytes.length, 0);
    demand(bytesRead <= 32768, 'config_too_large');
    return JSON.parse(bytes.subarray(0, bytesRead).toString('utf8'));
  } finally { await handle.close(); }
}

// Both WebSocket implementations implement EventTarget. Credit acknowledgements
// bound queued bytes even though the built-in Windows WebSocket cannot pause reads.
// EOF is distinct from close: a half-closed TCP request can still receive a reply.
export function bridgeSocket(tcp, ws, { id, direction, logger = logEvent, limits = LIMITS, onDone = () => {}, onReady = () => {} }) {
  let done = false; let connected = !tcp.connecting; let localReady = false; let remoteReady = false;
  let localEnd = false; let sentEnd = false; let remoteEnd = false; let tcpClosed = false;
  let queuedBytes = 0; let inFlight = 0; let lastActivity = monotonicNow();
  let bytesToWs = 0; let bytesToTcp = 0; const queue = [];
  const started = monotonicNow();
  let forwarding = false;
  function stage(stage) { logger({ event: 'stream_stage', id, direction, stage, durationMs: monotonicNow() - started }); }
  tcp.pause(); ws.binaryType = 'arraybuffer';
  function finish(reason) {
    if (done) return; done = true; clearInterval(timer); clearTimeout(connectTimer);
    tcp.destroy(); safeClose(ws, reason === 'eof' ? 1000 : 1011);
    logger({ event: 'stream_closed', id, direction, reason, bytesToWs, bytesToTcp, durationMs: monotonicNow() - started });
    onDone(reason);
  }
  function sendControl(value) {
    if (done || ws.readyState !== 1) return false;
    const text = JSON.stringify(value);
    if (ws.bufferedAmount + Buffer.byteLength(text) > limits.queueBytes) { finish('ws_queue_limit'); return false; }
    try { ws.send(text); return true; } catch { finish('ws_send_failed'); return false; }
  }
  function cleanEnd() {
    if (localEnd && sentEnd && remoteEnd && inFlight === 0 && queuedBytes === 0 && tcp.writableFinished && tcp.writableLength === 0 && ws.bufferedAmount === 0) finish('eof');
  }
  function flush() {
    if (done || !localReady || !remoteReady || ws.readyState !== 1) return;
    if (!forwarding) { forwarding = true; stage('forwarding_ready'); onReady(); }
    while (queue.length && inFlight < limits.windowBytes) {
      const next = queue[0]; const length = Math.min(next.length, limits.frameBytes, limits.windowBytes - inFlight);
      if (ws.bufferedAmount + length > limits.queueBytes) { finish('ws_queue_limit'); return; }
      const part = next.subarray(0, length);
      if (length === next.length) queue.shift(); else queue[0] = next.subarray(length);
      queuedBytes -= length; inFlight += length; bytesToWs += length;
      try { ws.send(part); } catch { finish('ws_send_failed'); return; }
    }
    if (queuedBytes || inFlight >= limits.windowBytes || ws.bufferedAmount >= limits.windowBytes) tcp.pause();
    else if (!localEnd && !tcpClosed) tcp.resume();
    if (localEnd && !sentEnd && queuedBytes === 0 && inFlight === 0) sentEnd = sendControl({ type: 'end' });
    cleanEnd();
  }
  function ready() {
    if (done || localReady || !connected || ws.readyState !== 1) return;
    localReady = sendControl({ type: 'ready' }); if (localReady) stage('ready_sent'); flush();
  }
  tcp.on('connect', () => { connected = true; stage('tcp_connected'); ready(); });
  tcp.on('data', (bytes) => {
    if (done) return;
    lastActivity = monotonicNow();
    if (queuedBytes + bytes.length > limits.queueBytes || queue.length >= 64) { finish('tcp_queue_limit'); return; }
    queue.push(bytes); queuedBytes += bytes.length; flush();
  });
  tcp.on('end', () => { localEnd = true; flush(); });
  tcp.on('finish', cleanEnd);
  tcp.on('error', () => finish('tcp_error'));
  tcp.on('close', () => { tcpClosed = true; if (!done && (!localEnd || !remoteEnd)) finish('tcp_closed'); else cleanEnd(); });
  ws.addEventListener('open', ready);
  ws.addEventListener('error', () => finish('ws_error'));
  ws.addEventListener('close', () => {
    if (!done) finish(localEnd && remoteEnd && queuedBytes === 0 && inFlight === 0 && tcp.writableFinished && tcp.writableLength === 0 ? 'eof' : 'ws_closed');
  });
  ws.addEventListener('message', (event) => {
    if (done) return;
    lastActivity = monotonicNow();
    if (typeof event.data === 'string') {
      if (Buffer.byteLength(event.data) > 128) { finish('invalid_control'); return; }
      let message; try { message = JSON.parse(event.data); } catch { finish('invalid_control'); return; }
      if (!message || typeof message !== 'object' || Array.isArray(message)) { finish('invalid_control'); return; }
      if (message.type === 'ready' && Object.keys(message).length === 1 && !remoteReady) { remoteReady = true; stage('peer_ready'); flush(); return; }
      if (!localReady || !remoteReady) { finish('data_before_ready'); return; }
      if (message.type === 'ack' && Object.keys(message).length === 2 && Number.isSafeInteger(message.bytes) && message.bytes > 0 && message.bytes <= limits.frameBytes && message.bytes <= inFlight) { inFlight -= message.bytes; flush(); return; }
      if (message.type === 'end' && Object.keys(message).length === 1 && !remoteEnd) { remoteEnd = true; tcp.end(); cleanEnd(); return; }
      finish('invalid_control'); return;
    }
    if (!(event.data instanceof ArrayBuffer) || !localReady || !remoteReady || remoteEnd) { finish('invalid_data'); return; }
    const bytes = Buffer.from(event.data);
    if (!bytes.length || bytes.length > limits.frameBytes || tcp.writableLength + bytes.length > limits.queueBytes) { finish('tcp_queue_limit'); return; }
    bytesToTcp += bytes.length;
    tcp.write(bytes, (error) => { if (done) return; if (error) finish('tcp_write_failed'); else { sendControl({ type: 'ack', bytes: bytes.length }); cleanEnd(); } });
  });
  const timer = setInterval(() => { if (monotonicNow() - lastActivity > limits.idleMs) finish('idle_timeout'); else flush(); }, 20); timer.unref();
  const connectTimer = setTimeout(() => { if (!localReady || !remoteReady) finish('connect_timeout'); }, limits.connectMs); connectTimer.unref();
  ready();
  return { close: (reason = 'shutdown') => finish(reason), snapshot: () => ({ id, direction, done, forwarding, queuedBytes, inFlight, bytesToWs, bytesToTcp }) };
}
