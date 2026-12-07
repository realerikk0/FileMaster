import test from 'node:test';
import assert from 'node:assert/strict';
import net from 'node:net';
import { mkdtemp, writeFile, realpath, rename, symlink, chmod, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { startBridgeServer, validateServerConfig } from './tunnel-bridge-server.mjs';
import { startBridgeClient, validateClientConfig } from './tunnel-bridge-client.mjs';
import { HOST, LIMITS, PORTS, PROTOCOL, authenticatedProtocol, bridgeSocket, protocols, readPrivateConfig } from './tunnel-bridge-common.mjs';

const modulePath = resolve('artifacts/acceptance-bridge-deps/node_modules/ws/wrapper.mjs');
let WebSocketServer;
try { ({ WebSocketServer } = await import(pathToFileURL(modulePath).href)); } catch { /* Optional isolated test dependency: never add it to package.json. */ }
const integration = { skip: WebSocketServer ? false : 'Install ws@8.22.0 only in artifacts/acceptance-bridge-deps to run transport integration tests.' };
const delay = (ms) => new Promise((ok) => setTimeout(ok, ms));
async function until(predicate, milliseconds = 5000) {
  const end = Date.now() + milliseconds;
  while (!predicate()) { assert.ok(Date.now() < end, 'bounded condition timed out'); await delay(10); }
}
function expiry() { return Date.now() + 10 * 60_000; }
async function echoServer() {
  const sockets = new Set();
  const server = net.createServer({ allowHalfOpen: true }, (socket) => {
    sockets.add(socket); socket.on('error', () => {}); socket.once('close', () => sockets.delete(socket)); socket.pipe(socket);
  });
  server.listen(0, HOST); await once(server, 'listening');
  return { port: server.address().port, close: async () => { for (const socket of sockets) socket.destroy(); await new Promise((ok) => server.close(ok)); } };
}
async function setup(t, options = {}) {
  const temporary = await mkdtemp(join(tmpdir(), 'filemaster-bridge-test-')); const directory = await realpath(temporary);
  const token = randomBytes(32).toString('hex'); const events = []; const logger = (event) => events.push(event);
  const targetConnections = { mac: 0, windows: 0 }; const upgrades = [];
  const file = join(directory, 'public-fixture.bin'); await writeFile(file, options.downloadBytes ?? Buffer.from('public download fixture\0\xff'));
  const mac = await echoServer(); const windows = await echoServer();
  const config = { token, expiresAtMs: options.expiresAtMs ?? expiry(), httpPort: 49870, wsModulePath: modulePath, downloads: [{ name: 'fixture.bin', path: file }] };
  const connect = (port) => net.createConnection({ host: HOST, port, allowHalfOpen: true });
  class DelayedServer extends WebSocketServer {
    handleUpgrade(request, socket, head, callback) {
      if (!request.url.startsWith('/pool/')) return super.handleUpgrade(request, socket, head, callback);
      upgrades.push(Date.now());
      if (upgrades.length <= (options.failPoolUpgrades ?? 0)) {
        socket.end('HTTP/1.1 503 Test Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
        return;
      }
      const connected = (ws) => {
        if (options.claimDelayMs) {
          const originalSend = ws.send.bind(ws); let queued = null; let delayed;
          ws.send = (...args) => {
            if (queued) { queued.push(args); return; }
            if (typeof args[0] === 'string' && JSON.parse(args[0]).type === 'claim') {
              queued = [args]; delayed = setTimeout(() => {
                const messages = queued; queued = null;
                if (ws.readyState === 1) for (const message of messages) originalSend(...message);
              }, options.claimDelayMs); delayed.unref(); return;
            }
            originalSend(...args);
          };
          ws.once('close', () => { clearTimeout(delayed); queued = null; });
        }
        callback(ws);
      };
      if (!options.handshakeDelayMs) return super.handleUpgrade(request, socket, head, connected);
      const timer = setTimeout(() => { if (!socket.destroyed) super.handleUpgrade(request, socket, head, connected); }, options.handshakeDelayMs); timer.unref();
    }
  }
  const server = await startBridgeServer(config, { WebSocketServer: DelayedServer, httpPort: 0, listenPort: 0, logger, limits: options.limits ?? LIMITS, connectTarget: () => { targetConnections.mac++; return connect(options.refusedPort ?? mac.port); } });
  const baseUrl = `http://${HOST}:${server.address().httpPort}`;
  class DelayedClient extends WebSocket {
    constructor(...args) {
      super(...args); this.queued = null;
      this.addEventListener('close', () => { clearTimeout(this.delayed); this.queued = null; });
    }
    send(data) {
      if (this.queued) { this.queued.push(data); return; }
      if (options.clientClaimDelayMs && typeof data === 'string' && JSON.parse(data).type === 'claim') {
        this.queued = [data]; this.delayed = setTimeout(() => {
          const messages = this.queued; this.queued = null;
          if (this.readyState === 1) for (const message of messages) super.send(message);
        }, options.clientClaimDelayMs); this.delayed.unref(); return;
      }
      super.send(data);
    }
  }
  let client;
  t.after(async () => { await client?.close(); await server.close(); await mac.close(); await windows.close(); await rm(temporary, { recursive: true, force: true }); });
  if (!options.manual) {
    client = await startBridgeClient({ token, expiresAtMs: config.expiresAtMs, baseUrl }, { WebSocket: DelayedClient, allowLoopback: true, listenPort: 0, logger, limits: options.limits ?? LIMITS, connectTarget: () => { targetConnections.windows++; return connect(options.refusedPort ?? windows.port); } });
    await until(() => server.snapshot().controlReady);
    if (options.waitPools !== false) await until(() => Object.values(server.snapshot().poolReady).every((count) => count === (options.limits?.poolSize ?? LIMITS.poolSize)));
  }
  return { server, client, token, baseUrl, events, directory, file, config, targetConnections, upgrades };
}
async function exchange(port, size, seed) {
  const socket = net.createConnection({ host: HOST, port, allowHalfOpen: true });
  const received = createHash('sha256'); const sent = createHash('sha256'); let bytes = 0;
  socket.on('data', (part) => { received.update(part); bytes += part.length; });
  const completed = new Promise((ok, reject) => { socket.once('end', ok); socket.once('error', reject); socket.once('close', () => { if (!socket.readableEnded) reject(new Error('echo closed before EOF')); }); });
  // Register rejection immediately, even while the writer is waiting for drain.
  void completed.catch(() => {});
  const timeout = setTimeout(() => socket.destroy(new Error('echo timeout')), 120000);
  try {
    await once(socket, 'connect');
    for (let offset = 0; offset < size; offset += 65536) {
      const block = Buffer.alloc(Math.min(65536, size - offset));
      for (let i = 0; i < block.length; i++) block[i] = (i * 31 + (i >>> 8) + seed) & 255;
      if (block.length >= 8) block.writeBigUInt64LE(BigInt(offset));
      sent.update(block); if (!socket.write(block)) await once(socket, 'drain');
    }
    socket.end(); // Exercise TCP half-close before the echo has all returned.
    await completed;
    assert.equal(bytes, size); assert.equal(received.digest('hex'), sent.digest('hex'));
    return bytes;
  } finally { clearTimeout(timeout); socket.destroy(); }
}
function wsAddress(base, path) { return base.replace(/^http/, 'ws') + path; }
async function rejectedWebSocket(base, path, offeredProtocols) {
  const ws = offeredProtocols === undefined ? new WebSocket(wsAddress(base, path)) : new WebSocket(wsAddress(base, path), offeredProtocols);
  await new Promise((ok, reject) => {
    const timer = setTimeout(() => { ws.close(); reject(new Error('rejection timed out')); }, 5000);
    ws.addEventListener('open', () => { clearTimeout(timer); ws.close(); reject(new Error('unexpected WebSocket admission')); });
    ws.addEventListener('error', () => { clearTimeout(timer); ok(); });
  });
}
async function manualControl(fixture) {
  const ws = new WebSocket(wsAddress(fixture.baseUrl, '/control'), protocols(fixture.token));
  const messages = [];
  ws.addEventListener('message', (event) => { const message = JSON.parse(event.data); messages.push(message); if (message.type === 'hello') ws.send(JSON.stringify({ type: 'ready', generation: message.generation })); if (message.type === 'retire') ws.send(JSON.stringify({ type: 'pool_released', id: message.id, generation: message.generation })); });
  await until(() => fixture.server.snapshot().controlReady);
  assert.equal(ws.protocol, PROTOCOL);
  return { ws, messages };
}
async function manualPool(fixture, control, direction) {
  await until(() => control.messages.some((message) => message.type === 'pool' && message.direction === direction && !message.used));
  const offer = control.messages.find((message) => message.type === 'pool' && message.direction === direction && !message.used);
  offer.used = true;
  const envelope = { id: offer.id, generation: offer.generation, direction }; const messages = [];
  const ws = new WebSocket(wsAddress(fixture.baseUrl, '/pool/' + offer.id), protocols(fixture.token));
  ws.addEventListener('error', () => {});
  let released = false;
  const release = () => { if (!released && control.ws.readyState === 1) { released = true; control.ws.send(JSON.stringify({ type: 'pool_released', id: offer.id, generation: offer.generation })); } };
  ws.addEventListener('close', release);
  ws.addEventListener('message', (event) => {
    if (typeof event.data !== 'string') return;
    const message = JSON.parse(event.data); messages.push(message);
    if (message.type === 'claim') release();
    if (message.type === 'park') ws.send(JSON.stringify({ type: 'parked', ...envelope }));
  });
  await until(() => messages.some((message) => message.type === 'park') && fixture.server.snapshot().poolReady[direction] > 0);
  return { ws, messages, envelope };
}


test('fixed targets, private configuration and protocol token rules reject broader authority', async () => {
  assert.deepEqual(PORTS, { macListen: 39873, windowsTarget: 39873, windowsListen: 39872, macTarget: 39872 });
  const token = randomBytes(32).toString('hex');
  assert.ok(authenticatedProtocol(protocols(token).join(', '), token));
  assert.equal(authenticatedProtocol(PROTOCOL, token), false);
  assert.equal(authenticatedProtocol(`${protocols(token).join(',')},extra`, token), false);
  assert.throws(() => validateClientConfig({ token, expiresAtMs: expiry(), baseUrl: 'http://example.com' }));
  assert.throws(() => validateClientConfig({ token, expiresAtMs: expiry(), baseUrl: 'https://demo.trycloudflare.com/?secret=x' }));
  assert.throws(() => validateClientConfig({ token, expiresAtMs: expiry(), baseUrl: 'https://demo.trycloudflare.com', targetPort: 22 }));
  assert.throws(() => validateServerConfig({ token: 'weak', expiresAtMs: expiry(), httpPort: 49870, wsModulePath: modulePath, downloads: [] }));
  const raw = await mkdtemp(join(tmpdir(), 'fm-bridge-config-')); const directory = await realpath(raw);
  try {
    const path = join(directory, 'config.json'); await writeFile(path, JSON.stringify({ public: true }), { mode: 0o600 });
    assert.deepEqual(await readPrivateConfig(path), { public: true });
    await symlink(path, join(directory, 'linked.json')); await assert.rejects(readPrivateConfig(join(directory, 'linked.json')));
    if (process.platform !== 'win32') { await chmod(path, 0o644); await assert.rejects(readPrivateConfig(path)); }
  } finally { await rm(raw, { recursive: true, force: true }); }
});

test('real bidirectional TCP/WS echoes 72 MiB each, then isolates four concurrent streams and EOF', integration, async (t) => {
  const fixture = await setup(t);
  const total = await Promise.all([exchange(fixture.server.address().tcpPort, 72 * 1024 * 1024, 17), exchange(fixture.client.address().tcpPort, 72 * 1024 * 1024, 71)]);
  assert.deepEqual(total, [75497472, 75497472]);
  await Promise.all(Array.from({ length: 4 }, (_, index) => exchange(index % 2 ? fixture.client.address().tcpPort : fixture.server.address().tcpPort, 1024 * 1024 + index * 17, index + 9)));
  await until(() => fixture.server.snapshot().activeStreams === 0 && fixture.client.snapshot().activeStreams === 0);
  assert.ok(fixture.events.filter((event) => event.event === 'stream_closed').every((event) => event.reason === 'eof'));
  assert.ok(fixture.events.some((event) => event.bytesToWs === 75497472 && event.bytesToTcp === 75497472));
  assert.equal(JSON.stringify(fixture.events).includes(fixture.token), false);
});

test('HTTP exact whitelist/auth rejects uploads and traversal; pinned file survives path replacement', integration, async (t) => {
  const f = await setup(t, { manual: true }); const headers = { Authorization: `Bearer ${f.token}` };
  assert.equal((await fetch(f.baseUrl + '/download/fixture.bin')).status, 401);
  assert.equal((await fetch(f.baseUrl + '/download/fixture.bin', { headers: { Authorization: 'Bearer wrong' } })).status, 401);
  for (const path of ['/download/fixture.bin?x=1', '/download/%66ixture.bin', '/download/unknown', '/', '/to-mac']) assert.equal((await fetch(f.baseUrl + path, { headers })).status, 404);
  assert.equal((await fetch(f.baseUrl + '/download/fixture.bin', { method: 'POST', headers, body: 'not an upload' })).status, 405);
  const before = Buffer.from(await (await fetch(f.baseUrl + '/download/fixture.bin', { headers })).arrayBuffer());
  await rename(f.file, f.file + '.previous'); await writeFile(f.file, 'other public test content');
  const after = Buffer.from(await (await fetch(f.baseUrl + '/download/fixture.bin', { headers })).arrayBuffer());
  assert.deepEqual(after, before);
  assert.equal((await fetch(f.baseUrl + '/download/fixture.bin', { method: 'HEAD', headers })).status, 200);
  assert.equal(JSON.stringify(f.events).includes(f.token), false);
});

test('concurrent downloads reserve capacity before async stat and release after abort', integration, async (t) => {
  const f = await setup(t, { manual: true, downloadBytes: Buffer.alloc(8 * 1024 * 1024, 47), limits: { ...LIMITS, downloads: 1 } });
  const headers = { Authorization: `Bearer ${f.token}` };
  const responses = await Promise.all(Array.from({ length: 8 }, () => fetch(f.baseUrl + '/download/fixture.bin', { headers })));
  assert.equal(responses.filter((response) => response.status === 200).length, 1);
  assert.equal(responses.filter((response) => response.status === 429).length, 7);
  assert.ok(f.server.snapshot().activeDownloads <= 1);
  await Promise.all(responses.map((response) => response.body?.cancel()));
  await until(() => f.server.snapshot().activeDownloads === 0);
});

test('WS auth/routes, single control, one-use pool and control disconnect fail closed', integration, async (t) => {
  const f = await setup(t, { manual: true });
  await rejectedWebSocket(f.baseUrl, '/control');
  await rejectedWebSocket(f.baseUrl, '/control', protocols(randomBytes(32).toString('hex')));
  await rejectedWebSocket(f.baseUrl, '/control?token=not-supported', protocols(f.token));
  await rejectedWebSocket(f.baseUrl, '/to-mac', protocols(f.token));
  const control = await manualControl(f);
  await rejectedWebSocket(f.baseUrl, '/control', protocols(f.token));
  await rejectedWebSocket(f.baseUrl, '/pool/' + randomUUID(), protocols(f.token));
  const pool = await manualPool(f, control, 'mac_to_windows');
  await rejectedWebSocket(f.baseUrl, '/pool/' + pool.envelope.id, protocols(f.token));
  const tcp = net.createConnection({ host: HOST, port: f.server.address().tcpPort }); tcp.on('error', () => {}); tcp.resume();
  await until(() => pool.messages.some((message) => message.type === 'claim'));
  pool.ws.send('{"type":"ready"}');
  control.ws.close(); await until(() => control.ws.readyState === 3);
  await until(() => f.server.snapshot().activeStreams === 0 && f.server.snapshot().poolSockets === 0 && !f.server.snapshot().controlReady);
  await until(() => tcp.destroyed && pool.ws.readyState === 3);
  const replacement = await manualControl(f);
  await rejectedWebSocket(f.baseUrl, '/pool/' + pool.envelope.id, protocols(f.token));
  replacement.ws.close(); await until(() => replacement.ws.readyState === 3);
  assert.equal(JSON.stringify(f.events).includes(f.token), false);
});

test('pending limit and pairing timeout close unpaired TCP connections', integration, async (t) => {
  const f = await setup(t, { manual: true, limits: { ...LIMITS, pending: 1, connectMs: 250 } });
  const control = await manualControl(f);
  const first = net.createConnection({ host: HOST, port: f.server.address().tcpPort }); first.on('error', () => {});
  await until(() => f.server.snapshot().pending === 1);
  const second = net.createConnection({ host: HOST, port: f.server.address().tcpPort }); second.on('error', () => {});
  await until(() => second.destroyed);
  await until(() => first.destroyed && f.server.snapshot().pending === 0);
  assert.ok(f.events.some((event) => event.reason === 'stream_pair_timeout')); control.ws.close(); await until(() => control.ws.readyState === 3);
});

test('refused fixed targets close both sides within the bounded pairing timeout', integration, async (t) => {
  const unused = await echoServer(); const refusedPort = unused.port; await unused.close();
  const f = await setup(t, { refusedPort, limits: { ...LIMITS, connectMs: 500 } });
  for (const port of [f.server.address().tcpPort, f.client.address().tcpPort]) {
    const tcp = net.createConnection({ host: HOST, port }); tcp.on('error', () => {}); tcp.resume();
    await until(() => tcp.destroyed);
  }
  await until(() => f.server.snapshot().activeStreams === 0 && f.client.snapshot().activeStreams === 0);
  assert.ok(f.events.some((event) => event.reason === 'tcp_error'));
});

test('idle pools reject wrong-generation, wrong-direction, repeated claim and application data', integration, async (t) => {
  const f = await setup(t, { manual: true }); const control = await manualControl(f);
  for (const fault of ['old_generation', 'wrong_direction', 'binary', 'ready', 'ack', 'end']) {
    const pool = await manualPool(f, control, 'windows_to_mac');
    const claim = { type: 'claim', ...pool.envelope, streamId: randomUUID() };
    if (fault === 'old_generation') claim.generation = randomUUID();
    if (fault === 'wrong_direction') claim.direction = 'mac_to_windows';
    pool.ws.send(fault === 'binary' ? Buffer.from('public') : ['ready', 'ack', 'end'].includes(fault) ? JSON.stringify({ type: fault }) : JSON.stringify(claim));
    await until(() => pool.ws.readyState === 3);
    assert.equal(f.targetConnections.mac, 0);
  }
  const pool = await manualPool(f, control, 'windows_to_mac');
  const claim = JSON.stringify({ type: 'claim', ...pool.envelope, streamId: randomUUID() });
  pool.ws.send(claim); pool.ws.send(claim);
  await until(() => pool.ws.readyState === 3 && f.server.snapshot().activeStreams === 0);
  assert.equal(f.targetConnections.mac, 1); // No second target is created by replay.
  control.ws.close(); await until(() => control.ws.readyState === 3);
});

test('claimed streams reject oversized frames, data before ready and forged credit', integration, async (t) => {
  const f = await setup(t, { manual: true }); const control = await manualControl(f);
  for (const fault of ['oversized', 'not_ready', 'bad_ack']) {
    const eventOffset = f.events.length;
    const pool = await manualPool(f, control, 'windows_to_mac');
    pool.ws.send(JSON.stringify({ type: 'claim', ...pool.envelope, streamId: randomUUID() }));
    if (fault === 'not_ready') pool.ws.send(Buffer.from('public'));
    else {
      if (fault === 'bad_ack') await until(() => pool.messages.some((message) => message.type === 'ready'));
      pool.ws.send('{"type":"ready"}');
      if (fault === 'oversized') pool.ws.send(Buffer.alloc(LIMITS.frameBytes + 1));
      else pool.ws.send('{"type":"ack","bytes":1}');
    }
    await until(() => pool.ws.readyState === 3 && f.server.snapshot().activeStreams === 0);
    if (fault === 'bad_ack') assert.ok(f.events.slice(eventOffset).some((event) => event.reason === 'invalid_control'));
  }
  assert.ok(f.events.some((event) => ['invalid_data', 'invalid_control', 'ws_error'].includes(event.reason)));
  control.ws.close(); await until(() => control.ws.readyState === 3);
});

test('expiration closes listeners, idle pools, control and an active stream without refill', integration, async (t) => {
  const f = await setup(t, { expiresAtMs: Date.now() + 700 });
  const tcp = net.createConnection({ host: HOST, port: f.server.address().tcpPort }); tcp.on('error', () => {}); tcp.resume();
  await until(() => f.server.snapshot().activeStreams > 0);
  await until(() => f.client.snapshot().stopped && f.server.snapshot().activeStreams === 0 && tcp.destroyed);
  assert.equal(f.server.address().httpPort, undefined); assert.equal(f.server.address().tcpPort, undefined); assert.equal(f.client.address().tcpPort, undefined);
  assert.ok(f.events.some((event) => event.reason === 'expired'));
  await delay(LIMITS.poolRefillMs + 25);
  assert.equal(f.server.snapshot().poolSockets, 0); assert.equal(f.client.snapshot().poolSockets, 0);
});

test('local queue guard closes without retaining oversized buffers', () => {
  class FullWebSocket extends EventTarget { readyState = 1; bufferedAmount = LIMITS.queueBytes + 1; send() { throw new Error('must not send'); } close() { this.readyState = 3; } }
  const socket = new net.Socket(); const events = [];
  const pipe = bridgeSocket(socket, new FullWebSocket(), { id: randomUUID(), direction: 'unit', logger: (event) => events.push(event) });
  assert.equal(pipe.snapshot().done, true); assert.equal(events[0].reason, 'ws_queue_limit'); assert.equal(pipe.snapshot().queuedBytes, 0);
});


test('preconnected pools create no target TCP, avoid delayed upgrades and replenish both directions', integration, async (t) => {
  const upgradeDelay = 800;
  const f = await setup(t, { handshakeDelayMs: upgradeDelay, waitPools: false });
  assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  const coldStart = Date.now();
  await exchange(f.server.address().tcpPort, 17, 3);
  assert.ok(Date.now() - coldStart >= upgradeDelay - 100, 'cold stream must await the injected WS upgrade delay');
  await until(() => Object.values(f.server.snapshot().poolReady).every((count) => count === 4));
  assert.deepEqual(f.targetConnections, { mac: 0, windows: 1 });
  await delay(30);
  const warmStart = Date.now();
  await Promise.all([exchange(f.server.address().tcpPort, 31, 4), exchange(f.client.address().tcpPort, 37, 5)]);
  assert.ok(Date.now() - warmStart < upgradeDelay / 2, 'warm streams must not wait for a fresh WS upgrade');
  assert.deepEqual(f.targetConnections, { mac: 1, windows: 2 });
  await until(() => Object.values(f.server.snapshot().poolReady).every((count) => count === 4));
  assert.equal(f.server.snapshot().poolSockets, 8); assert.equal(f.client.snapshot().poolSockets, 8);
  assert.ok(f.server.snapshot().sockets <= LIMITS.sockets);
  assert.ok(f.events.some((event) => event.stage === 'waiting_for_pool'));
  assert.ok(f.events.some((event) => event.stage === 'target_connect_start'));
  assert.ok(f.events.some((event) => event.stage === 'forwarding_ready'));
  const serialized = JSON.stringify(f.events);
  for (const secret of [f.token, f.baseUrl, f.directory]) assert.equal(serialized.includes(secret), false);
});

test('pool exhaustion pauses bounded pending TCP, rejects excess and never creates extra target connections', integration, async (t) => {
  const limits = { ...LIMITS, poolSize: 1, poolRefillMs: 1000, pending: 1, connectMs: 350 };
  const f = await setup(t, { limits });
  const first = net.createConnection({ host: HOST, port: f.client.address().tcpPort }); first.on('error', () => {}); first.resume();
  await until(() => f.targetConnections.mac === 1 && f.client.snapshot().pending === 0);
  const waiting = net.createConnection({ host: HOST, port: f.client.address().tcpPort }); waiting.on('error', () => {}); waiting.resume();
  await until(() => f.client.snapshot().pending === 1);
  const excess = net.createConnection({ host: HOST, port: f.client.address().tcpPort }); excess.on('error', () => {}); excess.resume();
  await until(() => excess.destroyed);
  assert.equal(f.targetConnections.mac, 1); assert.equal(f.client.snapshot().pending, 1);
  await until(() => waiting.destroyed);
  assert.equal(f.targetConnections.mac, 1); assert.equal(f.client.snapshot().pending, 0);
  assert.ok(f.events.some((event) => event.reason === 'stream_pair_timeout'));
  first.destroy();
});

test('global active stream cap rejects a claim before connecting another target', integration, async (t) => {
  const f = await setup(t, { limits: { ...LIMITS, streams: 1 } });
  const first = net.createConnection({ host: HOST, port: f.server.address().tcpPort }); first.on('error', () => {}); first.resume();
  await until(() => f.server.snapshot().pending === 0 && f.targetConnections.windows === 1);
  const extra = net.createConnection({ host: HOST, port: f.client.address().tcpPort }); extra.on('error', () => {}); extra.resume();
  await until(() => extra.destroyed);
  assert.equal(f.targetConnections.mac, 0); assert.equal(f.server.snapshot().activeStreams, 1);
  first.destroy();
});


test('replacement offers wait for peer release ACK even when a claimed data socket is delayed', integration, async (t) => {
  const f = await setup(t, { claimDelayMs: 700, clientClaimDelayMs: 700 });
  assert.equal(f.upgrades.length, 8); assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  const transfer = Promise.all([exchange(f.server.address().tcpPort, 101, 19), exchange(f.client.address().tcpPort, 103, 21)]); void transfer.catch(() => {});
  await until(() => f.server.snapshot().activeStreams === 1);
  await delay(350); // Longer than normal refill, shorter than delayed claim.
  assert.equal(f.upgrades.length, 8, 'no replacement before peer acknowledges consuming the old pool slot');
  assert.equal(f.client.snapshot().poolSockets, 7); assert.equal(f.client.snapshot().stopped, false);
  assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  await transfer;
  await until(() => f.upgrades.length === 10 && Object.values(f.server.snapshot().poolReady).every((count) => count === 4));
  assert.equal(f.client.snapshot().stopped, false); assert.deepEqual(f.targetConnections, { mac: 1, windows: 1 });
});

test('idle pool expiry renews bounded sockets without touching either target', integration, async (t) => {
  const f = await setup(t, { limits: { ...LIMITS, idleMs: 150, poolRefillMs: 50 } });
  await until(() => f.upgrades.length >= 16);
  assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  assert.ok(f.server.snapshot().poolSockets <= 8); assert.ok(f.client.snapshot().poolSockets <= 8);
  assert.ok(f.events.some((event) => event.reason === 'pool_idle_timeout'));
  await f.client.close(); await f.server.close(); const count = f.upgrades.length;
  await delay(250); assert.equal(f.upgrades.length, count);
});

test('pool close and refused claims retain an error handler for trailing malformed frames', integration, async (t) => {
  const f = await setup(t, { manual: true, limits: { ...LIMITS, streams: 0 } }); const control = await manualControl(f);
  for (const fault of ['bad_pool_message', 'refused_claim']) {
    const pool = await manualPool(f, control, 'windows_to_mac');
    pool.ws.send(fault === 'bad_pool_message' ? '{}' : JSON.stringify({ type: 'claim', ...pool.envelope, streamId: randomUUID() }));
    pool.ws.send(Buffer.alloc(LIMITS.frameBytes + 1));
    await until(() => pool.ws.readyState === 3);
    assert.equal(f.server.snapshot().controlReady, true);
    assert.equal(f.targetConnections.mac, 0);
  }
  control.ws.close(); await until(() => control.ws.readyState === 3);
});


test('missing pool release ACK closes the generation and cancels refill', integration, async (t) => {
  const f = await setup(t, { manual: true, limits: { ...LIMITS, connectMs: 250, poolRefillMs: 50 } });
  const control = new WebSocket(wsAddress(f.baseUrl, '/control'), protocols(f.token)); const messages = [];
  control.addEventListener('error', () => {});
  control.addEventListener('message', (event) => {
    const message = JSON.parse(event.data); messages.push(message);
    if (message.type === 'hello') control.send(JSON.stringify({ type: 'ready', generation: message.generation }));
    // Deliberately ignore offers and retirement ACKs.
  });
  await until(() => f.server.snapshot().controlReady);
  await until(() => control.readyState === 3 && !f.server.snapshot().controlReady);
  assert.equal(f.server.snapshot().poolSockets, 0); assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  assert.ok(f.events.some((event) => event.reason === 'pool_release_timeout'));
  const offers = messages.filter((message) => message.type === 'pool').length;
  await delay(100); assert.equal(messages.filter((message) => message.type === 'pool').length, offers);
});

test('native client failures before WS upgrade release their slots and refill without closing control', integration, async (t) => {
  const limits = { ...LIMITS, connectMs: 300, poolRefillMs: 25 };
  const f = await setup(t, { limits, failPoolUpgrades: 2 });
  assert.equal(f.upgrades.length, 10); // Eight offers, two rejected upgrades, two replacements.
  assert.ok(f.events.filter((event) => event.reason === 'pool_ws_error').length >= 2);
  const abandoned = f.events.filter((event) => event.event === 'pool_retired' && event.reason === 'peer_released_before_upgrade');
  assert.equal(abandoned.length, 2);
  for (const event of abandoned) {
    assert.equal(event.finished, true); assert.equal(event.peerReleased, true);
    assert.equal(event.upgradeStarted, true); assert.equal(event.hasServerWs, false);
    assert.ok(f.events.some((offer) => offer.event === 'pool_offered' && offer.poolId === event.poolId));
    assert.ok(f.events.some((release) => release.event === 'pool_release_received' && release.poolId === event.poolId && release.finished === false));
    await rejectedWebSocket(f.baseUrl, '/pool/' + event.poolId, protocols(f.token)); // A late upgrade cannot resurrect it.
  }
  await delay(limits.connectMs + 50); // The previous implementation killed control here.
  assert.equal(f.server.snapshot().controlReady, true); assert.equal(f.client.snapshot().stopped, false);
  assert.equal(f.server.snapshot().poolSockets, 8); assert.equal(f.client.snapshot().poolSockets, 8);
  assert.deepEqual(f.targetConnections, { mac: 0, windows: 0 });
  assert.equal(f.events.some((event) => event.reason === 'pool_release_timeout'), false);
  await Promise.all([exchange(f.server.address().tcpPort, 113, 27), exchange(f.client.address().tcpPort, 127, 29)]);
  assert.deepEqual(f.targetConnections, { mac: 1, windows: 1 });
  const serialized = JSON.stringify(f.events);
  for (const secret of [f.token, f.baseUrl, f.directory]) assert.equal(serialized.includes(secret), false);
});
