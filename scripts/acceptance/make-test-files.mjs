#!/usr/bin/env node
// Creates public, deterministic test content. It never reads the clipboard or
// copies user files, and never reuses an existing destination directory.
import { createHash } from "node:crypto";
import { mkdir, open, writeFile } from "node:fs/promises";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

export const MIB = 1024 * 1024;
export const CLIPBOARD_LIMIT = 64 * 1024;

export function textFixtures() {
  const paragraph = 'FileMaster 验收：中文、emoji 🌙🙂、"双引号"、\'单引号\'、反斜杠 C:\\测试目录\\sample.txt\n\n空行之后；这只是测试文字。';
  const token = "中文🙂\\\"\n";
  const unitBytes = Buffer.byteLength(token);
  const repeated = token.repeat(Math.floor(CLIPBOARD_LIMIT / unitBytes));
  const boundary = repeated + "x".repeat(CLIPBOARD_LIMIT - Buffer.byteLength(repeated));
  return new Map([
    ["剪贴板/复杂文本 LF.txt", paragraph],
    ["剪贴板/复杂文本 CRLF.txt", paragraph.replaceAll("\n", "\r\n")],
    ["剪贴板/末尾换行.txt", paragraph + "\n"],
    ["剪贴板/空文本.txt", ""],
    ["剪贴板/上限 65536 UTF8字节.txt", boundary],
    ["剪贴板/超限 65537 UTF8字节.txt", boundary + "x"],
    ["目录传输/中文 空格/普通文件.txt", "FileMaster directory-transfer fixture\n"],
    ["目录传输/零字节.bin", Buffer.alloc(0)],
  ]);
}

async function binaryFixture(path, bytes) {
  const handle = await open(path, "wx", 0o600);
  const hash = createHash("sha256");
  // Bounded memory and non-sparse writes: all bytes must actually traverse the
  // transfer channel. Public repeating data is NOT a compression benchmark.
  const block = Buffer.alloc(MIB);
  for (let i = 0; i < block.length; i++) block[i] = (i * 31 + (i >>> 8) + 17) & 255;
  try {
    let written = 0;
    while (written < bytes) {
      const chunk = block.subarray(0, Math.min(block.length, bytes - written));
      let offset = 0;
      while (offset < chunk.length) {
        const result = await handle.write(chunk, offset, chunk.length - offset);
        if (!result.bytesWritten) throw new Error("File write made no progress");
        offset += result.bytesWritten;
      }
      hash.update(chunk);
      written += chunk.length;
    }
    await handle.sync();
  } finally {
    await handle.close();
  }
  return { bytes, sha256: hash.digest("hex") };
}

export async function makeTestFiles(destination, { large = false } = {}) {
  if (typeof destination !== "string" || !destination.trim()) throw new Error("--out is required");
  const root = resolve(destination);
  await mkdir(dirname(root), { recursive: true });
  // No recursive mkdir on the final directory: existing fixtures are evidence
  // and must not be overwritten, including after an interrupted generation.
  await mkdir(root, { mode: 0o700 });
  const entries = [];
  for (const [relativePath, value] of textFixtures()) {
    const content = Buffer.isBuffer(value) ? value : Buffer.from(value, "utf8");
    const path = resolve(root, relativePath);
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, content, { flag: "wx", mode: 0o600 });
    entries.push({ relativePath, bytes: content.length, sha256: createHash("sha256").update(content).digest("hex") });
  }
  await mkdir(resolve(root, "目录传输/空目录"));
  if (large) {
    for (const [relativePath, bytes] of [["目录传输/中文 空格/72 MiB.bin", 72 * MIB], ["目录传输/1025 MiB.bin", 1025 * MIB]]) {
      entries.push({ relativePath, ...await binaryFixture(resolve(root, relativePath), bytes) });
    }
  }
  const manifest = {
    schemaVersion: 1,
    fixtureVersion: "filemaster-public-test-data-v1",
    contentClassification: "public_generated_test_content",
    createdAt: new Date().toISOString(),
    large,
    totalBytes: entries.reduce((total, entry) => total + entry.bytes, 0),
    directories: ["剪贴板", "目录传输", "目录传输/中文 空格", "目录传输/空目录"],
    entries,
    warnings: [
      "These files are inputs, not remote-transfer or clipboard acceptance evidence.",
      "Multiline and trailing-newline text must only be pasted into the test editor, never a terminal without explicit policy.",
      "Large files contain public repeating bytes; compression throughput cannot be inferred from them.",
    ],
  };
  await writeFile(resolve(root, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n", { flag: "wx", mode: 0o600 });
  return manifest;
}

async function main(args) {
  if (args.includes("--help")) {
    console.log("node scripts/acceptance/make-test-files.mjs --out NEW_DIRECTORY [--large]\n--large writes an additional 72 MiB and 1025 MiB; no files are transferred.");
    return;
  }
  let out;
  let large = false;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--out" && out === undefined && args[i + 1] && !args[i + 1].startsWith("--")) out = args[++i];
    else if (args[i] === "--large" && !large) large = true;
    else throw new Error(`Unknown, duplicate or incomplete argument: ${args[i]}`);
  }
  const manifest = await makeTestFiles(out, { large });
  console.log(JSON.stringify({ directory: resolve(out), files: manifest.entries.length, bytes: manifest.totalBytes, remoteVerified: false }));
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => { console.error(error.message); process.exitCode = 1; });
}
