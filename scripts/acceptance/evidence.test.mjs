// All records below are synthetic unit-test data confined to temporary folders.
// None are cross-machine acceptance results.
import test from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import {
  addCase, addSample, buildReport, CASE_IDS, compareRuns, initRun,
  loadRun, REQUIRED_FAULTS, statistics, validateCase, validateManifest, validateSample,
} from "./evidence.mjs";

const START = "2026-10-29T00:00:00.000Z";
function manifest(kind = "candidate", evidenceKind = "real_cross_machine") {
  const app = { version: kind === "baseline" ? "0.5.0" : "test-only", sha256: (kind === "baseline" ? "a" : "b").repeat(64), sourceCommit: "c".repeat(40), artifact: "TEST_ONLY_BINARY" };
  const peer = (deviceId, platform) => ({ deviceId, machineKind: "physical", os: platform, osVersion: "TEST_ONLY_VERSION", architecture: "test", displays: [{ id: "primary", width: 1920, height: 1080, x: 0, y: 0, scalePercent: 100 }], viewerSize: { width: 1200, height: 800 }, app: structuredClone(app) });
  const scenario = (id, fault = null) => ({ id, kind: fault ? "fault" : "normal", fault, startBoundary: "TEST_ONLY ready window", endBoundary: "TEST_ONLY content verified or explicit failure", steps: ["send", "verify"], payloadId: "public-test-text-v1", requiredStages: fault ? ["total"] : ["total", "ack", "osInjection", "visibleChange"] });
  return {
    schemaVersion: 1,
    runId: `TEST_ONLY_${kind}`,
    kind,
    evidenceKind,
    createdAt: START,
    source: { commit: "d".repeat(40), dirty: false },
    environment: { controller: peer("TEST_ONLY_MAC", "macOS"), controlled: peer("TEST_ONLY_WINDOWS", "Windows 11"), network: { profile: "TEST_ONLY_LAN", transport: "TEST_ONLY_ETHERNET" }, targetApplications: [{ name: "TEST_ONLY_Notepad", version: "fixture" }] },
    measurement: { protocolId: "paste-v1", coreScenarioId: "paste", roundTripDefinition: "One tool invocation plus its response", clock: "single_observer_monotonic", requiredFaults: [...REQUIRED_FAULTS], scenarios: [scenario("paste"), ...REQUIRED_FAULTS.map((fault) => scenario(fault, fault))] },
  };
}
function sample(round = 1, scenarioId = "paste", roundTrips = 4, total = 1000) {
  return {
    sampleId: `${scenarioId}-${round}`,
    scenarioId,
    round,
    startedAt: "2026-10-29T00:01:00.000Z",
    finishedAt: "2026-10-29T00:01:01.000Z",
    status: "pass",
    durationsMs: { total, ack: 10, osInjection: 20, visibleChange: 30, filePersist: null, fileVerify: null },
    unavailableStages: { filePersist: "not applicable to text", fileVerify: "not applicable to text" },
    counts: { roundTrips, relocalizations: 0, manualRecoveries: 0 },
    safety: { wrongDestination: false, textCorruption: false, duplicateSideEffect: false, unmarkedUncertainty: false },
    evidence: ["evidence/observation.json"],
    reason: null,
  };
}
function caseRecord(caseId = "A01", status = "pass", revision = 1) {
  return { caseId, revision, status, observedAt: "2026-10-29T00:01:00.000Z", steps: ["TEST_ONLY step"], expected: "TEST_ONLY expected", actual: "TEST_ONLY observed", evidence: status === "blocked" ? [] : ["evidence/observation.json"] };
}
function completeRun(kind = "candidate") {
  const fixture = { manifest: manifest(kind), samples: [], cases: CASE_IDS.map((id) => caseRecord(id)), evidenceIssues: [] };
  for (let i = 1; i <= 30; i += 1) fixture.samples.push(sample(i, "paste", kind === "baseline" ? 8 : 4));
  for (const fault of REQUIRED_FAULTS) for (let i = 1; i <= 3; i += 1) fixture.samples.push(sample(i, fault, 200, 60_000));
  return fixture;
}
function addTransferScenario(run, { observed = true, verifyMs = 100, copies = 1 } = {}) {
  run.manifest.measurement.scenarios.push({ id: "transfer-72m", kind: "normal", fault: null, startBoundary: "TEST_ONLY source prepared", endBoundary: "TEST_ONLY receiver file read back and hashed", steps: ["transfer", "verify receiver receipt"], payloadId: "public-72m-v1", requiredStages: ["total", "filePersist", "fileVerify"] });
  if (observed) for (let round = 1; round <= copies; round += 1) {
    const value = sample(round, "transfer-72m", 500);
    value.durationsMs.filePersist = 600;
    value.durationsMs.fileVerify = verifyMs;
    value.unavailableStages = {};
    run.samples.push(value);
  }
  return run;
}
async function temporary(t, kind = "candidate", evidenceKind = "real_cross_machine") {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "filemaster-evidence-test-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const dir = path.join(root, "run");
  await initRun(dir, manifest(kind, evidenceKind));
  await fs.writeFile(path.join(dir, "evidence/observation.json"), '{"syntheticUnitTest":true}\n');
  return { root, dir };
}

test("nearest-rank percentiles preserve missing data instead of treating it as zero", () => {
  assert.deepEqual(statistics([], 4), { n: 0, missing: 4, p50: null, p95: null, max: null, mean: null });
  assert.deepEqual(statistics([50, 10, 40, 20, 30], 7), { n: 5, missing: 2, p50: 30, p95: 50, max: 50, mean: 30 });
  assert.equal(statistics(Array.from({ length: 30 }, (_, i) => i + 1)).p95, 29);
});

test("manifest requires exact schema, build identities and explicit physical Mac/Windows evidence", () => {
  assert.doesNotThrow(() => validateManifest(manifest()));
  for (const mutate of [
    (v) => { v.clipboardText = "not allowed"; },
    (v) => { v.source.commit = "short"; },
    (v) => { v.source.commit = ["a".repeat(40)]; },
    (v) => { v.environment.controlled = null; },
    (v) => { v.environment.controller.app = null; },
    (v) => { v.environment.controlled.machineKind = "virtual"; },
    (v) => { v.environment.controlled.deviceId = v.environment.controller.deviceId; },
    (v) => { v.environment.controlled.os = "Windows 10"; },
    (v) => { v.environment.controller.app.sha256 = "not-a-hash"; },
    (v) => { v.measurement.requiredFaults.pop(); },
    (v) => { v.measurement.scenarios.pop(); },
    (v) => { v.measurement.clock = "subtract_remote_and_local_wall_clocks"; },
    (v) => { v.measurement.scenarios[0].minimumPhase = "phase1"; },
    (v) => { v.measurement.scenarios[1].minimumPhase = "phase3"; },
  ]) {
    const v = manifest(); mutate(v); assert.throws(() => validateManifest(v));
  }
});

test("preparation can explicitly have no machines and cannot become acceptance evidence", () => {
  const v = manifest("preparation", "automated_test");
  v.environment.controller = null; v.environment.controlled = null; v.environment.targetApplications = [];
  validateManifest(v);
  const report = buildReport({ manifest: v, samples: [], cases: [], evidenceIssues: [] });
  assert.equal(report.functionalGates.phase2.status, "blocked");
  assert.equal(report.scenarios.paste.failureRate, null);
  assert.equal(report.cases.length, 20);
  assert(report.cases.every((record) => record.status === "not_run"));
});

test("samples reject omissions, nonfinite numbers, unsafe results, secrets and bad time ranges", () => {
  for (const mutate of [
    (v) => { delete v.durationsMs.ack; },
    (v) => { v.durationsMs.ack = null; },
    (v) => { v.durationsMs.total = null; v.unavailableStages.total = "unknown"; },
    (v) => { v.durationsMs.ack = Infinity; },
    (v) => { v.durationsMs.ack = -1; },
    (v) => { v.durationsMs.ack = v.durationsMs.total + 1; },
    (v) => { v.counts.roundTrips = 1.5; },
    (v) => { v.counts.manualRecoveries = 1; },
    (v) => { v.safety.wrongDestination = true; },
    (v) => { v.clipboard = "not allowed"; },
    (v) => { v.status = "unknown"; },
    (v) => { v.finishedAt = "2026-10-28T00:00:00.000Z"; },
    (v) => { v.evidence = []; },
    (v) => { v.evidence = ["evidence/../secret.json"]; },
    (v) => { v.evidence = ["/etc/passwd"]; },
  ]) {
    const v = sample(); mutate(v); assert.throws(() => validateSample(v, manifest()));
  }
  const missing = sample(); missing.durationsMs.ack = null; missing.unavailableStages.ack = "old build has no event";
  validateSample(missing, manifest());
});

test("unknown samples remain failures with explicit reason, never successful injection", () => {
  const v = sample(); v.status = "unknown"; v.reason = "receipt lost after injection";
  validateSample(v, manifest());
  const report = buildReport({ manifest: manifest(), samples: [v], cases: [], evidenceIssues: [] });
  assert.equal(report.scenarios.paste.failureRate, 1);
  assert.equal(report.scenarios.paste.unknown, 1);
  assert.equal(report.prerequisites.core30Consecutive, false);
});

test("initialization never overwrites an existing run", async (t) => {
  const { dir } = await temporary(t);
  await assert.rejects(initRun(dir, manifest()), { code: "EEXIST" });
  assert.equal((await loadRun(dir)).manifest.runId, "TEST_ONLY_candidate");
});

test("sample IDs are idempotent and scenario rounds cannot be counted twice", async (t) => {
  const { dir } = await temporary(t);
  assert.equal((await addSample(dir, sample())).reused, false);
  assert.equal((await addSample(dir, sample())).reused, true);
  const changed = sample(); changed.counts.roundTrips += 1;
  await assert.rejects(addSample(dir, changed), /request_conflict/);
  const sameRound = sample(); sameRound.sampleId = "different-id";
  await assert.rejects(addSample(dir, sameRound), /scenario round/);
  assert.equal((await loadRun(dir)).samples.length, 1);
});

test("records require existing evidence and reject symbolic links, including linked ancestors", async (t) => {
  const { dir, root } = await temporary(t);
  const missing = sample(); missing.evidence = ["evidence/missing.json"];
  await assert.rejects(addSample(dir, missing), { code: "ENOENT" });
  await fs.writeFile(path.join(root, "outside.json"), "outside");
  await fs.symlink(path.join(root, "outside.json"), path.join(dir, "evidence/link.json"));
  const linked = sample(); linked.evidence = ["evidence/link.json"];
  await assert.rejects(addSample(dir, linked), /without links/);
  await fs.symlink(root, path.join(dir, "evidence/outside"));
  linked.evidence = ["evidence/outside/outside.json"];
  await assert.rejects(addSample(dir, linked), /without links/);
});

test("evidence changes are detected on report and on identical-ID retries", async (t) => {
  const { dir } = await temporary(t);
  await addSample(dir, sample());
  await fs.writeFile(path.join(dir, "evidence/observation.json"), "tampered");
  await assert.rejects(addSample(dir, sample()), /different content or evidence/);
  const report = buildReport(await loadRun(dir));
  assert.equal(report.prerequisites.evidenceIntact, false);
  assert.equal(report.evidenceIssues[0].reason, "hash_or_size_mismatch");
  assert.equal(report.functionalGates.p0.status, "fail");
});

test("case history is append-only, idempotent and monotonically observed", async (t) => {
  const { dir } = await temporary(t);
  const first = caseRecord("A01", "blocked");
  assert.equal((await addCase(dir, first)).reused, false);
  assert.equal((await addCase(dir, first)).reused, true);
  const conflict = { ...first, actual: "different result" };
  await assert.rejects(addCase(dir, conflict), /request_conflict/);
  await assert.rejects(addCase(dir, caseRecord("A01", "pass", 3)), /advance by one/);
  const reversed = caseRecord("A01", "pass", 2); reversed.observedAt = "2026-10-29T00:00:59.000Z";
  await assert.rejects(addCase(dir, reversed), /backwards/);
  await addCase(dir, caseRecord("A01", "pass", 2));
  const report = buildReport(await loadRun(dir));
  assert.equal(report.cases[0].status, "pass");
  assert.deepEqual(report.cases[0].historyRevisions, [1, 2]);
});

test("automated tests and dirty sources cannot assert a cross-machine A-case pass", () => {
  assert.throws(() => validateCase(caseRecord(), manifest("candidate", "automated_test")), /real cross-machine/);
  const dirty = manifest(); dirty.source.dirty = true;
  assert.throws(() => validateCase(caseRecord(), dirty), /clean source/);
  assert.doesNotThrow(() => validateCase(caseRecord(), manifest("baseline")));
});

test("delivery gates require explicit cases, 30 clean consecutive rounds and three of every fault", () => {
  const run = completeRun();
  assert.equal(buildReport(run).functionalGates.phase2.status, "pass");
  const noCase = structuredClone(run); noCase.cases = noCase.cases.filter((r) => r.caseId !== "A17");
  assert.equal(buildReport(noCase).functionalGates.phase1.status, "pass");
  assert.equal(buildReport(noCase).functionalGates.phase2.status, "blocked");
  const gap = structuredClone(run); gap.samples = gap.samples.filter((s) => s.scenarioId !== "paste" || s.round !== 15); gap.samples.push(sample(31));
  assert.equal(buildReport(gap).prerequisites.core30Consecutive, false);
  const faultGap = structuredClone(run); faultGap.samples = faultGap.samples.filter((s) => s.scenarioId !== "ack_loss" || s.round !== 3);
  assert.equal(buildReport(faultGap).prerequisites.everyFaultThree, false);
  assert.equal(buildReport(faultGap).functionalGates.p0.status, "blocked");
  const baseline = completeRun("baseline");
  assert.equal(buildReport(baseline).functionalGates.phase2.status, "blocked");
});

test("fault durations and round trips never enter the normal core comparison", () => {
  const baseline = completeRun("baseline"); const candidate = completeRun();
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "pass");
  assert.equal(compared.roundTrips.baseline.mean, 8);
  assert.equal(compared.roundTrips.candidate.mean, 4);
  assert.equal(compared.timings.total.baseline.p95, 1000);
  assert.equal(compared.timings.total.candidate.p95, 1000);
});

test("comparison enforces 50 percent reduction and nonregressing P95", () => {
  const baseline = completeRun("baseline");
  const roundTripFail = completeRun();
  roundTripFail.samples.filter((s) => s.scenarioId === "paste").forEach((s) => { s.counts.roundTrips = 5; });
  assert.equal(compareRuns(baseline, roundTripFail).checks.roundTripsHalved, false);
  const latencyFail = completeRun();
  latencyFail.samples.filter((s) => s.scenarioId === "paste").forEach((s) => { s.durationsMs.ack = 11; });
  assert.equal(compareRuns(baseline, latencyFail).status, "fail");
  assert.equal(compareRuns(baseline, latencyFail).timings.ack.status, "fail");
});

test("core success cannot hide a file verification P95 regression", () => {
  const baseline = addTransferScenario(completeRun("baseline"));
  const candidate = addTransferScenario(completeRun(), { verifyMs: 150 });
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.timings.total.status, "pass");
  assert.equal(compared.checks.roundTripsHalved, true);
  assert.equal(compared.normalComparisons["transfer-72m"].timings.fileVerify.status, "fail");
  assert.equal(compared.status, "fail");
  assert.equal(compared.delivery.phase1.status, "fail");
  assert.equal(compared.delivery.p0.status, "pass");
  assert.equal(compared.performanceByPhase.p0.status, "pass");
  assert.equal(compared.checks.measuredP95NoRegression, false);
});

test("P0 can pass with its complete input evidence while phase1 transfers remain unmeasured", () => {
  const baseline = addTransferScenario(completeRun("baseline"), { observed: false });
  const candidate = addTransferScenario(completeRun(), { observed: false });
  const p0Cases = [...CASE_IDS.slice(0, 8), "A16", "A19", "A20"];
  candidate.cases = candidate.cases.filter((record) => p0Cases.includes(record.caseId));
  const report = buildReport(candidate);
  assert.equal(report.functionalGates.p0.status, "pass");
  assert.equal(report.functionalGates.phase1.status, "blocked");
  assert.equal(report.phasePrerequisites.p0.allNormalRequiredStagesMeasured, true);
  assert.equal(report.phasePrerequisites.phase1.allNormalRequiredStagesMeasured, false);
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "blocked");
  assert.equal(compared.delivery.p0.status, "pass");
  assert.equal(compared.delivery.phase1.status, "blocked");
  assert.deepEqual(compared.performanceByPhase.p0.normalScenarioIds, ["paste"]);
  assert.equal(compared.normalComparisons["transfer-72m"].minimumPhase, "phase1");
});

test("phase2 scenarios and faults do not block completed earlier phases", () => {
  const baseline = completeRun("baseline"); const candidate = completeRun();
  for (const run of [baseline, candidate]) {
    addTransferScenario(run, { observed: false });
    run.manifest.measurement.scenarios.find((s) => s.id === "transfer-72m").minimumPhase = "phase2";
    run.manifest.measurement.requiredFaults.push("uia_timeout");
    run.manifest.measurement.scenarios.push({ id: "uia-timeout", kind: "fault", fault: "uia_timeout", startBoundary: "TEST_ONLY UIA request", endBoundary: "TEST_ONLY explicit timeout result", steps: ["request", "observe"], payloadId: "public-uia-fixture", requiredStages: ["total"], minimumPhase: "phase2" });
    validateManifest(run.manifest);
  }
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.delivery.p0.status, "pass");
  assert.equal(compared.delivery.phase1.status, "pass");
  assert.equal(compared.delivery.phase2.status, "blocked");
  const report = buildReport(candidate);
  assert.equal(report.phaseReliability.p0.faultRounds.uia_timeout, undefined);
  assert.equal(report.phaseReliability.phase2.faultRounds.uia_timeout.enough, false);
});

test("shared safety violations in a later-stage scenario fail every phase", () => {
  const baseline = addTransferScenario(completeRun("baseline"));
  const candidate = addTransferScenario(completeRun());
  const transfer = candidate.samples.find((s) => s.scenarioId === "transfer-72m");
  transfer.safety.wrongDestination = true;
  transfer.status = "fail";
  transfer.reason = "TEST_ONLY wrong device";
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.delivery.p0.status, "fail");
  assert.equal(compared.delivery.phase1.status, "fail");
  assert.equal(compared.performanceByPhase.p0.status, "fail");
});

test("explicit default phases compare identically with omitted minimumPhase", () => {
  const baseline = addTransferScenario(completeRun("baseline"));
  const candidate = addTransferScenario(completeRun());
  for (const scenario of candidate.manifest.measurement.scenarios) scenario.minimumPhase = scenario.id === "transfer-72m" ? "phase1" : "p0";
  validateManifest(candidate.manifest);
  assert.equal(compareRuns(baseline, candidate).status, "pass");
});

test("every declared normal scenario needs baseline and candidate samples", () => {
  for (const missing of ["baseline", "candidate", "both"]) {
    const baseline = addTransferScenario(completeRun("baseline"), { observed: !["baseline", "both"].includes(missing) });
    const candidate = addTransferScenario(completeRun(), { observed: !["candidate", "both"].includes(missing) });
    const compared = compareRuns(baseline, candidate);
    assert.equal(compared.status, "blocked");
    assert.equal(compared.delivery.phase1.status, "blocked");
    assert.equal(compared.normalComparisons["transfer-72m"].status, "blocked");
    assert.equal(compared.checks.allNormalScenariosSampled, false);
  }
});

test("noncore small samples are explicit and do not inherit the core round-trip reduction target", () => {
  const compared = compareRuns(addTransferScenario(completeRun("baseline")), addTransferScenario(completeRun()));
  assert.equal(compared.status, "pass");
  const transfer = compared.normalComparisons["transfer-72m"];
  assert.equal(transfer.minimumSamples, 1);
  assert.equal(transfer.baselineN, 1);
  assert.equal(transfer.candidateN, 1);
  assert.equal(transfer.smallSample, true);
  assert.match(transfer.sampleSizeNotice, /must not be presented as a stable/);
  assert.equal(compared.roundTrips.baseline.mean, 8);
  assert.equal(compared.roundTrips.candidate.mean, 4);
  assert.equal(compared.normalComparisons.disconnect, undefined);
});

test("candidate required stages must exist on every normal-scenario round", () => {
  const baseline = addTransferScenario(completeRun("baseline"), { copies: 2 });
  const candidate = addTransferScenario(completeRun(), { copies: 2 });
  const partial = candidate.samples.find((s) => s.scenarioId === "transfer-72m" && s.round === 2);
  partial.durationsMs.fileVerify = null;
  partial.unavailableStages.fileVerify = "readback timing unavailable";
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "blocked");
  assert.equal(compared.normalComparisons["transfer-72m"].timings.fileVerify.status, "candidate_missing");
  assert.equal(compared.normalComparisons["transfer-72m"].timings.fileVerify.candidate.n, 1);
  assert.equal(compared.checks.candidateRequiredStagesMeasured, false);
  assert.equal(buildReport(candidate).prerequisites.allNormalRequiredStagesMeasured, false);
  assert.equal(compared.delivery.phase1.status, "blocked");
});

test("unobservable baseline stages are explicit and missing candidate timings cannot pass", () => {
  const baseline = completeRun("baseline"); const candidate = completeRun();
  baseline.samples.filter((s) => s.scenarioId === "paste").forEach((s) => { s.durationsMs.ack = null; s.unavailableStages.ack = "old build has no ack timing"; });
  assert.equal(compareRuns(baseline, candidate).timings.ack.status, "baseline_unobservable");
  assert.equal(compareRuns(baseline, candidate).status, "pass");
  candidate.samples.filter((s) => s.scenarioId === "paste").forEach((s) => { s.durationsMs.osInjection = null; s.unavailableStages.osInjection = "missing"; });
  assert.equal(compareRuns(baseline, candidate).timings.osInjection.status, "candidate_missing");
  assert.equal(compareRuns(baseline, candidate).status, "blocked");
});

test("environment, protocol, evidence kind and sample counts must be comparable", () => {
  const baseline = completeRun("baseline");
  for (const mutate of [
    (v) => { v.manifest.environment.controlled.displays[0].scalePercent = 150; },
    (v) => { v.manifest.environment.targetApplications[0].version = "different"; },
    (v) => { v.manifest.environment.network.profile = "different"; },
    (v) => { v.manifest.measurement.roundTripDefinition = "two calls count as one"; },
    (v) => { v.manifest.evidenceKind = "automated_test"; },
    (v) => { v.samples = v.samples.filter((s) => s.scenarioId !== "paste" || s.round !== 30); },
  ]) {
    const candidate = completeRun(); mutate(candidate);
    assert.equal(compareRuns(baseline, candidate).status, "incomparable");
  }
});

test("missing candidate timings cannot hide behind an unobservable baseline", () => {
  const baseline = completeRun("baseline"); const candidate = completeRun();
  for (const run of [baseline, candidate]) for (const observation of run.samples.filter((s) => s.scenarioId === "paste")) {
    observation.durationsMs.ack = null;
    observation.unavailableStages.ack = "not observed";
  }
  const report = buildReport(candidate);
  assert.equal(report.prerequisites.coreRequiredStagesMeasured, false);
  assert.equal(report.functionalGates.phase2.status, "blocked");
  assert.equal(Object.hasOwn(report, "delivery"), false);
  const compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "blocked");
  assert.equal(compared.timings.ack.status, "candidate_missing");
  assert.equal(compared.delivery.phase2.status, "blocked");
});

test("functional gates do not claim delivery and comparison combines performance and cases", () => {
  const baseline = completeRun("baseline"); const candidate = completeRun();
  assert.equal(Object.hasOwn(buildReport(candidate), "delivery"), false);
  assert.equal(compareRuns(baseline, candidate).delivery.phase2.status, "pass");
  candidate.cases = candidate.cases.filter((record) => record.caseId !== "A17");
  let compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "pass");
  assert.equal(compared.delivery.phase1.status, "pass");
  assert.equal(compared.delivery.phase2.status, "blocked");
  candidate.cases.push(caseRecord("A17", "fail"));
  compared = compareRuns(baseline, candidate);
  assert.equal(compared.delivery.phase1.status, "pass");
  assert.equal(compared.delivery.phase2.status, "fail");
  candidate.samples.filter((s) => s.scenarioId === "paste").forEach((s) => { s.counts.roundTrips = 5; });
  compared = compareRuns(baseline, candidate);
  assert.equal(compared.status, "fail");
  assert.equal(compared.delivery.p0.status, "fail");
});

test("damaged baseline or candidate evidence is a failure, not merely absent evidence", () => {
  for (const target of ["baseline", "candidate"]) {
    const baseline = completeRun("baseline"); const candidate = completeRun();
    (target === "baseline" ? baseline : candidate).evidenceIssues.push({ path: "test", reason: "missing" });
    const compared = compareRuns(baseline, candidate);
    assert.equal(compared.status, "fail");
    assert.equal(compared.delivery.p0.status, "fail");
  }
});

test("core failures and manual repairs are not hidden by later successful rounds", () => {
  const candidate = completeRun(); const failed = sample(31);
  failed.status = "fail"; failed.reason = "needed manual recovery"; failed.counts.manualRecoveries = 1;
  candidate.samples.push(failed);
  const report = buildReport(candidate);
  assert.equal(report.reliability.longestCleanStreak, 30);
  assert.equal(report.prerequisites.core30Consecutive, false);
  assert.equal(report.scenarios.paste.failed, 1);
  assert.equal(compareRuns(completeRun("baseline"), candidate).status, "fail");
});

test("concurrent writers cannot duplicate rounds and stale locks are not silently removed", async (t) => {
  const { dir } = await temporary(t);
  await fs.writeFile(path.join(dir, ".write-lock"), "test-owner\n");
  await assert.rejects(addSample(dir, sample()), /stale .write-lock/);
  assert.equal(await fs.readFile(path.join(dir, ".write-lock"), "utf8"), "test-owner\n");
  await fs.unlink(path.join(dir, ".write-lock"));
  const results = await Promise.allSettled([addSample(dir, sample()), addSample(dir, sample())]);
  assert(results.some((result) => result.status === "fulfilled"));
  assert.equal((await loadRun(dir)).samples.length, 1);
});

test("CLI uses strict JSON files and refuses to overwrite reports", async (t) => {
  const { dir, root } = await temporary(t, "preparation", "automated_test");
  const cli = fileURLToPath(new URL("./evidence.mjs", import.meta.url));
  const reportFile = path.join(root, "report.json");
  let result = spawnSync(process.execPath, [cli, "report", "--run-dir", dir, "--output", reportFile], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(await fs.readFile(reportFile, "utf8"));
  assert.equal(report.functionalGates.phase1.status, "blocked");
  result = spawnSync(process.execPath, [cli, "report", "--run-dir", dir, "--output", reportFile], { encoding: "utf8" });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /EEXIST/);
  result = spawnSync(process.execPath, [cli, "report", "--run-dir", dir, "--input", "forbidden"], { encoding: "utf8" });
  assert.equal(result.status, 1);
});
