import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, stat, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { CLIPBOARD_LIMIT, makeTestFiles, textFixtures } from "./make-test-files.mjs";

test("public text cases preserve Unicode, quotes, line endings and exact byte boundaries", () => {
  const fixtures = textFixtures();
  const lf = fixtures.get("剪贴板/复杂文本 LF.txt");
  assert.match(lf, /中文/);
  assert.match(lf, /🌙🙂/);
  assert.ok(lf.includes('"双引号"'));
  assert.ok(lf.includes("'单引号'"));
  assert.ok(lf.includes("C:\\测试目录\\sample.txt"));
  assert.ok(lf.includes("\n\n"));
  assert.equal(fixtures.get("剪贴板/复杂文本 CRLF.txt").replaceAll("\r\n", "\n"), lf);
  assert.equal(fixtures.get("剪贴板/末尾换行.txt"), lf + "\n");
  assert.equal(fixtures.get("剪贴板/空文本.txt"), "");
  for (const [path, value] of fixtures) {
    if (typeof value === "string") assert.equal(new TextDecoder("utf-8", { fatal: true }).decode(Buffer.from(value)), value, path);
  }
  assert.equal(Buffer.byteLength(fixtures.get("剪贴板/上限 65536 UTF8字节.txt")), CLIPBOARD_LIMIT);
  assert.equal(Buffer.byteLength(fixtures.get("剪贴板/超限 65537 UTF8字节.txt")), CLIPBOARD_LIMIT + 1);
});

test("generated directory manifest matches actual files, preserves empty directories and refuses reuse", async t => {
  const parent = await mkdtemp(join(tmpdir(), "filemaster-fixtures-test-"));
  t.after(() => rm(parent, { recursive: true, force: true }));
  const root = join(parent, "new");
  const manifest = await makeTestFiles(root);
  assert.equal(manifest.entries.length, 8);
  assert.ok(manifest.totalBytes < 256 * 1024);
  for (const entry of manifest.entries) {
    const content = await readFile(join(root, entry.relativePath));
    assert.equal(content.length, entry.bytes);
    assert.equal(createHash("sha256").update(content).digest("hex"), entry.sha256);
  }
  assert.ok((await stat(join(root, "目录传输/空目录"))).isDirectory());
  const saved = await readFile(join(root, "manifest.json"), "utf8");
  await assert.rejects(makeTestFiles(root), { code: "EEXIST" });
  assert.equal(await readFile(join(root, "manifest.json"), "utf8"), saved);
  await symlink(root, join(parent, "link"), "dir");
  await assert.rejects(makeTestFiles(join(parent, "link")), { code: "EEXIST" });
});
