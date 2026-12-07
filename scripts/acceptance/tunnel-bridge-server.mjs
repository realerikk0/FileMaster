#!/usr/bin/env node
// Loopback-only acceptance bridge. Cloudflare setup is intentionally external.
import http from 'node:http';
import net from 'node:net';
import { constants, createReadStream } from 'node:fs';
import { open, realpath } from 'node:fs/promises';
import { pipeline } from 'node:stream/promises';
import { randomUUID } from 'node:crypto';
import { dirname, isAbsolute, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { DIRECTIONS, HOST, LIMITS, PORTS, PROTOCOL, authenticatedProtocol, bridgeSocket, poolSocket, demand, equalSecret, exactKeys, isId, logEvent, monotonicNow, noLinkPath, readPrivateConfig, safeClose, validateShared } from './tunnel-bridge-common.mjs';

export function validateServerConfig(config) {
  exactKeys(config, ['token', 'expiresAtMs', 'httpPort', 'wsModulePath', 'downloads']); validateShared(config);
  demand(Number.isInteger(config.httpPort) && config.httpPort >= 1024 && config.httpPort <= 65535 && ![39871, 39872, 39873].includes(config.httpPort), 'invalid_http_port');
  demand(typeof config.wsModulePath === 'string' && isAbsolute(config.wsModulePath), 'absolute_ws_module_required');
  demand(Array.isArray(config.downloads) && config.downloads.length <= 16, 'invalid_downloads');
  const names = new Set(); const paths = new Set();
  for (const entry of config.downloads) {
    exactKeys(entry, ['name', 'path']);
    demand(typeof entry.name === 'string' && /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/.test(entry.name) && !entry.name.includes('..') && !names.has(entry.name), 'invalid_download_name');
    demand(typeof entry.path === 'string' && isAbsolute(entry.path) && !paths.has(entry.path), 'invalid_download_path');
    names.add(entry.name); paths.add(entry.path);
  }
}

async function packageWebSocketServer(config) {
  const repo = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
  const modulePath = await realpath(config.wsModulePath);
  demand(modulePath.startsWith(`${repo}${sep}artifacts${sep}`) && modulePath.endsWith(`${sep}node_modules${sep}ws${sep}wrapper.mjs`), 'ws_must_be_in_artifacts_prefix');
  return (await import(pathToFileURL(modulePath).href)).WebSocketServer;
}

// The optional dependencies are in-process test seams only. No target, host or
// TCP port override is accepted by private JSON, HTTP, control messages or WS.
export async function startBridgeServer(config, dependencies = {}) {
  validateServerConfig(config);
  const logger = dependencies.logger ?? logEvent;
  const limits = dependencies.limits ?? LIMITS;
  const WebSocketServer = dependencies.WebSocketServer ?? await packageWebSocketServer(config);
  const connectTarget = dependencies.connectTarget ?? (() => net.createConnection({ host: HOST, port: PORTS.macTarget, allowHalfOpen: true }));
  const pinned = new Map(); const streams = new Map(); const pools = new Map(); const httpSockets = new Set(); const activeDownloads = new Set();
  const stats = { authenticationRejected: 0, routeRejected: 0, limitRejected: 0, downloads: 0, downloadedBytes: 0, tcpAccepted: 0 };
  let control = null; let stopped = false; let closing; let downloadSlots = 0; let expiration; let refillTimer;
  try {
    for (const entry of config.downloads) {
      await noLinkPath(entry.path);
      const handle = await open(entry.path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0));
      const metadata = await handle.stat();
      if (!metadata.isFile() || !Number.isSafeInteger(metadata.size)) { await handle.close(); throw new Error('download_must_be_regular'); }
      pinned.set(`/download/${entry.name}`, { name: entry.name, handle, metadata });
    }
  } catch (error) { await Promise.allSettled([...pinned.values()].map((entry) => entry.handle.close())); throw error; }

  function deny(response, status = 403) {
    response.writeHead(status, { 'Content-Type': 'text/plain', 'Content-Length': 7, 'Connection': 'close', 'Cache-Control': 'no-store' }); response.end('Denied\n');
  }
  const server = http.createServer({ maxHeaderSize: 8192, headersTimeout: 5000, requestTimeout: 15000, keepAliveTimeout: 1000 }, async (request, response) => {
    let reserved = false;
    try {
      if (stopped || Date.now() >= config.expiresAtMs || !equalSecret(request.headers.authorization, `Bearer ${config.token}`)) { stats.authenticationRejected++; deny(response, 401); return; }
      if (!['GET', 'HEAD'].includes(request.method) || request.headers['transfer-encoding'] || Number(request.headers['content-length'] ?? 0) !== 0 || request.headers.range) { stats.routeRejected++; deny(response, 405); return; }
      // Exact raw request-target lookup: no decode, path join, query or traversal.
      const entry = pinned.get(request.url);
      if (!entry) { stats.routeRejected++; deny(response, 404); return; }
      if (downloadSlots >= limits.downloads) { stats.limitRejected++; deny(response, 429); return; }
      downloadSlots++; reserved = true; // Reserve before the first await.
      const current = await entry.handle.stat();
      if (current.dev !== entry.metadata.dev || current.ino !== entry.metadata.ino || current.size !== entry.metadata.size || current.mtimeMs !== entry.metadata.mtimeMs) { deny(response, 409); return; }
      response.writeHead(200, { 'Content-Type': 'application/octet-stream', 'Content-Length': entry.metadata.size, 'Content-Disposition': `attachment; filename="${entry.name}"`, 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff' });
      if (request.method === 'HEAD' || entry.metadata.size === 0) { response.end(); return; }
      const stream = createReadStream(null, { fd: entry.handle.fd, autoClose: false, start: 0, end: entry.metadata.size - 1, highWaterMark: limits.frameBytes });
      const transfer = { response, stream }; activeDownloads.add(transfer); stats.downloads++;
      let bytes = 0; stream.on('data', (chunk) => { bytes += chunk.length; });
      response.once('close', () => { if (!response.writableFinished) stream.destroy(); });
      let reason = 'complete';
      try { await pipeline(stream, response); } catch { reason = 'download_closed'; }
      finally { activeDownloads.delete(transfer); stats.downloadedBytes += bytes; logger({ event: 'download_closed', file: entry.name, bytes, reason }); }
    } catch { if (!response.headersSent) deny(response, 500); else response.destroy(); }
    finally { if (reserved) downloadSlots--; }
  });
  server.maxHeadersCount = 32;
  server.setTimeout(30000, (socket) => socket.destroy());
  server.on('connection', (socket) => {
    if (httpSockets.size >= limits.sockets || stopped) { stats.limitRejected++; socket.destroy(); return; }
    httpSockets.add(socket); socket.on('error', () => {}); socket.once('close', () => httpSockets.delete(socket));
  });
  server.on('clientError', (_error, socket) => socket.destroy());
  const wsOptions = { noServer: true, perMessageDeflate: false, maxFragments: 16, maxBufferedChunks: 32, closeTimeout: 1000, handleProtocols: () => PROTOCOL };
  const controlWss = new WebSocketServer({ ...wsOptions, maxPayload: 4096 });
  const dataWss = new WebSocketServer({ ...wsOptions, maxPayload: limits.frameBytes });
  controlWss.on('error', () => {}); dataWss.on('error', () => {});
  const pendingCount = () => [...streams.values()].filter((entry) => !entry.forwarding).length;
  function logPoolState(event, slot, reason) {
    logger({ event, poolId: slot.id, direction: slot.direction, finished: Boolean(slot.finished),
      peerReleased: Boolean(slot.peerReleased), upgradeStarted: Boolean(slot.claimed), hasServerWs: Boolean(slot.ws),
      ...(reason ? { reason } : {}) });
  }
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
    if (pools.get(slot.id) !== slot || !slot.finished || !slot.peerReleased) return;
    pools.delete(slot.id); clearTimeout(slot.timer); schedulePools();
  }
  function awaitPoolRelease(slot) {
    clearTimeout(slot.timer);
    if (slot.finished && slot.peerReleased) { releasePool(slot); return; }
    slot.timer = setTimeout(() => {
      if (pools.get(slot.id) === slot && control?.generation === slot.generation) {
        logPoolState('pool_release_wait_timeout', slot, 'pool_release_timeout');
        loseControl(control, 'pool_release_timeout');
      }
    }, limits.connectMs); slot.timer.unref();
  }
  function consumedPool(slot) {
    slot.finished = true; awaitPoolRelease(slot);
  }
  function dropPool(slot, reason) {
    if (pools.get(slot.id) !== slot) return;
    clearTimeout(slot.timer);
    const force = stopped || !control || control.generation !== slot.generation;
    if (force) pools.delete(slot.id);
    if (!slot.finished || force) {
      slot.finished = true;
      logPoolState('pool_retired', slot, reason);
      if (slot.pool) slot.pool.close(reason); else if (slot.ws) safeClose(slot.ws, 1011);
      // Ordered retirement on the control channel prevents a replacement offer
      // from overtaking a delayed close/claim on a different WebSocket.
      if (!force) {
        try { control.ws.send(JSON.stringify({ type: 'retire', id: slot.id, generation: slot.generation })); }
        catch { loseControl(control, 'control_send_failed'); return; }
      }
    }
    if (!force) awaitPoolRelease(slot);
  }
  function schedulePools() {
    if (stopped || !control?.ready || refillTimer) return;
    refillTimer = setTimeout(() => { refillTimer = null; replenish(); }, limits.poolRefillMs); refillTimer.unref();
  }
  function replenish() {
    if (stopped || !control?.ready || Date.now() >= config.expiresAtMs) return;
    const current = control;
    for (const direction of DIRECTIONS) {
      let count = [...pools.values()].filter((slot) => slot.direction === direction).length;
      while (count++ < Math.min(4, limits.poolSize)) {
        const slot = { id: randomUUID(), generation: current.generation, direction, claimed: false };
        pools.set(slot.id, slot); // Includes offers and connecting sockets in the cap.
        logPoolState('pool_offered', slot);
        slot.timer = setTimeout(() => {
          logPoolState('pool_open_wait_timeout', slot, 'pool_open_timeout');
          dropPool(slot, 'pool_open_timeout');
        }, limits.connectMs); slot.timer.unref();
        if (current.ws.bufferedAmount > 4096) { loseControl(current, 'control_queue_limit'); return; }
        try { current.ws.send(JSON.stringify({ type: 'pool', id: slot.id, generation: slot.generation, direction })); }
        catch { loseControl(current, 'control_send_failed'); return; }
      }
    }
  }
  function takeWaiting() {
    if (stopped || !control?.ready || Date.now() >= config.expiresAtMs) return;
    for (const entry of streams.values()) {
      if (entry.direction !== 'mac_to_windows' || entry.ws) continue;
      const slot = [...pools.values()].find((candidate) => candidate.direction === entry.direction && !candidate.finished && !candidate.peerReleased && candidate.pool?.isIdle());
      if (!slot) break;
      if (slot.generation !== control.generation || !slot.pool.claim(entry.id)) { finishEntry(entry, 'pool_claim_failed'); slot.pool.close(); continue; }
      consumedPool(slot);
      logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'pool_assigned', durationMs: monotonicNow() - entry.started });
      attach(entry, slot.ws, entry.tcp); schedulePools();
    }
  }
  function acceptClaim(slot, id) {
    if (pools.get(slot.id) !== slot) return false;
    consumedPool(slot);
    if (stopped || !control?.ready || control.generation !== slot.generation || Date.now() >= config.expiresAtMs || streams.has(id)
      || streams.size >= limits.streams || pendingCount() >= limits.pending) { stats.limitRejected++; return false; }
    const entry = { id, direction: slot.direction, generation: slot.generation, ws: slot.ws, forwarding: false };
    streams.set(id, entry);
    logger({ event: 'stream_stage', id, direction: entry.direction, stage: 'target_connect_start', durationMs: 0 });
    try { attach(entry, slot.ws, connectTarget()); } catch { finishEntry(entry, 'target_connect_failed'); }
    return true;
  }
  function loseControl(current, reason) {
    if (control !== current) return;
    control = null; clearTimeout(current.timer); clearTimeout(refillTimer); refillTimer = null; safeClose(current.ws, 1011);
    for (const slot of [...pools.values()]) dropPool(slot, reason);
    for (const entry of [...streams.values()]) finishEntry(entry, reason);
    logger({ event: 'control_closed', reason });
  }
  function rejectUpgrade(socket, status = 403) {
    socket.end(`HTTP/1.1 ${status} Denied\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
    const timer = setTimeout(() => socket.destroy(), 1000); timer.unref();
  }
  server.on('upgrade', (request, socket, head) => {
    if (stopped || Date.now() >= config.expiresAtMs || request.method !== 'GET' || request.headers.origin || !authenticatedProtocol(request.headers['sec-websocket-protocol'], config.token)) { stats.authenticationRejected++; rejectUpgrade(socket); return; }
    const path = request.url;
    if (path === '/control') {
      if (control) { stats.limitRejected++; rejectUpgrade(socket, 409); return; }
      controlWss.handleUpgrade(request, socket, head, (ws) => {
        const current = { ws, generation: randomUUID(), ready: false, pongAt: monotonicNow(), timer: null }; control = current;
        ws.on('error', () => loseControl(current, 'control_error'));
        ws.on('close', () => loseControl(current, 'control_closed'));
        ws.on('pong', () => { current.pongAt = monotonicNow(); });
        ws.on('message', (bytes, binary) => {
          if (control !== current || stopped) return;
          if (binary || bytes.length > 256) { loseControl(current, 'invalid_control'); return; }
          let message; try { message = JSON.parse(bytes.toString()); } catch { loseControl(current, 'invalid_control'); return; }
          if (message?.type === 'ready' && message.generation === current.generation && Object.keys(message).length === 2 && !current.ready) {
            current.ready = true; clearTimeout(current.timer); logger({ event: 'control_ready' }); replenish(); return;
          }
          if (message?.type === 'pool_released' && current.ready && message.generation === current.generation && isId(message.id) && Object.keys(message).length === 3) {
            const slot = pools.get(message.id);
            if (slot && !slot.peerReleased) {
              slot.peerReleased = true; logPoolState('pool_release_received', slot);
              // A peer cannot claim before this side has created the WS and
              // completed park/parked. With no local WS, this release therefore
              // abandons an opening attempt; no future local close can finish it.
              if (!slot.ws) dropPool(slot, 'peer_released_before_upgrade');
              else awaitPoolRelease(slot);
            }
            return; // Duplicate release ACKs cannot create a slot or an action.
          }
          loseControl(current, 'invalid_control');
        });
        current.timer = setTimeout(() => loseControl(current, 'control_timeout'), limits.connectMs); current.timer.unref();
        ws.send(JSON.stringify({ type: 'hello', generation: current.generation }));
      }); return;
    }
    if (!control?.ready) { rejectUpgrade(socket, 503); return; }
    const id = typeof path === 'string' && path.startsWith('/pool/') ? path.slice('/pool/'.length) : '';
    const slot = isId(id) ? pools.get(id) : null;
    if (!slot || slot.finished || slot.claimed || slot.generation !== control.generation) { stats.routeRejected++; rejectUpgrade(socket, 404); return; }
    slot.claimed = true; // One upgrade attempt, including a failed handshake.
    logPoolState('pool_upgrade_started', slot);
    dataWss.handleUpgrade(request, socket, head, (ws) => {
      ws.on('error', () => {}); // Also covers rejection before poolSocket owns it.
      if (pools.get(id) !== slot || stopped || !control?.ready || control.generation !== slot.generation) { safeClose(ws, 1011); return; }
      clearTimeout(slot.timer); slot.ws = ws;
      logPoolState('pool_upgraded', slot);
      slot.pool = poolSocket(ws, { id, generation: slot.generation, direction: slot.direction, serverSide: true, logger, limits,
        onReady: takeWaiting, onClaim: (streamId) => acceptClaim(slot, streamId), onClosed: (reason) => dropPool(slot, reason) });
    });
  });

  const listener = net.createServer({ pauseOnConnect: true, allowHalfOpen: true, highWaterMark: limits.frameBytes }, (tcp) => {
    tcp.on('error', () => {});
    if (stopped || !control?.ready || Date.now() >= config.expiresAtMs || streams.size >= limits.streams || pendingCount() >= limits.pending) { stats.limitRejected++; tcp.destroy(); return; }
    const entry = { id: randomUUID(), direction: 'mac_to_windows', generation: control.generation, tcp, forwarding: false, started: monotonicNow() };
    streams.set(entry.id, entry); stats.tcpAccepted++;
    logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'tcp_accepted', durationMs: 0 });
    entry.timer = setTimeout(() => finishEntry(entry, 'stream_pair_timeout'), limits.connectMs); entry.timer.unref();
    tcp.once('close', () => { if (!entry.pipe) finishEntry(entry, 'tcp_closed_before_pair'); });
    takeWaiting();
    if (!entry.ws) logger({ event: 'stream_stage', id: entry.id, direction: entry.direction, stage: 'waiting_for_pool', durationMs: monotonicNow() - entry.started });
  });

  async function close(reason = 'shutdown') {
    if (closing) return closing;
    stopped = true; clearInterval(heartbeat); clearTimeout(expiration); clearTimeout(refillTimer);
    closing = (async () => {
      if (control) loseControl(control, reason);
      for (const slot of [...pools.values()]) dropPool(slot, reason);
      for (const entry of [...streams.values()]) finishEntry(entry, reason);
      for (const transfer of activeDownloads) { transfer.stream.destroy(); transfer.response.destroy(); }
      for (const socket of httpSockets) socket.destroy();
      for (const ws of [...controlWss.clients, ...dataWss.clients]) ws.terminate();
      await Promise.allSettled([new Promise((done) => server.close(done)), new Promise((done) => listener.close(done))]);
      controlWss.close(); dataWss.close();
      await Promise.allSettled([...pinned.values()].map((entry) => entry.handle.close()));
      logger({ event: 'bridge_stopped', reason, ...stats });
    })();
    return closing;
  }
  const heartbeat = setInterval(() => {
    if (!control?.ready) return;
    if (monotonicNow() - control.pongAt > limits.controlIdleMs) { loseControl(control, 'control_heartbeat_timeout'); return; }
    try { control.ws.ping(); for (const slot of pools.values()) if (slot.ws?.readyState === 1) slot.ws.ping(); } catch { loseControl(control, 'control_ping_failed'); }
  }, limits.heartbeatMs); heartbeat.unref();
  function listen(target, port) { return new Promise((ok, reject) => { const error = (err) => reject(err); target.once('error', error); target.listen(port, HOST, () => { target.off('error', error); target.on('error', () => void close('listener_error')); ok(); }); }); }
  try { await listen(server, dependencies.httpPort ?? config.httpPort); await listen(listener, dependencies.listenPort ?? PORTS.macListen); }
  catch (error) { await close('listen_failed'); throw error; }
  if (Date.now() >= config.expiresAtMs) { await close('expired'); throw new Error('expired_during_start'); }
  expiration = setTimeout(() => void close('expired'), config.expiresAtMs - Date.now()); expiration.unref();
  logger({ event: 'bridge_listening', httpPort: server.address().port, tcpPort: listener.address().port });
  return { close, address: () => ({ httpPort: server.address()?.port, tcpPort: listener.address()?.port }), snapshot: () => ({ ...stats, activeStreams: streams.size, pending: pendingCount(), poolSockets: pools.size, poolReady: Object.fromEntries(DIRECTIONS.map((direction) => [direction, [...pools.values()].filter((slot) => slot.direction === direction && !slot.finished && !slot.peerReleased && slot.pool?.isIdle()).length])), activeDownloads: downloadSlots, controlReady: Boolean(control?.ready), sockets: httpSockets.size }) };
}

async function main() {
  demand(process.argv.length === 4 && process.argv[2] === '--config', 'usage_config_required');
  const path = resolve(process.argv[3]); const config = await readPrivateConfig(path);
  demand(!config.downloads?.some((entry) => entry.path === path), 'private_config_cannot_be_downloaded');
  const server = await startBridgeServer(config);
  process.once('SIGINT', () => void server.close()); process.once('SIGTERM', () => void server.close());
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) main().catch(() => { console.error('{"event":"fatal","code":"invalid_configuration_or_startup"}'); process.exitCode = 1; });
