#!/usr/bin/env node
// Evidence bookkeeping only. This tool neither operates FileMaster nor attests
// that an operator's supplied evidence came from a real remote machine.
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import * as fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const CASE_IDS = Array.from({ length: 20 }, (_, i) => `A${String(i + 1).padStart(2, "0")}`);
export const STAGES = ["total", "ack", "osInjection", "visibleChange", "filePersist", "fileVerify"];
const CORE_STAGES = ["total", "ack", "osInjection", "visibleChange"];
const PHASES = ["p0", "phase1", "phase2"];
export const REQUIRED_FAULTS = ["disconnect", "ack_loss", "remote_process_crash", "cancellation"];
const CASE_STATUSES = ["pass", "fail", "blocked", "not_run"];
const LIMIT = 1024 * 1024;
const ID = /^[A-Za-z0-9][A-Za-z0-9_-]{0,79}$/;
const COMMIT = /^[a-f0-9]{40}$/;
const SHA256 = /^[a-f0-9]{64}$/;

function fail(message) { throw new Error(message); }
function requireThat(condition, message) { if (!condition) fail(message); }
function object(value, fields, label, required = fields) {
  requireThat(value !== null && typeof value === "object" && !Array.isArray(value), `${label}: expected object`);
  requireThat(Object.keys(value).every((key) => fields.includes(key)), `${label}: unexpected field`);
  requireThat(required.every((key) => Object.hasOwn(value, key)), `${label}: missing field`);
  return value;
}
function string(value, label, max = 2048) {
  requireThat(typeof value === "string" && value.trim().length > 0 && value.length <= max && !value.includes("\0"), `${label}: expected nonempty bounded string`);
}
function id(value, label) { requireThat(typeof value === "string" && ID.test(value), `${label}: invalid identifier`); }
function integer(value, label, max = 1_000_000, min = 0) {
  requireThat(Number.isSafeInteger(value) && value >= min && value <= max, `${label}: integer out of range`);
}
function bool(value, label) { requireThat(typeof value === "boolean", `${label}: expected boolean`); }
function oneOf(value, allowed, label) { requireThat(allowed.includes(value), `${label}: invalid value`); }
function timestamp(value, label) {
  requireThat(typeof value === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(value) && Number.isFinite(Date.parse(value)) && new Date(value).toISOString() === value, `${label}: use an ISO UTC timestamp with milliseconds`);
}
function strings(value, label, max = 100, allowEmpty = false) {
  requireThat(Array.isArray(value) && value.length <= max && (allowEmpty || value.length > 0), `${label}: invalid list`);
  value.forEach((item) => string(item, label));
}
export function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`).join(",")}}`;
  return JSON.stringify(value);
}
function equivalent(a, b) { return canonical(a) === canonical(b); }
function scenarioPhase(scenario, manifest) {
  return scenario.minimumPhase ?? (scenario.kind === "fault" || scenario.id === manifest.measurement.coreScenarioId ? "p0" : "phase1");
}
function includedInPhase(scenario, manifest, phase) { return PHASES.indexOf(scenarioPhase(scenario, manifest)) <= PHASES.indexOf(phase); }

function validatePeer(peer, label) {
  if (peer === null) return;
  object(peer, ["deviceId", "machineKind", "os", "osVersion", "architecture", "displays", "viewerSize", "app"], label);
  ["deviceId", "os", "osVersion", "architecture"].forEach((field) => string(peer[field], `${label}.${field}`, 256));
  oneOf(peer.machineKind, ["physical", "virtual"], `${label}.machineKind`);
  requireThat(Array.isArray(peer.displays) && peer.displays.length > 0 && peer.displays.length <= 16, `${label}.displays: invalid list`);
  const ids = new Set();
  for (const display of peer.displays) {
    object(display, ["id", "width", "height", "x", "y", "scalePercent"], `${label}.display`);
    string(display.id, `${label}.display.id`, 256);
    requireThat(!ids.has(display.id), `${label}.display: duplicate ID`); ids.add(display.id);
    for (const dim of ["width", "height"]) integer(display[dim], `${label}.display.${dim}`, 32768, 1);
    for (const coord of ["x", "y"]) integer(display[coord], `${label}.display.${coord}`, 131072, -131072);
    requireThat(Number.isFinite(display.scalePercent) && display.scalePercent >= 50 && display.scalePercent <= 800, `${label}.display.scalePercent: out of range`);
  }
  if (peer.viewerSize !== null) {
    object(peer.viewerSize, ["width", "height"], `${label}.viewerSize`);
    for (const dim of ["width", "height"]) integer(peer.viewerSize[dim], `${label}.viewerSize.${dim}`, 32768, 1);
  }
  if (peer.app !== null) {
    object(peer.app, ["version", "sha256", "sourceCommit", "artifact"], `${label}.app`);
    string(peer.app.version, `${label}.app.version`, 128);
    string(peer.app.artifact, `${label}.app.artifact`, 1024);
    requireThat(typeof peer.app.sha256 === "string" && SHA256.test(peer.app.sha256), `${label}.app.sha256: full lowercase SHA256 required`);
    requireThat(typeof peer.app.sourceCommit === "string" && COMMIT.test(peer.app.sourceCommit), `${label}.app.sourceCommit: full lowercase commit required`);
  }
}

export function validateManifest(manifest) {
  object(manifest, ["schemaVersion", "runId", "kind", "evidenceKind", "createdAt", "source", "environment", "measurement"], "manifest");
  requireThat(manifest.schemaVersion === 1, "manifest: unsupported schemaVersion");
  id(manifest.runId, "runId");
  oneOf(manifest.kind, ["baseline", "candidate", "preparation"], "kind");
  oneOf(manifest.evidenceKind, ["real_cross_machine", "automated_test"], "evidenceKind");
  timestamp(manifest.createdAt, "createdAt");
  object(manifest.source, ["commit", "dirty"], "source");
  requireThat(typeof manifest.source.commit === "string" && COMMIT.test(manifest.source.commit), "source.commit: full lowercase commit required");
  bool(manifest.source.dirty, "source.dirty");
  const env = object(manifest.environment, ["controller", "controlled", "network", "targetApplications"], "environment");
  validatePeer(env.controller, "controller"); validatePeer(env.controlled, "controlled");
  object(env.network, ["profile", "transport"], "network");
  string(env.network.profile, "network.profile", 1024); string(env.network.transport, "network.transport", 256);
  requireThat(Array.isArray(env.targetApplications) && env.targetApplications.length <= 32, "targetApplications: invalid list");
  env.targetApplications.forEach((app) => {
    object(app, ["name", "version"], "targetApplication");
    string(app.name, "targetApplication.name", 256); string(app.version, "targetApplication.version", 256);
  });
  if (manifest.evidenceKind === "real_cross_machine") {
    requireThat(env.controller !== null && env.controlled !== null && env.controller.app !== null && env.controlled.app !== null, "real evidence requires both machines and both build identities");
    requireThat(env.controller.machineKind === "physical" && env.controlled.machineKind === "physical", "real acceptance requires independent physical machines");
    requireThat(env.controller.deviceId !== env.controlled.deviceId, "real acceptance requires different devices");
    requireThat(env.controller.os === "macOS" && env.controlled.os === "Windows 11", "real acceptance requires macOS controlling Windows 11");
    requireThat(env.targetApplications.length > 0, "real acceptance requires target application versions");
  }
  const measure = object(manifest.measurement, ["protocolId", "coreScenarioId", "roundTripDefinition", "clock", "requiredFaults", "scenarios"], "measurement");
  id(measure.protocolId, "protocolId"); id(measure.coreScenarioId, "coreScenarioId");
  string(measure.roundTripDefinition, "roundTripDefinition", 2048);
  requireThat(measure.clock === "single_observer_monotonic", "measurement.clock: use one observer's monotonic clock; do not subtract unsynchronized host clocks");
  strings(measure.requiredFaults, "requiredFaults", 32);
  measure.requiredFaults.forEach((fault) => id(fault, "fault"));
  requireThat(new Set(measure.requiredFaults).size === measure.requiredFaults.length, "requiredFaults: duplicates");
  requireThat(REQUIRED_FAULTS.every((fault) => measure.requiredFaults.includes(fault)), "requiredFaults: required failure modes missing");
  requireThat(Array.isArray(measure.scenarios) && measure.scenarios.length > 0 && measure.scenarios.length <= 100, "scenarios: invalid list");
  const scenarioIds = new Set();
  for (const scenario of measure.scenarios) {
    const fields = ["id", "kind", "fault", "startBoundary", "endBoundary", "steps", "payloadId", "requiredStages", "minimumPhase"];
    object(scenario, fields, "scenario", fields.filter((field) => field !== "minimumPhase"));
    id(scenario.id, "scenario.id"); requireThat(!scenarioIds.has(scenario.id), "scenario: duplicate ID"); scenarioIds.add(scenario.id);
    oneOf(scenario.kind, ["normal", "fault"], "scenario.kind");
    if (scenario.kind === "fault") {
      id(scenario.fault, "scenario.fault"); requireThat(measure.requiredFaults.includes(scenario.fault), "scenario.fault: not declared in requiredFaults");
    } else requireThat(scenario.fault === null, "normal scenario cannot contain fault");
    ["startBoundary", "endBoundary", "payloadId"].forEach((field) => string(scenario[field], `scenario.${field}`, 2048));
    strings(scenario.steps, "scenario.steps", 100);
    if (Object.hasOwn(scenario, "minimumPhase")) oneOf(scenario.minimumPhase, PHASES, "scenario.minimumPhase");
    if (scenario.id === measure.coreScenarioId) requireThat(scenarioPhase(scenario, manifest) === "p0", "core scenario must belong to P0");
    requireThat(Array.isArray(scenario.requiredStages) && scenario.requiredStages.includes("total") && scenario.requiredStages.every((stage) => STAGES.includes(stage)) && new Set(scenario.requiredStages).size === scenario.requiredStages.length, "scenario.requiredStages: use unique supported stages including total");
    if (scenario.id === measure.coreScenarioId) requireThat(CORE_STAGES.every((stage) => scenario.requiredStages.includes(stage)), "core scenario requires total, ack, osInjection and visibleChange timings in candidate evidence");
  }
  requireThat(measure.scenarios.some((s) => s.id === measure.coreScenarioId && s.kind === "normal"), "coreScenarioId: missing normal scenario");
  requireThat(measure.requiredFaults.every((fault) => measure.scenarios.some((s) => s.fault === fault)), "requiredFaults: missing scenario definitions");
  return manifest;
}

function validateEvidencePaths(paths) {
  strings(paths, "evidence", 100, true);
  requireThat(new Set(paths).size === paths.length, "evidence: duplicate path");
  for (const file of paths) {
    requireThat(!file.includes("\\") && file.startsWith("evidence/") && file.split("/").every((part) => part !== "" && part !== "." && part !== "..") && !file.includes(":"), "evidence: use relative evidence/ paths without traversal");
  }
}

export function validateSample(sample, manifest) {
  object(sample, ["sampleId", "scenarioId", "round", "startedAt", "finishedAt", "status", "durationsMs", "unavailableStages", "counts", "safety", "evidence", "reason"], "sample");
  id(sample.sampleId, "sampleId"); id(sample.scenarioId, "scenarioId");
  requireThat(manifest.measurement.scenarios.some((s) => s.id === sample.scenarioId), "sample.scenarioId: not declared");
  integer(sample.round, "round", 1_000_000, 1);
  timestamp(sample.startedAt, "startedAt"); timestamp(sample.finishedAt, "finishedAt");
  requireThat(sample.finishedAt >= sample.startedAt && sample.startedAt >= manifest.createdAt, "sample: timestamps precede the run or are reversed");
  oneOf(sample.status, ["pass", "fail", "unknown"], "sample.status");
  object(sample.durationsMs, STAGES, "durationsMs");
  object(sample.unavailableStages, STAGES, "unavailableStages", []);
  for (const stage of STAGES) {
    const value = sample.durationsMs[stage];
    if (value === null) string(sample.unavailableStages[stage], `unavailableStages.${stage}`, 512);
    else {
      requireThat(Number.isFinite(value) && value >= 0 && value <= 86_400_000, `durationsMs.${stage}: out of range`);
      requireThat(!Object.hasOwn(sample.unavailableStages, stage), `unavailableStages.${stage}: duration is available`);
    }
  }
  requireThat(sample.durationsMs.total !== null, "sample: total monotonic duration is required");
  requireThat(STAGES.every((stage) => sample.durationsMs[stage] === null || sample.durationsMs[stage] <= sample.durationsMs.total), "sample: a stage duration cannot exceed the complete workflow duration");
  object(sample.counts, ["roundTrips", "relocalizations", "manualRecoveries"], "counts");
  Object.entries(sample.counts).forEach(([key, value]) => integer(value, `counts.${key}`));
  object(sample.safety, ["wrongDestination", "textCorruption", "duplicateSideEffect", "unmarkedUncertainty"], "safety");
  Object.entries(sample.safety).forEach(([key, value]) => bool(value, `safety.${key}`));
  if (sample.status === "pass") {
    requireThat(!Object.values(sample.safety).some(Boolean) && sample.counts.manualRecoveries === 0, "sample: safety violations or manual recovery cannot be automatic passes");
    requireThat(sample.reason === null, "sample.reason: successful samples use null");
  } else string(sample.reason, "sample.reason", 2048);
  validateEvidencePaths(sample.evidence);
  requireThat(sample.evidence.length > 0, "sample: an evidence file is required");
  return sample;
}

export function validateCase(record, manifest) {
  object(record, ["caseId", "revision", "status", "observedAt", "steps", "expected", "actual", "evidence"], "case");
  oneOf(record.caseId, CASE_IDS, "caseId"); integer(record.revision, "revision", 10000, 1);
  oneOf(record.status, CASE_STATUSES, "case.status"); timestamp(record.observedAt, "case.observedAt");
  requireThat(record.observedAt >= manifest.createdAt, "case: observation precedes run");
  strings(record.steps, "case.steps", 100);
  string(record.expected, "case.expected", 4096); string(record.actual, "case.actual", 4096);
  validateEvidencePaths(record.evidence);
  if (["pass", "fail"].includes(record.status)) requireThat(record.evidence.length > 0, "tested case requires evidence files");
  if (record.status === "pass") requireThat(manifest.evidenceKind === "real_cross_machine" && ["baseline", "candidate"].includes(manifest.kind) && !manifest.source.dirty, "A01-A20 passes require real cross-machine evidence from a clean source commit");
  return record;
}

async function readJson(file) {
  const stat = await fs.lstat(file);
  requireThat(stat.isFile() && !stat.isSymbolicLink() && stat.size <= LIMIT, "JSON input must be a regular file no larger than 1 MiB");
  const data = await fs.readFile(file, "utf8");
  requireThat(Buffer.byteLength(data) <= LIMIT, "JSON input exceeded 1 MiB while being read");
  try { return JSON.parse(data); } catch { fail("invalid JSON input"); }
}
async function exclusiveJson(file, value) {
  const handle = await fs.open(file, "wx", 0o600);
  try { await handle.writeFile(`${JSON.stringify(value, null, 2)}\n`); await handle.sync(); }
  finally { await handle.close(); }
}
async function requireDirectory(dir) {
  const info = await fs.lstat(dir);
  requireThat(info.isDirectory() && !info.isSymbolicLink(), "run directories must not be symbolic links");
}
async function hashEvidence(dir, relativePath) {
  let current = dir;
  const pieces = relativePath.split("/");
  for (let i = 0; i < pieces.length; i += 1) {
    current = path.join(current, pieces[i]);
    const stat = await fs.lstat(current);
    requireThat(!stat.isSymbolicLink() && (i === pieces.length - 1 ? stat.isFile() : stat.isDirectory()), "evidence must be a regular file beneath the run, without links");
  }
  const before = await fs.stat(current);
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(current)) hash.update(chunk);
  const after = await fs.stat(current);
  requireThat(before.size === after.size && before.mtimeMs === after.mtimeMs && before.ino === after.ino, "evidence changed while hashing");
  return { path: relativePath, bytes: after.size, sha256: hash.digest("hex") };
}
async function makeRecord(dir, payload) {
  return { schemaVersion: 1, payload, evidenceFiles: await Promise.all(payload.evidence.map((file) => hashEvidence(dir, file))) };
}

export async function initRun(dir, manifest) {
  validateManifest(manifest);
  await fs.mkdir(path.dirname(path.resolve(dir)), { recursive: true });
  await fs.mkdir(dir, { mode: 0o700 }); // EEXIST is deliberate: never replace evidence.
  await exclusiveJson(path.join(dir, "run.json"), manifest);
  for (const name of ["samples", "cases", "evidence"]) await fs.mkdir(path.join(dir, name), { mode: 0o700 });
  return { runId: manifest.runId, created: true };
}

async function withWriteLock(dir, action) {
  await requireDirectory(dir);
  let lock;
  try { lock = await fs.open(path.join(dir, ".write-lock"), "wx", 0o600); }
  catch (error) { if (error.code === "EEXIST") fail("run is being written or has a stale .write-lock; inspect the owner before removing a stale lock"); throw error; }
  try { await lock.writeFile(`${process.pid}\n`); return await action(); }
  finally { await lock.close(); await fs.unlink(path.join(dir, ".write-lock")); }
}

async function records(dir, subdir, validator, manifest) {
  const root = path.join(dir, subdir); await requireDirectory(root);
  const names = (await fs.readdir(root)).sort();
  requireThat(names.length <= 10000, "run: too many records");
  const result = [];
  for (const name of names) {
    requireThat(/^[A-Za-z0-9_-]+\.json$/.test(name), "run: unexpected record filename");
    const record = await readJson(path.join(root, name));
    object(record, ["schemaVersion", "payload", "evidenceFiles"], "record");
    requireThat(record.schemaVersion === 1, "record: unsupported schemaVersion");
    validator(record.payload, manifest);
    requireThat(Array.isArray(record.evidenceFiles) && record.evidenceFiles.length === record.payload.evidence.length, "record: evidence list mismatch");
    record.evidenceFiles.forEach((file, i) => {
      object(file, ["path", "bytes", "sha256"], "evidenceFile");
      requireThat(file.path === record.payload.evidence[i] && typeof file.sha256 === "string" && SHA256.test(file.sha256), "record: evidence identity mismatch");
      integer(file.bytes, "evidenceFile.bytes", Number.MAX_SAFE_INTEGER);
    });
    result.push(record);
  }
  return result;
}

export async function loadRun(dir, verifyEvidence = true) {
  await requireDirectory(dir);
  const manifest = validateManifest(await readJson(path.join(dir, "run.json")));
  const samples = await records(dir, "samples", validateSample, manifest);
  const cases = await records(dir, "cases", validateCase, manifest);
  const sampleIds = new Set(); const rounds = new Set(); const caseKeys = new Set();
  for (const { payload: sample } of samples) {
    requireThat(!sampleIds.has(sample.sampleId), "run: duplicate sampleId"); sampleIds.add(sample.sampleId);
    const round = `${sample.scenarioId}/${sample.round}`;
    requireThat(!rounds.has(round), "run: duplicate scenario round"); rounds.add(round);
  }
  for (const { payload: record } of cases) {
    const key = `${record.caseId}/${record.revision}`;
    requireThat(!caseKeys.has(key), "run: duplicate case revision"); caseKeys.add(key);
  }
  for (const caseId of CASE_IDS) {
    const revisions = cases.filter((r) => r.payload.caseId === caseId).map((r) => r.payload).sort((a, b) => a.revision - b.revision);
    revisions.forEach((r, i) => requireThat(r.revision === i + 1 && (i === 0 || r.observedAt >= revisions[i - 1].observedAt), "run: case revision gap or reversed observation time"));
  }
  const evidenceIssues = [];
  if (verifyEvidence) {
    const checked = new Map();
    for (const record of [...samples, ...cases]) for (const file of record.evidenceFiles) {
      try {
        if (!checked.has(file.path)) checked.set(file.path, await hashEvidence(dir, file.path));
        if (!equivalent(file, checked.get(file.path))) evidenceIssues.push({ path: file.path, reason: "hash_or_size_mismatch" });
      } catch { evidenceIssues.push({ path: file.path, reason: "missing_unreadable_or_unsafe_evidence" }); }
    }
  }
  return { manifest, samples: samples.map((r) => r.payload), cases: cases.map((r) => r.payload), evidenceIssues };
}

export async function addSample(dir, sample) {
  return withWriteLock(dir, async () => {
    const run = await loadRun(dir, false); validateSample(sample, run.manifest);
    const name = path.join(dir, "samples", `${sample.sampleId}.json`);
    const record = await makeRecord(dir, sample);
    const old = run.samples.find((s) => s.sampleId === sample.sampleId);
    if (old) {
      requireThat(equivalent(await readJson(name), record), "request_conflict: sample ID already has different content or evidence");
      return { sampleId: sample.sampleId, reused: true };
    }
    requireThat(!run.samples.some((s) => s.scenarioId === sample.scenarioId && s.round === sample.round), "request_conflict: scenario round already recorded");
    await exclusiveJson(name, record);
    return { sampleId: sample.sampleId, reused: false };
  });
}

export async function addCase(dir, record) {
  return withWriteLock(dir, async () => {
    const run = await loadRun(dir, false); validateCase(record, run.manifest);
    const name = path.join(dir, "cases", `${record.caseId}-${String(record.revision).padStart(5, "0")}.json`);
    const stored = await makeRecord(dir, record);
    const old = run.cases.find((r) => r.caseId === record.caseId && r.revision === record.revision);
    if (old) {
      requireThat(equivalent(await readJson(name), stored), "request_conflict: case revision already has different content or evidence");
      return { caseId: record.caseId, revision: record.revision, reused: true };
    }
    const previous = run.cases.filter((r) => r.caseId === record.caseId).sort((a, b) => b.revision - a.revision)[0];
    requireThat(record.revision === (previous?.revision ?? 0) + 1, "case: revision must advance by one");
    requireThat(!previous || record.observedAt >= previous.observedAt, "case: observation time cannot move backwards");
    await exclusiveJson(name, stored);
    return { caseId: record.caseId, revision: record.revision, reused: false };
  });
}

export function statistics(values, totalCount = values.length) {
  const sorted = [...values].sort((a, b) => a - b);
  const percentile = (q) => sorted.length ? sorted[Math.ceil(q * sorted.length) - 1] : null;
  return { n: sorted.length, missing: totalCount - sorted.length, p50: percentile(0.5), p95: percentile(0.95), max: sorted.at(-1) ?? null, mean: sorted.length ? sorted.reduce((a, b) => a + b, 0) / sorted.length : null };
}
function summarizeSamples(samples) {
  const failed = samples.filter((s) => s.status !== "pass").length;
  return {
    n: samples.length,
    failed,
    unknown: samples.filter((s) => s.status === "unknown").length,
    failureRate: samples.length ? failed / samples.length : null,
    stagesMs: Object.fromEntries(STAGES.map((stage) => [stage, statistics(samples.map((s) => s.durationsMs[stage]).filter((v) => v !== null), samples.length)])),
    unavailableReasons: Object.fromEntries(STAGES.map((stage) => [stage, [...new Set(samples.filter((s) => s.durationsMs[stage] === null).map((s) => s.unavailableStages[stage]))]])),
    counts: Object.fromEntries(["roundTrips", "relocalizations", "manualRecoveries"].map((key) => [key, statistics(samples.map((s) => s.counts[key]))])),
  };
}

export function buildReport(run) {
  const { manifest, samples, cases, evidenceIssues } = run;
  const core = samples.filter((s) => s.scenarioId === manifest.measurement.coreScenarioId).sort((a, b) => a.round - b.round);
  let streak = 0; let longestStreak = 0; let previous = null;
  for (const sample of core) {
    const clean = sample.status === "pass" && sample.counts.manualRecoveries === 0 && !Object.values(sample.safety).some(Boolean);
    streak = clean ? (previous !== null && sample.round === previous + 1 ? streak : 0) + 1 : 0;
    longestStreak = Math.max(streak, longestStreak); previous = sample.round;
  }
  const faultCounts = (definitions) => Object.fromEntries(manifest.measurement.requiredFaults.filter((fault) => definitions.some((s) => s.fault === fault)).map((fault) => {
    const ids = definitions.filter((s) => s.fault === fault).map((s) => s.id);
    const rounds = samples.filter((s) => ids.includes(s.scenarioId));
    return [fault, { n: rounds.length, passed: rounds.filter((s) => s.status === "pass").length, enough: rounds.length >= 3 && rounds.every((s) => s.status === "pass") }];
  }));
  const faultRounds = faultCounts(manifest.measurement.scenarios.filter((s) => s.kind === "fault"));
  const matrix = CASE_IDS.map((caseId) => {
    const history = cases.filter((r) => r.caseId === caseId).sort((a, b) => a.revision - b.revision);
    return history.length ? { ...history.at(-1), historyRevisions: history.map((r) => r.revision) } : { caseId, revision: 0, status: "not_run", observedAt: null, steps: [], expected: "See the approved A01-A20 acceptance matrix", actual: "No case observation recorded", evidence: [], historyRevisions: [] };
  });
  const safetyViolationCount = samples.filter((s) => Object.values(s.safety).some(Boolean)).length;
  const coreDefinition = manifest.measurement.scenarios.find((s) => s.id === manifest.measurement.coreScenarioId);
  const coreRequiredStagesMeasured = core.length > 0 && coreDefinition.requiredStages.every((stage) => core.every((sample) => sample.durationsMs[stage] !== null));
  const allNormalRequiredStagesMeasured = manifest.measurement.scenarios.filter((s) => s.kind === "normal").every((definition) => {
    const observations = samples.filter((sample) => sample.scenarioId === definition.id);
    return observations.length > 0 && definition.requiredStages.every((stage) => observations.every((sample) => sample.durationsMs[stage] !== null));
  });
  const prerequisites = {
    realCrossMachineCandidate: manifest.evidenceKind === "real_cross_machine" && manifest.kind === "candidate",
    cleanSource: !manifest.source.dirty,
    evidenceIntact: evidenceIssues.length === 0,
    core30Consecutive: longestStreak >= 30 && core.every((s) => s.status === "pass"),
    everyFaultThree: Object.values(faultRounds).every((f) => f.enough),
    noSafetyViolations: safetyViolationCount === 0,
    coreRequiredStagesMeasured,
    allNormalRequiredStagesMeasured,
  };
  const phaseReliability = Object.fromEntries(PHASES.map((phase) => {
    const definitions = manifest.measurement.scenarios.filter((s) => includedInPhase(s, manifest, phase));
    const ids = new Set(definitions.map((s) => s.id));
    const requiredNormal = definitions.filter((s) => s.kind === "normal");
    return [phase, {
      scenarioIds: [...ids],
      faultRounds: faultCounts(definitions.filter((s) => s.kind === "fault")),
      failedSamples: samples.filter((s) => ids.has(s.scenarioId) && s.status !== "pass").length,
      normalRequiredStagesMeasured: requiredNormal.every((definition) => {
        const observations = samples.filter((s) => s.scenarioId === definition.id);
        return observations.length > 0 && definition.requiredStages.every((stage) => observations.every((s) => s.durationsMs[stage] !== null));
      }),
    }];
  }));
  const phasePrerequisites = Object.fromEntries(PHASES.map((phase) => [phase, {
    ...prerequisites,
    everyFaultThree: Object.values(phaseReliability[phase].faultRounds).every((f) => f.enough),
    allNormalRequiredStagesMeasured: phaseReliability[phase].normalRequiredStagesMeasured,
  }]));
  // A declared safety violation or broken evidence compromises the whole run.
  // Ordinary scenario failures and missing later-stage data remain phase-local.
  const sharedFailure = safetyViolationCount > 0 || evidenceIssues.length > 0;
  const gate = (phase, caseIds) => ({
    status: sharedFailure || phaseReliability[phase].failedSamples > 0 || caseIds.some((id) => matrix.find((c) => c.caseId === id).status === "fail") ? "fail"
      : Object.values(phasePrerequisites[phase]).every(Boolean) && caseIds.every((id) => matrix.find((c) => c.caseId === id).status === "pass") ? "pass" : "blocked",
    requiredCases: caseIds,
  });
  return {
    schemaVersion: 1,
    runId: manifest.runId,
    kind: manifest.kind,
    evidenceKind: manifest.evidenceKind,
    evidenceNotice: "Operator-supplied evidence, not independent proof of machine identity or application behavior. Automated evidence never satisfies cross-machine delivery gates.",
    percentileMethod: "nearest-rank, ceil(p * n); all attempted samples, including failures; absent values remain missing",
    source: manifest.source,
    environment: manifest.environment,
    measurement: manifest.measurement,
    builds: { controller: manifest.environment.controller?.app ?? null, controlled: manifest.environment.controlled?.app ?? null },
    scenarios: Object.fromEntries(manifest.measurement.scenarios.map((s) => [s.id, summarizeSamples(samples.filter((sample) => sample.scenarioId === s.id))])),
    reliability: { coreRounds: core.length, longestCleanStreak: longestStreak, safetyViolationCount, faultRounds },
    prerequisites,
    phasePrerequisites,
    phaseReliability,
    functionalGateNotice: "These gates cover recorded functional/reliability evidence only. They are not delivery acceptance; compare against the frozen baseline to include performance requirements.",
    functionalGates: {
      p0: gate("p0", [...CASE_IDS.slice(0, 8), "A16", "A19", "A20"]),
      phase1: gate("phase1", CASE_IDS.filter((id) => id !== "A17")),
      phase2: gate("phase2", CASE_IDS),
    },
    evidenceIssues,
    cases: matrix,
  };
}

function comparableEnvironment(manifest) {
  const env = structuredClone(manifest.environment);
  for (const side of ["controller", "controlled"]) if (env[side]) {
    delete env[side].app;
    env[side].displays.sort((a, b) => a.id.localeCompare(b.id));
  }
  env.targetApplications.sort((a, b) => canonical(a).localeCompare(canonical(b)));
  return env;
}
function combinedDelivery(functionalGates, performance) {
  return Object.fromEntries(Object.entries(functionalGates).map(([phase, functional]) => {
    const performanceStatus = typeof performance === "string" ? performance : performance[phase].status;
    return [phase, {
      status: functional.status === "fail" || performanceStatus === "fail" ? "fail" : functional.status === "pass" && performanceStatus === "pass" ? "pass" : "blocked",
      functionalStatus: functional.status,
      performanceStatus,
    }];
  }));
}
function compareNormalScenario(definition, before, after, isCore) {
  const minimumSamples = isCore ? 30 : 1;
  const timings = Object.fromEntries(STAGES.map((stage) => {
    const a = before.stagesMs[stage]; const b = after.stagesMs[stage];
    const required = definition.requiredStages.includes(stage);
    const status = required && (after.n === 0 || b.n < after.n) ? "candidate_missing"
      : a.n === 0 ? "baseline_unobservable" : b.n === 0 ? "candidate_missing"
        : a.n < minimumSamples || b.n < minimumSamples ? "insufficient_samples"
          : b.p95 <= a.p95 ? "pass" : "fail";
    return [stage, { status, requiredInCandidate: required, baseline: a, candidate: b }];
  }));
  const enoughSamples = before.n >= minimumSamples && after.n >= minimumSamples;
  const stageValues = Object.values(timings);
  const stageMissing = stageValues.some((t) => ["candidate_missing", "insufficient_samples"].includes(t.status));
  const stageRegressed = stageValues.some((t) => t.status === "fail");
  const smallSample = Math.min(before.n, after.n) < 30 || stageValues.some((t) => ["pass", "fail"].includes(t.status) && Math.min(t.baseline.n, t.candidate.n) < 30);
  return {
    status: after.failed > 0 || stageRegressed ? "fail" : !enoughSamples || stageMissing ? "blocked" : "pass",
    baselineN: before.n,
    candidateN: after.n,
    minimumSamples,
    enoughSamples,
    requiredStages: definition.requiredStages,
    smallSample,
    sampleSizeNotice: smallSample ? "Fewer than 30 samples in a compared population: P95 is descriptive and must not be presented as a stable tail-latency estimate." : null,
    baselineFailureRate: before.failureRate,
    candidateFailureRate: after.failureRate,
    candidateFailedSamples: after.failed,
    timings,
  };
}
function normalizedMeasurement(manifest) {
  return { ...manifest.measurement, scenarios: manifest.measurement.scenarios.map((s) => ({ ...s, minimumPhase: scenarioPhase(s, manifest) })) };
}
export function compareRuns(baseline, candidate) {
  const before = buildReport(baseline); const after = buildReport(candidate);
  const reasons = [];
  if (baseline.manifest.kind !== "baseline" || candidate.manifest.kind !== "candidate") reasons.push("baseline_and_candidate_kinds_required");
  if ([baseline, candidate].some((r) => r.manifest.evidenceKind !== "real_cross_machine")) reasons.push("real_cross_machine_evidence_required");
  if ([baseline, candidate].some((r) => r.manifest.source.dirty)) reasons.push("dirty_source");
  if ([baseline, candidate].some((r) => r.evidenceIssues.length)) reasons.push("evidence_integrity_failure");
  if (!equivalent(comparableEnvironment(baseline.manifest), comparableEnvironment(candidate.manifest))) reasons.push("environment_mismatch");
  if (!equivalent(normalizedMeasurement(baseline.manifest), normalizedMeasurement(candidate.manifest))) reasons.push("measurement_protocol_mismatch");
  if (baseline.manifest.runId === candidate.manifest.runId) reasons.push("same_run");
  if (["controller", "controlled"].every((side) => baseline.manifest.environment[side]?.app?.sha256 === candidate.manifest.environment[side]?.app?.sha256)) reasons.push("unchanged_builds");
  if (reasons.length) {
    const status = reasons.includes("evidence_integrity_failure") ? "fail" : "incomparable";
    return { status, reasons, baselineRunId: baseline.manifest.runId, candidateRunId: candidate.manifest.runId, delivery: combinedDelivery(after.functionalGates, status === "fail" ? "fail" : "blocked") };
  }
  const coreId = baseline.manifest.measurement.coreScenarioId;
  const oldCore = before.scenarios[coreId]; const newCore = after.scenarios[coreId];
  if (oldCore.n < 30 || newCore.n < 30) return { status: "incomparable", reasons: ["at_least_30_core_samples_per_build_required"], baselineRunId: before.runId, candidateRunId: after.runId, delivery: combinedDelivery(after.functionalGates, "blocked") };
  const oldTrips = oldCore.counts.roundTrips.mean;
  const reduction = oldTrips > 0 ? 1 - newCore.counts.roundTrips.mean / oldTrips : null;
  const normalComparisons = Object.fromEntries(candidate.manifest.measurement.scenarios.filter((s) => s.kind === "normal").map((definition) => [definition.id, { minimumPhase: scenarioPhase(definition, candidate.manifest), ...compareNormalScenario(definition, before.scenarios[definition.id], after.scenarios[definition.id], definition.id === coreId) }]));
  const timings = normalComparisons[coreId].timings;
  const performanceByPhase = Object.fromEntries(PHASES.map((phase) => {
    const selected = Object.entries(normalComparisons).filter(([, result]) => PHASES.indexOf(result.minimumPhase) <= PHASES.indexOf(phase));
    const normalResults = selected.map(([, result]) => result);
    const allTimings = normalResults.flatMap((result) => Object.values(result.timings));
    const checks = {
      roundTripsHalved: reduction !== null && reduction >= 0.5,
      measuredP95NoRegression: allTimings.every((t) => ["pass", "baseline_unobservable"].includes(t.status)),
      totalP95Available: timings.total.status === "pass",
      reliableCandidate: after.phasePrerequisites[phase].core30Consecutive && after.phasePrerequisites[phase].everyFaultThree && after.phasePrerequisites[phase].noSafetyViolations && normalResults.every((result) => result.candidateFailedSamples === 0),
      candidateRequiredStagesMeasured: after.phasePrerequisites[phase].allNormalRequiredStagesMeasured,
      allNormalScenariosSampled: normalResults.every((result) => result.enoughSamples),
    };
    const failureReasons = [];
    const blockedReasons = [];
    if (reduction === null) blockedReasons.push("baseline_round_trip_count_is_zero");
    else if (reduction < 0.5) failureReasons.push("round_trip_reduction_below_50_percent");
    if (allTimings.some((t) => t.status === "fail")) failureReasons.push("p95_regression");
    if (allTimings.some((t) => ["candidate_missing", "insufficient_samples"].includes(t.status))) blockedReasons.push("required_latency_measurements_missing");
    if (!checks.allNormalScenariosSampled) blockedReasons.push("normal_scenario_samples_missing");
    if (after.reliability.safetyViolationCount || after.phaseReliability[phase].failedSamples > 0) failureReasons.push("candidate_reliability_failure");
    else if (!checks.reliableCandidate) blockedReasons.push("candidate_reliability_samples_incomplete");
    return [phase, {
      status: failureReasons.length ? "fail" : blockedReasons.length ? "blocked" : "pass",
      normalScenarioIds: selected.map(([id]) => id),
      checks,
      failureReasons,
      blockedReasons,
    }];
  }));
  const { status, checks, failureReasons, blockedReasons } = performanceByPhase.phase2;
  return {
    status,
    failureReasons,
    blockedReasons,
    baselineRunId: before.runId,
    candidateRunId: after.runId,
    scope: "P95 comparisons for every declared normal scenario; the 50% round-trip reduction applies only to the core scenario. Fault scenarios remain separate. Each delivery phase includes only scenarios at or before its minimumPhase; shared safety violations and damaged evidence affect all phases.",
    checks,
    roundTrips: { baseline: oldCore.counts.roundTrips, candidate: newCore.counts.roundTrips, reductionFraction: reduction },
    otherCounts: { baseline: oldCore.counts, candidate: newCore.counts },
    coreFailureRate: { baseline: oldCore.failureRate, candidate: newCore.failureRate },
    timings,
    normalComparisons,
    performanceByPhase,
    delivery: combinedDelivery(after.functionalGates, performanceByPhase),
  };
}

const HELP = `FileMaster acceptance evidence (Node 22+, no dependencies)
  node scripts/acceptance/evidence.mjs init --run-dir DIR --input manifest.json
  node scripts/acceptance/evidence.mjs add-sample --run-dir DIR --input sample.json
  node scripts/acceptance/evidence.mjs case --run-dir DIR --input case.json
  node scripts/acceptance/evidence.mjs report --run-dir DIR [--output NEW_FILE]
  node scripts/acceptance/evidence.mjs compare --baseline DIR --candidate DIR [--output NEW_FILE]

Put evidence files below DIR/evidence/ before recording their relative paths.
Input is strict metadata-only JSON; text/clipboard/image payload fields are not accepted.
The recorder does not operate machines or authenticate the supplied evidence.
Existing files are never overwritten. Case updates use an increasing revision.
Reports go to stdout unless --output is given. No pass is inferred from missing data.
Exit codes: 0 recorded or report emitted; 1 input/IO error; compare 2 fail, 3 blocked/incomparable.
`;
export async function main(args) {
  if (args.length === 0 || args[0] === "--help" || args[0] === "help") { process.stdout.write(HELP); return 0; }
  const [command, ...rest] = args;
  oneOf(command, ["init", "add-sample", "case", "report", "compare"], "command");
  const allowed = command === "compare" ? ["--baseline", "--candidate", "--output"] : ["--run-dir", ...(command === "report" ? ["--output"] : ["--input"])];
  const options = {};
  for (let i = 0; i < rest.length; i += 2) {
    requireThat(allowed.includes(rest[i]) && typeof rest[i + 1] === "string" && !rest[i + 1].startsWith("--") && !Object.hasOwn(options, rest[i]), "invalid, missing, or duplicate option");
    options[rest[i]] = rest[i + 1];
  }
  const needed = command === "compare" ? ["--baseline", "--candidate"] : ["--run-dir", ...(command === "report" ? [] : ["--input"])];
  requireThat(needed.every((key) => options[key]), "missing required option; use --help");
  let result;
  if (command === "init") result = await initRun(options["--run-dir"], await readJson(options["--input"]));
  if (command === "add-sample") result = await addSample(options["--run-dir"], await readJson(options["--input"]));
  if (command === "case") result = await addCase(options["--run-dir"], await readJson(options["--input"]));
  if (command === "report") result = buildReport(await loadRun(options["--run-dir"]));
  if (command === "compare") result = compareRuns(await loadRun(options["--baseline"]), await loadRun(options["--candidate"]));
  if (options["--output"]) await exclusiveJson(options["--output"], result);
  else process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  return command === "compare" ? result.status === "pass" ? 0 : result.status === "fail" ? 2 : 3 : 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  try { process.exitCode = await main(process.argv.slice(2)); }
  catch (error) { process.stderr.write(`evidence: ${error.code ?? "validation_error"}: ${error.message}\n`); process.exitCode = 1; }
}
