import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { loadRun } from "./evidence.mjs";
import { CASE_DEFINITIONS, prepare } from "./prepare.mjs";

test("preparation binds the real source and leaves every cross-machine case blocked with no samples", async t => {
  const temp = await mkdtemp(join(tmpdir(), "filemaster-prepare-test-"));
  t.after(() => rm(temp, { recursive: true, force: true }));
  const dir = join(temp, "preparation");
  const result = await prepare(dir);
  assert.equal(result.source.commit, execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim());
  assert.equal(result.status, "blocked");
  const run = await loadRun(dir);
  assert.equal(run.manifest.kind, "preparation");
  assert.equal(run.samples.length, 0);
  assert.equal(run.cases.length, 20);
  assert.equal(CASE_DEFINITIONS.length, 20);
  assert.ok(run.cases.every(c => c.status === "blocked" && c.evidence.length === 0));
  assert.equal(run.manifest.environment.controller, null);
  assert.equal(run.manifest.environment.controlled, null);
  const original = await readFile(join(dir, "run.json"), "utf8");
  await assert.rejects(prepare(dir), { code: "EEXIST" });
  assert.equal(await readFile(join(dir, "run.json"), "utf8"), original);
});
