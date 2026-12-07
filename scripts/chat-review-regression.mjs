#!/usr/bin/env node
// Run against `npm run dev` with an existing Playwright installation:
// FILEMASTER_PLAYWRIGHT_MODULE=/absolute/path/to/node_modules/playwright \
//   node scripts/chat-review-regression.mjs
// Optional: FILEMASTER_TEST_URL (default http://127.0.0.1:1420),
// FILEMASTER_BROWSER_CHANNEL (default chrome; chromium uses Playwright's browser).
// All native commands are isolated in-memory fixtures. No real peers, files,
// application settings, permissions, or browser profiles are changed.
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.FILEMASTER_PLAYWRIGHT_MODULE || "playwright",
);
const baseUrl = process.env.FILEMASTER_TEST_URL || "http://127.0.0.1:1420";
const channel = process.env.FILEMASTER_BROWSER_CHANNEL || "chrome";
const browser = await chromium.launch({
  headless: true,
  ...(channel === "chromium" ? {} : { channel }),
});
const results = [];

async function fixturePage() {
  const context = await browser.newContext({
    viewport: { width: 1100, height: 800 },
  });
  const page = await context.newPage();
  await page.addInitScript(() => {
    const callbacks = new Map();
    const handlers = new Map();
    let callbackId = 0;
    const now = Math.floor(Date.now() / 1000);
    const peer = {
      device_id: "review-peer",
      device_name: "Review computer",
      address: "192.0.2.12:39871",
      fingerprint: "review-peer",
    };
    const f = (window.__review = {
      calls: [],
      marks: [],
      messages: [],
      tasks: [],
      snapshotTasks: null,
      snapshotSequence: null,
      nextSequence: 1,
      readThrough: 0,
      holdConversation: false,
      waitingConversations: [],
      injectOnMark: false,
      remoteAuthorized: true,
      draft: "",
      addMessage(text, direction = "receive", state = "received") {
        const sequence = this.nextSequence++;
        const message = {
          id: `message-${sequence}`,
          peer_device_id: peer.device_id,
          direction,
          text,
          created_at: now,
          sequence,
          state,
          error: state === "failed" ? "Previous delivery failure" : null,
        };
        this.messages.push(message);
        return message;
      },
      unread() {
        return [...this.messages, ...this.tasks].filter(
          (m) => m.direction === "receive" && m.sequence > this.readThrough,
        ).length;
      },
      releaseConversations() {
        this.holdConversation = false;
        this.waitingConversations.splice(0).forEach((resolve) => resolve());
      },
    });
    f.addMessage("Previously displayed message");
    f.readThrough = 1;
    const device = () => ({
      peer,
      status: "ready",
      paired: true,
      remote_authorized: f.remoteAuthorized,
      app_version: "0.5.0",
      last_seen: now,
      last_activity: now,
      unread_count: f.unread(),
      draft: f.draft,
      last_message: f.messages.at(-1)?.text ?? "",
      error: null,
      remote_supported: true,
      chat_supported: true,
    });
    window.isTauri = true;
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: (_event, id) => handlers.delete(id),
    };
    window.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { label: "main" },
      },
      transformCallback(callback) {
        const id = ++callbackId;
        callbacks.set(id, callback);
        return id;
      },
      unregisterCallback: (id) => callbacks.delete(id),
      convertFileSrc: () => "",
      async invoke(cmd, args = {}) {
        f.calls.push({ cmd, args: structuredClone(args) });
        if (cmd === "plugin:event|listen") {
          const id = ++callbackId;
          handlers.set(id, args);
          return id;
        }
        if (cmd === "plugin:event|unlisten") return;
        if (cmd === "get_snapshot") {
          return {
            settings: {
              device_name: "Review local computer",
              download_dir: "/tmp/filemaster-review-fixture",
              listen_port: 39871,
              receive_enabled: true,
              receive_notifications: true,
              public_ip_enabled: false,
              autostart: false,
            },
            identity: { device_id: "local", fingerprint: "local" },
            interfaces: [],
            public_ip: null,
            peer: null,
            tasks: structuredClone(f.snapshotTasks ?? f.tasks),
            timeline_sequence: f.snapshotSequence ?? f.nextSequence - 1,
            devices: [device()],
            selection: null,
            preparing: false,
            preparation_error: null,
            server_error: null,
          };
        }
        if (cmd === "get_remote_status") {
          return {
            enabled: false,
            configured: true,
            available: true,
            permissions: {
              supported: true,
              screen_recording: true,
              accessibility: true,
              session_active: true,
              error: null,
            },
            session: null,
            sessions: [],
            max_participants: 4,
            error: null,
          };
        }
        if (cmd === "get_conversation") {
          if (f.holdConversation)
            await new Promise((resolve) => f.waitingConversations.push(resolve));
          const ordered = [...f.messages, ...f.tasks]
            .filter((m) => !args.before || m.sequence < Number(args.before))
            .sort((a, b) => b.sequence - a.sequence);
          const selected = ordered.slice(0, args.limit);
          return {
            messages: structuredClone(selected.filter((item) => "text" in item)),
            tasks: structuredClone(selected.filter((item) => !("text" in item))),
            read_through: selected[0]?.sequence ?? 0,
            next_cursor:
              ordered.length > selected.length
                ? String(selected.at(-1).sequence)
                : null,
          };
        }
        if (cmd === "mark_conversation_read") {
          // Deliver a new message after the rendered page's watermark was
          // captured, but before its acknowledgement reaches the backend.
          if (f.injectOnMark) {
            f.injectOnMark = false;
            f.addMessage("Arrived after the captured watermark");
          }
          const through = args.through ?? Number.MAX_SAFE_INTEGER;
          f.readThrough = Math.max(f.readThrough, through);
          const timelineText = document.querySelector('[role="log"]')?.textContent ?? "";
          f.marks.push({
            through,
            unreadAfter: f.unread(),
            visibleTaskIds: f.tasks.filter((task) => timelineText.includes(task.name)).map((task) => task.id),
          });
          return;
        }
        if (cmd === "save_draft") {
          f.draft = args.text;
          return;
        }
        if (cmd === "send_text") {
          const message = f.messages.find(
            (m) => m.id === args.id && m.direction === "send",
          );
          if (!message) throw new Error("This fixture expects an existing retry");
          message.state = "sent";
          message.error = null;
          return structuredClone(message);
        }
        if (cmd === "connect_peer" || cmd === "reconnect_device")
          return device();
        if (cmd === "pair_device") {
          if (args.code !== "123456") throw new Error("Incorrect fixture code");
          f.remoteAuthorized = true;
          return device();
        }
        if (cmd === "connect_remote") return;
        throw new Error(`Unexpected fixture command: ${cmd}`);
      },
    };
  });
  await page.goto(baseUrl);
  await page.getByRole("listitem").filter({ hasText: "Review computer" }).waitFor();
  return { page, context };
}

async function selectConversation(page) {
  await page.getByRole("listitem").filter({ hasText: "Review computer" }).click();
}

async function check(name, test) {
  let context;
  try {
    const fixture = await fixturePage();
    context = fixture.context;
    await test(fixture.page);
    results.push({ name, passed: true });
    console.log(`PASS ${name}`);
  } catch (error) {
    results.push({ name, passed: false, error: error.message });
    console.error(`FAIL ${name}: ${error.message}`);
  } finally {
    await context?.close();
  }
}

try {
  await check("unread waits for the page containing the new message", async (page) => {
    await selectConversation(page);
    const timeline = page.getByRole("log", { name: "聊天记录" });
    await timeline.getByText("Previously displayed message", { exact: true }).waitFor();
    await page.evaluate(() => {
      window.__review.holdConversation = true;
      window.__review.calls.length = 0;
      window.__review.marks.length = 0;
    });
    await page.waitForFunction(() => window.__review.waitingConversations.length > 0);
    await page.evaluate(() => {
      window.__review.addMessage("Not displayed until the pending page arrives");
      window.__review.calls.length = 0;
    });
    await page.waitForFunction(
      () => window.__review.calls.filter((c) => c.cmd === "get_snapshot").length >= 2,
    );
    assert.equal(await page.evaluate(() => window.__review.unread()), 1);
    assert.equal(
      await timeline.getByText("Not displayed until the pending page arrives", { exact: true }).count(),
      0,
    );
    await page.evaluate(() => window.__review.releaseConversations());
    await timeline.getByText("Not displayed until the pending page arrives", { exact: true }).waitFor();
    await page.waitForFunction(() => window.__review.unread() === 0);
    assert.ok(await page.evaluate(() => window.__review.marks.some((m) => m.through === 2)));
  });

  await check("a captured watermark cannot acknowledge a later arrival", async (page) => {
    await page.evaluate(() => {
      window.__review.readThrough = 0;
      window.__review.injectOnMark = true;
    });
    await selectConversation(page);
    await page.waitForFunction(() => window.__review.marks.length > 0);
    const first = await page.evaluate(() => window.__review.marks[0]);
    assert.equal(first.through, 1);
    assert.equal(first.unreadAfter, 1);
  });

  await check("new received files render before acknowledgement and hide after history clear", async (page) => {
    await selectConversation(page);
    const timeline = page.getByRole("log", { name: "聊天记录" });
    await timeline.getByText("Previously displayed message", { exact: true }).waitFor();
    await page.evaluate(() => {
      const f = window.__review;
      const sequence = f.nextSequence++;
      const now = Math.floor(Date.now() / 1000);
      f.tasks.push({
        id: "fresh-received-files", direction: "receive", state: "completed",
        name: "Fresh received files", peer_name: "Review computer",
        peer_address: "192.0.2.12:39871", peer_device_id: "review-peer",
        total_bytes: 128, completed_bytes: 128, file_count: 2, created_at: now,
        sequence, updated_at: now, finished_at: now, error: null,
        target_dir: null, speed_bps: 0, eta_seconds: null,
      });
      // The conversation response is newer than the global task snapshot.
      f.snapshotTasks = [];
      f.snapshotSequence = 1;
      f.marks.length = 0;
    });
    await timeline.getByText("Fresh received files", { exact: true }).waitFor({ timeout: 5000 });
    await page.waitForFunction(() => window.__review.marks.some((mark) => mark.through === 2));
    const acknowledgement = await page.evaluate(
      () => window.__review.marks.find((mark) => mark.through === 2),
    );
    assert.deepEqual(acknowledgement.visibleTaskIds, ["fresh-received-files"]);
    assert.equal(acknowledgement.unreadAfter, 0);
    // A newer snapshot knows this task but omits it after clearing history.
    // The cached conversation must no longer keep its old bubble visible.
    await page.evaluate(() => { window.__review.snapshotSequence = 2; });
    await timeline.getByText("Fresh received files", { exact: true }).waitFor({ state: "hidden", timeout: 5000 });
  });

  await check("retry updates an old failed message outside the latest 50", async (page) => {
    await page.evaluate(() => {
      const f = window.__review;
      f.messages = [];
      f.nextSequence = 1;
      f.addMessage("Old failed message", "send", "failed");
      for (let i = 0; i < 50; i++) f.addMessage(`Newer message ${i}`);
      f.readThrough = 51;
    });
    await selectConversation(page);
    await page.getByRole("button", { name: "查看更早的消息", exact: true }).click();
    const bubble = page.locator(".message-row").filter({ hasText: "Old failed message" });
    await bubble.getByRole("button", { name: "重试", exact: true }).click();
    await page.waitForFunction(() => window.__review.messages[0].state === "sent");
    await bubble.getByText("已送达", { exact: true }).waitFor({ timeout: 5000 });
    assert.equal(await bubble.getByRole("button", { name: "重试", exact: true }).count(), 0);
    assert.equal(await bubble.getByText("Previous delivery failure", { exact: true }).count(), 0);
  });

  await check("same-second messages follow sequence instead of direction or UUID", async (page) => {
    const order = await page.evaluate(async () => {
      const { conversationItems } = await import("/src/chat.ts");
      const message = (id, direction, sequence, text) => ({
        id, direction, sequence, text, peer_device_id: "review-peer",
        created_at: 100, state: direction === "send" ? "sent" : "received", error: null,
      });
      return conversationItems([
        message("a-reply", "receive", 2, "reply"),
        message("a-follow-up", "send", 3, "follow-up"),
        message("z-question", "send", 1, "question"),
      ], []).map((item) => item.message.text);
    });
    assert.deepEqual(order, ["question", "reply", "follow-up"]);
  });

  await check("legacy remote access requires an explicit new pairing", async (page) => {
    await page.evaluate(() => { window.__review.remoteAuthorized = false; });
    await selectConversation(page);
    await page.getByRole("button", { name: /远程控制/ }).click();
    await page.getByRole("dialog", { name: "验证电脑", exact: true }).waitFor({ timeout: 5000 });
    assert.equal(
      await page.evaluate(() => window.__review.calls.filter((c) => c.cmd === "connect_remote").length),
      0,
    );
    await page.getByLabel("六位验证码").fill("123456");
    await page.getByRole("button", { name: "验证并连接", exact: true }).click();
    await page.getByRole("dialog", { name: "验证电脑", exact: true }).waitFor({ state: "hidden" });
    await page.getByRole("button", { name: /远程控制/ }).click();
    await page.waitForFunction(() => window.__review.calls.some((c) => c.cmd === "connect_remote"));
    assert.equal(await page.evaluate(() => window.__review.remoteAuthorized), true);
  });
} finally {
  await browser.close();
}

console.log(JSON.stringify({ passed: results.filter((r) => r.passed).length, results }, null, 2));
if (results.some((result) => !result.passed)) process.exitCode = 1;
