#!/usr/bin/env node
// Windows Node 24: built-in WebSocket + built-in net only; no npm packages.
import net from 'node:net';
import { randomUUID } from 'node:crypto';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { DIRECTIONS, HOST, LIMITS, PORTS, PROTOCOL, bridgeSocket, poolSocket, demand, exactKeys, isId, logEvent, monotonicNow, protocols, readPrivateConfig, safeClose, validateShared } from './tunnel-bridge-common.mjs';

export function validateClientConfig(config, allowLoopback = false) {
  exactKeys(config, ['token', 'expiresAtMs', 'baseUrl']); validateShared(config);
  demand(typeof config.baseUrl === 'string', 'base_url_required');
  const url = new URL(config.baseUrl);
  demand(!url.username && !url.password && !url.search && !url.hash && url.pathname === '/', 'origin_only_required');
  const production = url.protocol === 'https:' && /^[a-z0-9-]+\.trycloudflare\.com$/.test(url.hostname) && (!url.port || url.port === '443');
  const localTest = allowLoopback && url.protocol === 'http:' && url.hostname === HOST && Boolean(url.port);
  demand(production || localTest, 'https_quick_tunnel_origin_required');
  return url;
}

// Optional in-process dependencies let localhost tests avoid live FileMaster
// ports. They are not configurable through JSON, arguments or the relay protocol.
export async function startBridgeClient(config, dependencies = {}) {
  const base = validateClientConfig(config, dependencies.allowLoopback === true);
  const logger = dependencies.logger ?? logEvent; const limits = dependencies.limits ?? LIMITS;
  const NativeWebSocket = dependencies.WebSocket ?? globalThis.WebSocket;
  demand(typeof NativeWebSocket === 'function', 'builtin_websocket_required');
  const connectTarget = dependencies.connectTarget ?? (() => net.createConnection({ host: HOST, port: PORTS.windowsTarget, allowHalfOpen: true }));
  const streams = new Map(); const pools = new Map(); let generation = null; let ready = false; let stopped = false; let closing; let expiration;
  let helloResolve; let helloReject;
  const hello = new Promise((ok, reject) => { helloResolve = ok; helloReject = reject; });
  const wsUrl = (path) => { const url = new URL(path, base); url.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:'; return url.href; };
  const control = new NativeWebSocket(wsUrl('/control'), protocols(config.token));
  const pendingCount = () => [...streams.values()].filter((entry) => !entry.forwarding).length;
  const listener = net.createServer({ pauseOnConnect: true, allowHalfOpen: true, highWaterMark: limits.frameBytes }, (tcp) => {
    tcp.on('error', () => {});
    if (!ready || stopped || streams.size >= limits.streams || pendingCount() >= limits.pending || Date.now() >= config.expiresAtMs) { tcp.destroy(); return; }
    const entry = { id: randomUUID(), direction: 'windows_to_mac', tcp, forwarding: false, started: monotonicNow() };
    streams.set(entry.id, entry);
    logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'tcp_accepted', durationMs: 0 });
    entry.timer = setTimeout(() => finishEntry(entry, 'stream_pair_timeout'), limits.connectMs); entry.timer.unref();
    tcp.once('close', () => { if (!entry.pipe) finishEntry(entry, 'tcp_closed_before_pair'); });
    takeWaiting();
    if (!entry.ws) logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'waiting_for_pool', durationMs: monotonicNow() - entry.started });
  });
  function finishEntry(entry, reason) {
    if (!streams.has(entry.id)) return;
    clearTimeout(entry.timer);
    if (entry.pipe) entry.pipe.close(reason);
    else {
      streams.delete(entry.id); entry.tcp?.destroy(); entry.ws && safeClose(entry.ws, 1011);
      logger({ event: 'stream_closed', id: entry.id, direction: entry.direction, reason, bytesToWs: 0, bytesToTcp: 0 });
    }
  }
  function attach(entry, ws, tcp) {
    clearTimeout(entry.timer); entry.ws = ws; entry.tcp = tcp;
    entry.pipe = bridgeSocket(tcp, ws, { id: entry.id, direction: entry.direction, logger, limits,
      onReady: () => { entry.forwarding = true; }, onDone: () => streams.delete(entry.id) });
  }
  function releasePool(slot) {
    if (pools.get(slot.id) !== slot) return;
    pools.delete(slot.id);
    if (!stopped && control.readyState === 1 && generation === slot.generation) {
      if (control.bufferedAmount > 4096) { void close('control_queue_limit'); return; }
      try { control.send(JSON.stringify({ type: 'pool_released', id: slot.id, generation })); }
      catch { void close('control_send_failed'); }
    }
  }
  function dropPool(slot, reason) {
    if (pools.get(slot.id) !== slot) return;
    releasePool(slot); slot.pool?.close(reason);
  }
  function takeWaiting() {
    if (stopped || !ready || Date.now() >= config.expiresAtMs) return;
    for (const entry of streams.values()) {
      if (entry.direction !== 'windows_to_mac' || entry.ws) continue;
      const slot = [...pools.values()].find((candidate) => candidate.direction === entry.direction && candidate.pool?.isIdle());
      if (!slot) break;
      if (slot.generation !== generation || !slot.pool.claim(entry.id)) { finishEntry(entry, 'pool_claim_failed'); slot.pool.close(); continue; }
      releasePool(slot);
      if (stopped || !ready) { safeClose(slot.ws, 1011); finishEntry(entry, 'control_closed'); return; }
      logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'pool_assigned', durationMs: monotonicNow() - entry.started });
      attach(entry, slot.ws, entry.tcp);
    }
  }
  function acceptClaim(slot, id) {
    if (pools.get(slot.id) !== slot) return false;
    releasePool(slot);
    if (stopped || !ready || generation !== slot.generation || Date.now() >= config.expiresAtMs || streams.has(id)
      || streams.size >= limits.streams || pendingCount() >= limits.pending) return false;
    const entry = { id, direction: slot.direction, ws: slot.ws, forwarding: false }; streams.set(id, entry);
    logger({ event: 'stream_stage', id, direction: entry.direction, stage: 'target_connect_start', durationMs: 0 });
    try { attach(entry, slot.ws, connectTarget()); } catch { finishEntry(entry, 'target_connect_failed'); }
    return true;
  }
  function openPool(message) {
    const { id, direction } = message;
    if ([...pools.values()].filter((slot) => slot.direction === direction).length >= Math.min(4, limits.poolSize)) { void close('pool_limit'); return; }
    let ws;
    try { ws = new NativeWebSocket(wsUrl(`/pool/${id}`), protocols(config.token)); }
    catch { void close('pool_open_failed'); return; }
    const slot = { id, direction, generation, ws }; pools.set(id, slot);
    slot.pool = poolSocket(ws, { id, generation, direction, serverSide: false, logger, limits,
      onReady: takeWaiting, onClaim: (streamId) => acceptClaim(slot, streamId), onClosed: (reason) => dropPool(slot, reason) });
  }
  async function close(reason = 'shutdown') {
    if (closing) return closing;
    stopped = true; ready = false; clearTimeout(connectTimer); clearTimeout(expiration);
    helloReject(new Error('control_not_ready'));
    closing = (async () => {
      const sockets = new Set([control, ...[...pools.values()].map((slot) => slot.ws), ...[...streams.values()].map((entry) => entry.ws)].filter(Boolean));
      const settled = [...sockets].map((ws) => new Promise((done) => {
        if (ws.readyState === 3) { done(); return; }
        let timer;
        function closed() { clearTimeout(timer); ws.removeEventListener('close', closed); done(); }
        ws.addEventListener('close', closed, { once: true });
        timer = setTimeout(closed, 1000); timer.unref();
      }));
      for (const slot of [...pools.values()]) dropPool(slot, reason);
      for (const entry of [...streams.values()]) finishEntry(entry, reason);
      safeClose(control, 1000);
      // Let the native WebSocket finish its close handshake before an operator
      // shuts down the server; the wait remains bounded on a broken link.
      await Promise.all([new Promise((done) => listener.close(done)), ...settled]);
      logger({ event: 'client_stopped', reason });
    })();
    return closing;
  }
  control.addEventListener('open', () => { if (control.protocol !== PROTOCOL) void close('wrong_protocol'); });
  control.addEventListener('error', () => void close('control_error'));
  control.addEventListener('close', () => void close('control_closed'));
  control.addEventListener('message', (event) => {
    if (stopped || typeof event.data !== 'string' || Buffer.byteLength(event.data) > 512) { void close('invalid_control'); return; }
    let message; try { message = JSON.parse(event.data); } catch { void close('invalid_control'); return; }
    if (!message || typeof message !== 'object' || Array.isArray(message)) { void close('invalid_control'); return; }
    if (message.type === 'hello' && Object.keys(message).length === 2 && isId(message.generation) && generation === null) { generation = message.generation; helloResolve(); return; }
    if (message.type === 'retire' && Object.keys(message).length === 3 && message.generation === generation && isId(message.id) && ready) {
      const slot = pools.get(message.id); if (slot) dropPool(slot, 'pool_retired'); return;
    }
    if (message.type === 'pool' && Object.keys(message).length === 4 && message.generation === generation && isId(message.id)
      && DIRECTIONS.includes(message.direction) && ready && !pools.has(message.id)) { openPool(message); return; }
    void close('invalid_control');
  });
  const connectTimer = setTimeout(() => void close('control_timeout'), Math.max(1, Math.min(limits.connectMs, config.expiresAtMs - Date.now()))); connectTimer.unref();
  try {
    await hello;
    demand(!stopped && Date.now() < config.expiresAtMs, 'expired_or_closed_during_start');
    await new Promise((ok, reject) => {
      listener.once('error', reject);
      listener.listen(dependencies.listenPort ?? PORTS.windowsListen, HOST, () => { listener.off('error', reject); listener.on('error', () => void close('listener_error')); ok(); });
    });
    if (stopped) await new Promise((done) => listener.close(done));
    demand(!stopped && control.readyState === 1 && Date.now() < config.expiresAtMs, 'expired_or_closed_during_start');
    ready = true; control.send(JSON.stringify({ type: 'ready', generation })); clearTimeout(connectTimer);
    expiration = setTimeout(() => void close('expired'), config.expiresAtMs - Date.now()); expiration.unref();
  } catch (error) { await close('start_failed'); throw error; }
  logger({ event: 'client_listening', tcpPort: listener.address().port });
  return { close, address: () => ({ tcpPort: listener.address()?.port }), snapshot: () => ({ activeStreams: streams.size, pending: pendingCount(), poolSockets: pools.size, poolReady: Object.fromEntries(DIRECTIONS.map((direction) => [direction, [...pools.values()].filter((slot) => slot.direction === direction && slot.pool?.isIdle()).length])), ready, stopped }) };
}

async function main() {
  demand(Number(process.versions.node.split('.')[0]) >= 24, 'node_24_required');
  demand(process.argv.length === 4 && process.argv[2] === '--config', 'usage_config_required');
  const client = await startBridgeClient(await readPrivateConfig(resolve(process.argv[3])));
  process.once('SIGINT', () => void client.close()); process.once('SIGTERM', () => void client.close());
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main().catch(() => { console.error('{"event":"fatal","code":"invalid_configuration_or_startup"}'); process.exitCode = 1; });
