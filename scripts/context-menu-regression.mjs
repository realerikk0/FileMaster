#!/usr/bin/env node
// Run against `npm run dev` with an existing Playwright installation:
// FILEMASTER_PLAYWRIGHT_MODULE=/absolute/path/to/node_modules/playwright \
//   node scripts/context-menu-regression.mjs
// IPC, peers, transfers, file operations and clipboard are isolated fixtures.
// No real application data, system clipboard, permissions or peers are changed.
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.FILEMASTER_PLAYWRIGHT_MODULE || "playwright");
const baseUrl = process.env.FILEMASTER_TEST_URL || "http://127.0.0.1:1420";
const channel = process.env.FILEMASTER_BROWSER_CHANNEL || "chrome";
const browser = await chromium.launch({ headless: true, ...(channel === "chromium" ? {} : { channel }) });
const results = [];

async function fixturePage() {
  const context = await browser.newContext({ viewport: { width: 1100, height: 800 } });
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  const pageErrors = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  await page.addInitScript(() => {
    const callbacks = new Map();
    let callbackId = 0;
    const now = Math.floor(Date.now() / 1000);
    const peers = ["a", "b"].map((id, index) => ({
      device_id: `peer-${id}`, device_name: `电脑 ${id.toUpperCase()}`,
      address: `192.0.2.${10 + index}:39871`, fingerprint: `peer-${id}`,
    }));
    const f = (window.__contextReview = {
      calls: [], unexpected: [], clipboard: "", writes: [], holdRead: false,
      pendingReads: [], drafts: { "peer-a": "", "peer-b": "" },
      paired: { "peer-a": true, "peer-b": true },
      messages: [
        { id: "text-a", peer_device_id: "peer-a", text: "A 的消息", direction: "receive", state: "received", created_at: now, sequence: 1, error: null },
        { id: "failed-a", peer_device_id: "peer-a", text: "A 的失败消息", direction: "send", state: "failed", created_at: now, sequence: 2, error: "测试发送失败" },
        { id: "text-b", peer_device_id: "peer-b", text: "B 的消息", direction: "receive", state: "received", created_at: now, sequence: 3, error: null },
      ],
      tasks: [
        { id: "file-a", peer_device_id: "peer-a", name: "报告 A.txt", direction: "send", state: "completed", sequence: 4, file_count: 1, total_bytes: 128, completed_bytes: 128, created_at: now, updated_at: now, finished_at: now, error: null, target_dir: "/fixture/received", peer_name: "电脑 A", peer_address: peers[0].address, speed_bps: 0, eta_seconds: null },
        { id: "active-a", peer_device_id: "peer-a", name: "正在传输 A", direction: "send", state: "transferring", sequence: 5, file_count: 2, total_bytes: 1024, completed_bytes: 128, created_at: now, updated_at: now, finished_at: null, error: null, target_dir: null, peer_name: "电脑 A", peer_address: peers[0].address, speed_bps: 128, eta_seconds: 7 },
      ],
      releaseReads(value) { this.pendingReads.splice(0).forEach((resolve) => resolve(value)); },
    });
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: {
      async writeText(text) { f.clipboard = text; f.writes.push(text); },
      async readText() {
        if (f.holdRead) return new Promise((resolve) => f.pendingReads.push(resolve));
        return f.clipboard;
      },
    } });
    const device = (id) => {
      const peer = peers.find((item) => item.device_id === id) || peers[0];
      return { peer, paired: f.paired[peer.device_id], status: "ready", error: null,
        remote_authorized: true, app_version: "0.5.0", remote_supported: true,
        chat_supported: true, last_seen: now, last_activity: now,
        unread_count: 0, draft: f.drafts[peer.device_id], last_message: "测试会话" };
    };
    const clipboardProfile = new URLSearchParams(location.search).get("clipboard");
    let remoteClipboard = "远端文字 🎉";
    let operationRevision = 0;
    const remoteSession = {
      id: "fixture-remote", role: "controller", peer_name: "Fixture remote computer",
      peer_address: "192.0.2.20:39871", peer_device_id: "fixture-remote-peer", state: "active",
      display_id: "fixture-display", started_at: now, collaboration: false,
      displays: [{ id: "fixture-display", name: "Fixture display", x: 0, y: 0, width: 64, height: 48, scale_factor: 1, is_primary: true }],
    };
    if (clipboardProfile && clipboardProfile !== "legacy") {
      remoteSession.operation_version = 1;
      remoteSession.session_generation = "fixture-generation";
    }
    const windowFixture = { windowId: "fixture-window", title: "远端测试窗口", focusVersion: 3 };
    const receipt = (args, result, status = "succeeded", code = null) => {
      const revision = ++operationRevision;
      return {
        operationId: `clipboard-operation-${revision}`, requestId: args.requestId ?? null,
        sessionId: args.sessionId, sessionGeneration: args.sessionGeneration, status,
        completedStage: status === "succeeded" ? "postcondition_verified" : "remote_received",
        verification: status === "succeeded" ? "verified" : "unavailable",
        stateRevision: revision, observedAt: Date.now(), result,
        error: code && { code, message: code },
        retryPolicy: status === "unknown" ? "query_first" : "manual_action",
      };
    };
    let frame;
    const fixtureFrame = () => {
      if (frame) return frame.slice(0);
      const canvas = document.createElement("canvas");
      canvas.width = 64; canvas.height = 48;
      const context = canvas.getContext("2d");
      context.fillStyle = "#4069cf"; context.fillRect(0, 0, 64, 48);
      const jpeg = Uint8Array.from(atob(canvas.toDataURL("image/jpeg").split(",")[1]), (char) => char.charCodeAt(0));
      frame = new ArrayBuffer(16 + jpeg.length);
      const header = new DataView(frame);
      header.setUint32(4, 1); header.setUint32(8, 64); header.setUint32(12, 48);
      new Uint8Array(frame, 16).set(jpeg);
      return frame.slice(0);
    };
    window.isTauri = true;
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback(callback) { const id = ++callbackId; callbacks.set(id, callback); return id; },
      unregisterCallback: (id) => callbacks.delete(id),
      convertFileSrc: () => "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==",
      async invoke(cmd, args = {}) {
        f.calls.push({ cmd, args: structuredClone(args) });
        if (cmd === "plugin:event|listen") return ++callbackId;
        if (cmd === "plugin:event|unlisten") return;
        if (cmd === "get_snapshot") return {
          settings: { device_name: "本机测试电脑", download_dir: "/fixture/received", listen_port: 39871, receive_notifications: true, public_ip_enabled: false, autostart: false },
          identity: { device_id: "local", fingerprint: "local" },
          interfaces: [{ name: "test", address: "192.0.2.1" }], public_ip: null,
          peer: null, devices: peers.map((peer) => device(peer.device_id)),
          tasks: structuredClone(f.tasks), timeline_sequence: 5,
          selection: null, preparing: false, preparation_error: null, server_error: null,
        };
        if (cmd === "get_remote_status") return {
          enabled: false, configured: true, available: true,
          permissions: { supported: true, screen_recording: true, accessibility: true, session_active: true, error: null },
          session: location.search.includes("remote=") ? remoteSession : null,
          sessions: location.search.includes("remote=") ? [remoteSession] : [], max_participants: 4, error: null,
        };
        if (cmd === "mcp_status") return { ready: true, clients: [] };
        if (cmd === "get_conversation") return {
          messages: structuredClone(f.messages.filter((item) => item.peer_device_id === args.deviceId)),
          tasks: structuredClone(f.tasks.filter((item) => item.peer_device_id === args.deviceId)),
          next_cursor: null, read_through: 5,
        };
        if (cmd === "get_screenshot_surface") return { path: "/fixture/screenshot.png", width: 1100, height: 800 };
        if (cmd === "finish_screenshot" || cmd === "remote_input") return;
        if (cmd === "remote_frame") return fixtureFrame();
        if (cmd === "remote_clipboard_get") return remoteClipboard;
        if (cmd === "remote_clipboard_set") { remoteClipboard = args.text; return; }
        if (cmd === "remote_operation" && clipboardProfile) {
          const input = args.args;
          if (args.action === "session_state") {
            if (clipboardProfile === "mac" || clipboardProfile === "no-window") {
              const code = clipboardProfile === "mac" ? "unsupported" : "foreground_unavailable";
              return receipt(input, { foreground: null, foregroundError: { code } });
            }
            return receipt(input, { foreground: { foregroundWindow: windowFixture } });
          }
          if (args.action === "clipboard_read" || args.action === "clipboard_write") {
            if (clipboardProfile === "mac") {
              return receipt(input, { inputState: "unchanged" }, "failed", "unsupported");
            }
            if (clipboardProfile === "unknown") {
              return receipt(input, { inputState: "unchanged" }, "unknown", "unsupported");
            }
            if (clipboardProfile === "denied") {
              return receipt(input, { inputState: "unchanged" }, "failed", "permission_denied");
            }
            if (args.action === "clipboard_read") return receipt(input, { text: remoteClipboard });
            remoteClipboard = input.text;
            return receipt(input, { inputState: "unchanged" });
          }
          if (args.action === "control_acquire") return receipt(input, { controlLeaseId: "fixture-lease" });
          if (args.action === "window_focus") return receipt(input, {
            foregroundWindow: { ...windowFixture, focusVersion: 4 },
          });
          if (args.action === "input_paste") return receipt(input, { inputState: "released" });
          if (args.action === "control_release") return receipt(input, { inputState: "released" });
        }
        if (cmd === "reconnect_device") return device(args.deviceId);
        if (cmd === "mark_conversation_read") return;
        if (cmd === "save_draft") { f.drafts[args.deviceId] = args.text; return; }
        if (cmd === "send_text") {
          const message = f.messages.find((item) => item.id === args.id && item.peer_device_id === args.deviceId);
          if (!message) throw new Error("Unexpected new text send in menu fixture");
          message.state = "sent"; message.error = null;
          return structuredClone(message);
        }
        if (cmd === "get_task_details") {
          const task = f.tasks.find((item) => item.id === args.id);
          if (!task) throw new Error("Fixture task no longer exists");
          return { ...structuredClone(task), entries: [{ id: `${task.id}-entry`, relative_path: task.name, kind: "file", size: task.total_bytes }] };
        }
        if (cmd === "get_attachment") return {
          entry_id: args.entryId, name: "报告 A.txt", kind: "file", available: true,
          path: null, thumbnail_path: null, error: null,
        };
        if (cmd === "open_attachment" || cmd === "open_receive_dir" || cmd === "connect_remote") return;
        if (cmd === "control_transfer") {
          const task = f.tasks.find((item) => item.id === args.id);
          if (!task) throw new Error("Fixture task no longer exists");
          task.state = args.action === "pause" ? "paused" : args.action === "resume" ? "transferring" : "cancelled";
          return;
        }
        if (cmd === "unpair_device") { f.paired[args.deviceId] = false; return; }
        if (cmd === "clear_history") {
          const before = f.tasks.length;
          f.tasks = f.tasks.filter((item) => !["completed", "failed", "cancelled"].includes(item.state) || (args.ids && !args.ids.includes(item.id)));
          return before - f.tasks.length;
        }
        f.unexpected.push(cmd);
        throw new Error(`Unexpected fixture command: ${cmd}`);
      },
    };
  });
  await page.goto(baseUrl);
  await deviceRow(page, "A").waitFor();
  return { page, context, pageErrors };
}
const deviceRow = (page, letter) => page.getByRole("listitem").filter({ hasText: `电脑 ${letter}` });
const menu = (page) => page.getByRole("menu");
async function waitForMenu(page) {
  await menu(page).waitFor();
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
}
const choose = (page, label) => menu(page).getByRole("menuitem").filter({ has: page.getByText(label, { exact: true }) }).click();
async function rightClick(page, target) {
  await target.click({ button: "right" });
  await waitForMenu(page);
}
async function select(page, letter = "A") {
  await deviceRow(page, letter).click();
  await page.getByRole("log").getByText(`${letter} 的消息`, { exact: true }).waitFor();
}
async function calls(page, cmd) {
  return page.evaluate((name) => window.__contextReview.calls.filter((call) => call.cmd === name), cmd);
}
async function check(name, test) {
  if (process.env.FILEMASTER_CONTEXT_TEST_FILTER && !name.includes(process.env.FILEMASTER_CONTEXT_TEST_FILTER)) return;
  let fixture;
  try {
    fixture = await fixturePage();
    await test(fixture.page);
    assert.deepEqual(fixture.pageErrors, [], "No uncaught page errors");
    assert.deepEqual(await fixture.page.evaluate(() => window.__contextReview.unexpected), [], "No unexpected IPC calls");
    results.push({ name, passed: true });
    console.log(`PASS ${name}`);
  } catch (error) {
    results.push({ name, passed: false, error: error.message });
    console.error(`FAIL ${name}: ${error.message}`);
  } finally { await fixture?.context.close(); }
}
async function openRemoteClipboard(page, profile) {
  await page.goto(`${baseUrl}/?remote=fixture-remote&clipboard=${profile}`);
  await page.locator("canvas.remote-screen:not(.is-empty)").waitFor();
  await page.getByRole("button", { name: "文字剪贴板", exact: true }).click();
  const panel = page.getByRole("region", { name: "文字剪贴板" });
  await panel.waitFor();
  return panel;
}
const clipboardText = (panel) => panel.locator("#remote-clipboard-text");
const readRemoteClipboard = (panel) => panel.getByRole("button", { name: "读取远端剪贴板", exact: true });
const writeRemoteClipboard = (panel) => panel.getByRole("button", { name: "发送到远端剪贴板", exact: true });
const pasteRemoteClipboard = (panel) => panel.getByRole("button", { name: "发送文字并粘贴", exact: true });
const remoteOperations = async (page) => (await calls(page, "remote_operation")).map((call) => call.args);
try {
  await check("blank context menu is suppressed without creating an operation", async (page) => {
    const cancelled = await page.locator(".messenger-welcome").evaluate((element) => {
      const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 });
      return !element.dispatchEvent(event) && event.defaultPrevented;
    });
    assert.equal(cancelled, true);
    assert.equal(await menu(page).count(), 0);
    assert.equal((await calls(page, "reconnect_device")).length, 0);
  });
  await check("device menus do not select or connect and keep actions bound to the target", async (page) => {
    await rightClick(page, deviceRow(page, "B"));
    assert.equal(await page.locator(".device-list-item.selected").count(), 0);
    assert.equal((await calls(page, "reconnect_device")).length, 0);
    await choose(page, "复制连接地址");
    assert.equal(await page.evaluate(() => window.__contextReview.clipboard), "192.0.2.11:39871");
    await rightClick(page, deviceRow(page, "B"));
    await choose(page, "查看设备详情");
    await page.getByRole("complementary", { name: "设备详情" }).getByText("电脑 B", { exact: true }).waitFor();
    assert.equal((await calls(page, "reconnect_device")).length, 0);
    await rightClick(page, deviceRow(page, "A"));
    await choose(page, "解除配对…");
    const confirmation = page.getByRole("dialog", { name: "解除与 电脑 A 的配对？", exact: true });
    await confirmation.waitFor();
    assert.equal((await calls(page, "unpair_device")).length, 0);
    await confirmation.getByRole("button", { name: "解除配对", exact: true }).click();
    assert.deepEqual((await calls(page, "unpair_device")).map((call) => call.args), [{ deviceId: "peer-a" }]);
  });
  await check("editing cut and paste update controlled drafts without sending", async (page) => {
    await select(page);
    const input = page.getByRole("textbox", { name: "输入消息" });
    await input.fill("alpha beta");
    await input.evaluate((element) => { element.focus(); element.setSelectionRange(0, 5); });
    await input.press("Shift+F10");
    await waitForMenu(page);
    await choose(page, "剪切");
    assert.equal(await input.inputValue(), " beta");
    assert.equal(await page.evaluate(() => window.__contextReview.clipboard), "alpha");
    await page.waitForFunction(() => window.__contextReview.drafts["peer-a"] === " beta");
    await page.evaluate(() => { window.__contextReview.clipboard = "PASTE"; });
    await input.evaluate((element) => { element.focus(); element.setSelectionRange(0, 0); });
    await input.press("Shift+F10");
    await waitForMenu(page);
    await choose(page, "粘贴");
    await page.waitForFunction(() => document.querySelector('[aria-label="输入消息"]').value === "PASTE beta");
    await select(page, "B");
    assert.equal(await input.inputValue(), "");
    await select(page, "A");
    assert.equal(await input.inputValue(), "PASTE beta");
    assert.equal((await calls(page, "send_text")).length, 0);
  });
  await check("native undo and redo preserve menu paste and cut plus the React draft", async (page) => {
    await select(page);
    const input = page.getByRole("textbox", { name: "输入消息" });
    const modifier = process.platform === "darwin" ? "Meta" : "Control";
    const expectDraft = async (text) => {
      await page.waitForFunction((expected) =>
        document.querySelector('[aria-label="输入消息"]').value === expected &&
        window.__contextReview.drafts["peer-a"] === expected, text);
    };
    // Unlike fill(), real keyboard editing establishes the browser undo history.
    await input.click();
    await input.pressSequentially("alpha");
    await expectDraft("alpha");
    await page.evaluate(() => { window.__contextReview.clipboard = "_PASTE"; });
    await input.press("Shift+F10");
    await waitForMenu(page);
    await choose(page, "粘贴");
    await expectDraft("alpha_PASTE");
    await input.press(`${modifier}+z`);
    await expectDraft("alpha");
    await input.press(`${modifier}+Shift+z`);
    await expectDraft("alpha_PASTE");
    await input.evaluate((element) => { element.focus(); element.setSelectionRange(0, 5); });
    await input.press("Shift+F10");
    await waitForMenu(page);
    await choose(page, "剪切");
    await expectDraft("_PASTE");
    assert.equal(await page.evaluate(() => window.__contextReview.clipboard), "alpha");
    await input.press(`${modifier}+z`);
    await expectDraft("alpha_PASTE");
    await input.press(`${modifier}+Shift+z`);
    await expectDraft("_PASTE");
    assert.equal((await calls(page, "send_text")).length, 0);
  });
  await check("invalid paste into a numeric setting preserves its existing value", async (page) => {
    await rightClick(page, page.locator(".local-device-trigger"));
    await choose(page, "偏好设置");
    const dialog = page.getByRole("dialog", { name: "偏好设置", exact: true });
    const input = dialog.getByRole("spinbutton", { name: "监听端口" });
    assert.equal(await input.inputValue(), "39871");
    await page.evaluate(() => { window.__contextReview.clipboard = "not-a-number"; });
    await input.scrollIntoViewIfNeeded();
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await rightClick(page, input);
    await choose(page, "粘贴并替换");
    await page.getByRole("alert").filter({ hasText: /数字|数值|格式/ }).waitFor();
    assert.equal(await input.inputValue(), "39871");
    assert.equal((await calls(page, "save_settings")).length, 0);
  });
  await check("delayed paste cannot replace the newly selected device draft", async (page) => {
    await select(page);
    const input = page.getByRole("textbox", { name: "输入消息" });
    await input.fill("A saved draft");
    await page.evaluate(() => { window.__contextReview.holdRead = true; });
    await rightClick(page, input);
    await choose(page, "粘贴");
    await page.waitForFunction(() => window.__contextReview.pendingReads.length === 1);
    await select(page, "B");
    await input.fill("B saved draft");
    await page.evaluate(() => window.__contextReview.releaseReads("late clipboard content"));
    await page.waitForFunction(() => window.__contextReview.drafts["peer-b"] === "B saved draft");
    assert.equal(await input.inputValue(), "B saved draft");
    await select(page, "A");
    assert.equal(await input.inputValue(), "A saved draft");
  });
  await check("text copy and failed-message retry keep the original message identity", async (page) => {
    await select(page);
    const text = page.locator(".text-bubble").filter({ hasText: "A 的消息" });
    await rightClick(page, text);
    await choose(page, "复制文字");
    assert.equal(await page.evaluate(() => window.__contextReview.clipboard), "A 的消息");
    await rightClick(page, page.locator(".text-bubble").filter({ hasText: "A 的失败消息" }));
    await choose(page, "重新发送");
    await page.waitForFunction(() => window.__contextReview.messages.find((item) => item.id === "failed-a").state === "sent");
    assert.deepEqual((await calls(page, "send_text")).map((call) => call.args), [{ deviceId: "peer-a", id: "failed-a", text: "A 的失败消息" }]);
  });
  await check("attachment open and reveal pass the exact task and entry identifiers", async (page) => {
    await select(page);
    const attachment = page.locator('.chat-attachment[aria-label="报告 A.txt 附件"]');
    await attachment.waitFor();
    await rightClick(page, attachment);
    await choose(page, "用系统应用打开");
    await rightClick(page, attachment);
    await choose(page, "在文件夹中显示");
    assert.deepEqual((await calls(page, "open_attachment")).map((call) => call.args), [
      { taskId: "file-a", entryId: "file-a-entry", reveal: false },
      { taskId: "file-a", entryId: "file-a-entry", reveal: true },
    ]);
  });
  await check("a transfer that finishes while its menu is open cannot be paused", async (page) => {
    await select(page);
    const task = page.locator('.transfer-bubble[aria-label="正在传输 A 传输任务"]');
    await rightClick(page, task);
    await page.evaluate(() => { window.__contextReview.tasks.find((item) => item.id === "active-a").state = "completed"; });
    await task.getByText("已完成", { exact: true }).waitFor();
    // A menu may close when its source changes; either behavior is safe.
    if (await menu(page).count()) await choose(page, "暂停传输");
    assert.equal((await calls(page, "control_transfer")).length, 0);
  });
  await check("history clear opens confirmation and affects only its selected record", async (page) => {
    await rightClick(page, page.locator(".local-device-trigger"));
    await choose(page, "传输历史");
    const row = page.locator(".history-row").filter({ hasText: "报告 A.txt" });
    await rightClick(page, row);
    await choose(page, "清除此条记录…");
    const confirmation = page.getByRole("dialog", { name: "清除这条历史记录？", exact: true });
    await confirmation.waitFor();
    assert.equal((await calls(page, "clear_history")).length, 0);
    await confirmation.getByRole("button", { name: "确认清除", exact: true }).click();
    assert.deepEqual((await calls(page, "clear_history")).map((call) => call.args), [{ ids: ["file-a"] }]);
    await row.waitFor({ state: "hidden" });
  });
  await check("keyboard context menus restore focus and stay inside a small viewport", async (page) => {
    await page.setViewportSize({ width: 900, height: 650 });
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    const row = deviceRow(page, "B");
    await row.focus();
    await page.keyboard.press("Shift+F10");
    await waitForMenu(page);
    await page.keyboard.press("End");
    assert.equal(await page.evaluate(() => document.activeElement.textContent), "解除配对…");
    await page.keyboard.press("Escape");
    await menu(page).waitFor({ state: "hidden" });
    assert.equal(await row.evaluate((element) => element === document.activeElement), true);
    await row.evaluate((element) => element.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2, clientX: 899, clientY: 649 })));
    await waitForMenu(page);
    const box = await menu(page).boundingBox();
    assert.ok(box.x >= 0 && box.y >= 0 && box.x + box.width <= 900 && box.y + box.height <= 650, JSON.stringify(box));
    if (process.env.FILEMASTER_CONTEXT_SCREENSHOT) await page.screenshot({ path: process.env.FILEMASTER_CONTEXT_SCREENSHOT });
    await page.keyboard.press("Escape");
    await row.focus();
    await page.keyboard.press("Shift+F10");
    await page.keyboard.press("Home");
    await page.keyboard.press("ArrowDown");
    await page.keyboard.press("Enter");
    await page.getByRole("complementary", { name: "设备详情" }).getByText("电脑 B", { exact: true }).waitFor();
  });
  await check("scroll dismisses a context menu", async (page) => {
    await select(page);
    await rightClick(page, page.locator(".text-bubble").filter({ hasText: "A 的消息" }));
    await page.getByRole("log").evaluate((element) => element.dispatchEvent(new Event("scroll", { bubbles: true })));
    await menu(page).waitFor({ state: "hidden" });
  });
  await check("editing menus work inside a modal and Escape closes only the menu", async (page) => {
    await page.getByRole("button", { name: "添加电脑", exact: true }).first().click();
    const dialog = page.getByRole("dialog", { name: "添加电脑", exact: true });
    const input = dialog.getByRole("textbox", { name: "对方 IP 地址与端口" });
    await input.fill("192.0.2.50:39871");
    await rightClick(page, input);
    await page.keyboard.press("Escape");
    await menu(page).waitFor({ state: "hidden" });
    assert.equal(await dialog.isVisible(), true);
    await page.evaluate(() => { window.__contextReview.clipboard = "192.0.2.51:39871"; });
    await input.evaluate((element) => { element.focus(); element.select(); });
    await input.press("Shift+F10");
    await waitForMenu(page);
    await choose(page, "粘贴");
    await page.waitForFunction(() => document.querySelector('.form-field input').value === "192.0.2.51:39871");
    assert.equal((await calls(page, "connect_peer")).length, 0);
  });
  await check("remote canvas sends input only during explicitly acquired control", async (page) => {
    await page.goto(`${baseUrl}/?remote=fixture-remote`);
    const canvas = page.locator("canvas.remote-screen:not(.is-empty)");
    const control = page.getByTestId("remote-control");
    const route = page.getByTestId("remote-operation-status");
    await canvas.waitFor();

    const sends = async () => (await calls(page, "remote_input")).map((call) => call.args.input);
    const scroll = () => canvas.evaluate((target) => {
      const bounds = target.getBoundingClientRect();
      return !target.dispatchEvent(new WheelEvent("wheel", {
        cancelable: true,
        bubbles: true,
        clientX: bounds.x + bounds.width / 2,
        clientY: bounds.y + bounds.height / 2,
        deltaY: 240,
      }));
    });
    const assertLocal = async () => {
      assert.match(await route.innerText(), /输入目的端：本机/);
      const before = (await sends()).filter((input) => input.type !== "release_all");
      await canvas.hover();
      assert.equal(await scroll(), false, "Local scrolling should keep its browser default");
      await canvas.press("k");
      const after = (await sends()).filter((input) => input.type !== "release_all");
      assert.deepEqual(after, before, "Passive pointer, scrolling and keys must stay local");
    };

    await assertLocal();
    await control.press("Enter");
    assert.match(await route.innerText(), /输入目的端：远端/);
    await canvas.press("k");
    assert.equal(await scroll(), true);
    assert.ok((await sends()).some((input) => input.type === "key" && input.code === "KeyK" && input.down));
    assert.ok((await sends()).some((input) => input.type === "scroll" && input.y > 0));
    await page.getByTestId("remote-release").click();
    assert.equal((await sends()).at(-1)?.type, "release_all");
    await assertLocal();

    await canvas.click();
    assert.match(await route.innerText(), /输入目的端：远端/);
    await page.keyboard.down("k");
    await canvas.press("Escape");
    await page.keyboard.up("k");
    assert.equal((await sends()).at(-1)?.type, "release_all");
    await assertLocal();

    await canvas.click();
    assert.match(await route.innerText(), /输入目的端：远端/);
    await control.focus();
    assert.equal((await sends()).at(-1)?.type, "release_all");
    await assertLocal();
  });
  await check("remote canvas still forwards right-button down and up to its fixture session", async (page) => {
    await page.goto(`${baseUrl}/?remote=fixture-remote`);
    const canvas = page.locator("canvas.remote-screen:not(.is-empty)");
    await canvas.waitFor();
    await canvas.click({ button: "right" });
    await page.waitForFunction(() => window.__contextReview.calls.some((call) => call.cmd === "remote_input" && call.args.input.type === "pointer_button" && !call.args.input.down));
    const buttons = (await calls(page, "remote_input")).filter((call) => call.args.input.type === "pointer_button");
    assert.deepEqual(buttons.map((call) => call.args), [
      { id: "fixture-remote", input: { type: "pointer_button", button: "right", down: true }, revision: 1 },
      { id: "fixture-remote", input: { type: "pointer_button", button: "right", down: false }, revision: 1 },
    ]);
    assert.equal(await menu(page).count(), 0);
  });
  for (const profile of ["legacy", "mac", "no-window"]) {
    await check(`remote clipboard read and write remain usable with ${profile}`, async (page) => {
      const panel = await openRemoteClipboard(page, profile);
      await readRemoteClipboard(panel).click();
      await page.waitForFunction(() => document.querySelector("#remote-clipboard-text").value === "远端文字 🎉");
      await clipboardText(panel).fill("写回 🎉\n第二行");
      assert.equal(await pasteRemoteClipboard(panel).isDisabled(), true);
      await writeRemoteClipboard(panel).click();
      await panel.getByRole("status").filter({ hasText: "请在远端手动粘贴" }).waitFor();
      const manualWrites = await calls(page, "remote_clipboard_set");
      const operations = await remoteOperations(page);
      if (profile === "no-window") {
        assert.equal((await calls(page, "remote_clipboard_get")).length, 0);
        assert.equal(manualWrites.length, 0);
        const write = operations.find((call) => call.action === "clipboard_write");
        assert.equal(write.args.text, "写回 🎉\n第二行");
        assert.equal(operations.filter((call) => call.action === "clipboard_read").length, 1);
      } else {
        assert.equal((await calls(page, "remote_clipboard_get")).length, 1);
        assert.deepEqual(manualWrites.map((call) => call.args.text), ["写回 🎉\n第二行"]);
      }
      assert.equal(operations.some((call) => call.action === "control_acquire"), false);
    });
  }
  await check("remote clipboard verified paste still binds the observed and restored target", async (page) => {
    const panel = await openRemoteClipboard(page, "windows");
    await panel.getByText(/粘贴目标.*远端测试窗口/).waitFor();
    await clipboardText(panel).fill("验证窗口");
    await pasteRemoteClipboard(panel).click();
    await panel.getByText("结果已验证", { exact: true }).waitFor();
    const operations = (await remoteOperations(page)).filter((call) => call.action !== "session_state");
    assert.deepEqual(operations.map((call) => call.action), ["control_acquire", "window_focus", "input_paste", "control_release"]);
    assert.equal(operations[1].args.windowId, "fixture-window");
    assert.equal(operations[2].args.expectedWindowId, "fixture-window");
    assert.equal(operations[2].args.expectedFocusVersion, 4);
    assert.equal(operations[2].args.controlLeaseId, "fixture-lease");
  });
  for (const profile of ["unknown", "denied"]) {
    await check(`remote clipboard never repeats a guarded write after ${profile}`, async (page) => {
      const panel = await openRemoteClipboard(page, profile);
      await clipboardText(panel).fill("只提交一次");
      await writeRemoteClipboard(panel).click();
      if (profile === "unknown") {
        await page.getByTestId("remote-operation-status").getByText(/结果未知/).first().waitFor();
      } else {
        await page.getByRole("alert").filter({ hasText: "permission_denied" }).waitFor();
      }
      assert.equal((await calls(page, "remote_clipboard_set")).length, 0);
      assert.equal((await remoteOperations(page)).filter((call) => call.action === "clipboard_write").length, 1);
    });
  }
  await check("screenshot right-click still cancels selection instead of opening a menu", async (page) => {
    await page.goto(`${baseUrl}/?screenshot=fixture`);
    const surface = page.getByRole("application", { name: "框选截图，按 Escape 取消" });
    await surface.getByText("拖动框选区域 · 松开后预览 · Esc 或右键取消", { exact: true }).waitFor();
    await surface.click({ button: "right", position: { x: 100, y: 100 } });
    await page.waitForFunction(() => window.__contextReview.calls.some((call) => call.cmd === "finish_screenshot"));
    assert.deepEqual((await calls(page, "finish_screenshot")).map((call) => call.args), [{ rect: null }]);
    assert.equal(await menu(page).count(), 0);
  });
} finally { await browser.close(); }
console.log(JSON.stringify({ passed: results.filter((item) => item.passed).length, results }, null, 2));
if (results.some((item) => !item.passed)) process.exitCode = 1;
