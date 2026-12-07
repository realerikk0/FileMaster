#!/usr/bin/env node
// Prepare an explicitly blocked acceptance dossier. No remote commands,
// screenshots, clipboard access, or application behavior are simulated.
import { execFileSync } from "node:child_process";
import { writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { addCase, buildReport, initRun, loadRun, REQUIRED_FAULTS } from "./evidence.mjs";

export const CASE_DEFINITIONS = [
  ["A01", "切换剪贴板、主窗口、远控窗口和远端应用后输入", "目的端和实际目标可读取；焦点不明拒绝，无文本误投"],
  ["A02", "发送四类快捷键，途中取消/断线，再测试被控进程崩溃恢复", "有序释放；故障期限可测；崩溃unknown且恢复检查前拒绝输入"],
  ["A03", "一次发送并粘贴复杂Unicode、多行和空行到空白记事本", "无需手动补点或再次粘贴，实际内容按声明规则读回一致"],
  ["A04", "测试空文本、末尾换行、64KiB边界、超限、非文本和权限不足", "分别返回事实，不显示旧成功，不额外追加Enter"],
  ["A05", "A/B文本间注入迟到A回执，并在粘贴前由人工改剪贴板", "旧回执隔离；版本改变返回clipboard_changed，不粘贴错误文本"],
  ["A06", "依次执行失败→成功、成功→失败和快速读取", "当前卡仅对应当前请求，历史错误有编号与时间"],
  ["A07", "同requestId同参/异参、丢回执、注入与持久化之间崩溃", "同参复用、异参冲突；不确定结果unknown且不自动重放"],
  ["A08", "连续请求、超时后查询、有界等待事件及迟到事件", "阶段清楚可查、无忙轮询、无状态倒退、所有等待有上限"],
  ["A09", "1080p及更高分辨率、100/150/200%缩放和本机窗口变化", "九点目标实际命中，记录截图到物理像素变换，不支持组合不记通过"],
  ["A10", "多屏混合DPI、负原点、裁剪、分辨率及布局变化", "选择正确显示器，拒绝失效frame/layout，映射可复算"],
  ["A11", "窗口移动后旧坐标、左右中键/双击、拖动、两轴滚动和非法字段", "过期前置条件拒绝，单位方向正确，完整释放，非法请求不注入"],
  ["A12", "传输中文空格路径、72MiB、1025MiB和包含空文件/目录的批次", "接收端最终路径、大小和重读SHA256可查；未验证不显示完成"],
  ["A13", "冲突三策略、并发修改、重连和重复resume、源/断点篡改、取消和损坏", "不静默覆盖、不重复成品，身份/清单/检查点不符停止，逐文件失败可查"],
  ["A14", "原生选文件/取消、窗口往返，读取按钮、进度和错误", "实际焦点可解释，原生可访问名称和稳定标识可验证"],
  ["A15", "真实MCP客户端初始化、列工具并调用全部第一阶段工具", "schema可校验、指定会话实际执行、图片可读、结构化结果可解析"],
  ["A16", "断开/重连、会话/租约过期和人工接管", "旧代次/租约拒绝，接管后无后续排队注入，已执行步骤可区分"],
  ["A17", "用UIA读/写记事本和WPF，测试旧节点/歧义/密码/不支持/安全桌面", "真实语义正确；过期歧义拒绝；密码不读；不支持可降级，权限不绕过"],
  ["A18", "未授权会话、源/目标越界、穿越、重解析点与权限不足", "无越界副作用，错误可定位，默认日志不含敏感文本"],
  ["A19", "两个客户端及人与AI并发请求控制", "短租约内无交错，busy和接管明确，无跨窗口混合或静默抢占"],
  ["A20", "关闭MCP后回归原人工远控、剪贴板、单文件及目录传输", "原功能可用，真实分发包接入和独立会话使用可重现"],
];

export function measurementProtocol() {
  const normal = {
    id: "paste_readback", kind: "normal", fault: null, minimumPhase: "p0",
    startBoundary: "目标空白测试编辑器准备就绪，测试文本已在本机可用",
    endBoundary: "目标实际内容读回核对完成，或明确失败/不确定结果",
    steps: ["确认指定会话和准备好的目标", "发送同一测试文本", "粘贴到目标", "读回并逐字核对，记录所有工具调用及人工补救"],
    payloadId: "filemaster-public-test-data-v1-complex-lf",
    requiredStages: ["total", "ack", "osInjection", "visibleChange"],
  };
  return {
    protocolId: "filemaster-remote-v1",
    coreScenarioId: normal.id,
    roundTripDefinition: "同一任务起止点，每次实际工具请求及其返回计一次；额外截图、查询、重试、重新定位和人工补救均不隐藏；批量包装不改变原始计数口径",
    clock: "single_observer_monotonic",
    requiredFaults: [...REQUIRED_FAULTS],
    scenarios: [normal, ...[72, 1025].map(size => ({
      id: `transfer_${size}m`, kind: "normal", fault: null, minimumPhase: "phase1",
      startBoundary: "公开测试文件已生成且源哈希可用，指定会话和独立目标目录已准备",
      endBoundary: "接收端最终文件关闭、重新读取校验并取得真实路径，或明确失败/不确定结果",
      steps: ["验证源文件与目标范围", "通过FileMaster发送指定文件", "查询阶段进度", "在接收端重新读取最终文件并对照SHA256及路径"],
      payloadId: `filemaster-public-test-data-v1-${size}m`,
      requiredStages: ["total", "filePersist", "fileVerify"],
    })), ...REQUIRED_FAULTS.map(fault => ({
      ...normal, id: `fault_${fault}`, kind: "fault", fault,
      requiredStages: ["total"],
      steps: [...normal.steps, `仅在隔离测试环境注入已声明故障 ${fault}；记录发生点、实际状态与恢复，不能把动作unknown当已执行成功`],
    }))],
  };
}

export async function prepare(dir, { repository = resolve(dirname(fileURLToPath(import.meta.url)), "../.."), reason = "独立测试机执行入口、两端构建及真实基线尚未核实；未执行本项跨机验收" } = {}) {
  const root = resolve(dir);
  const source = {
    commit: execFileSync("git", ["-C", repository, "rev-parse", "HEAD"], { encoding: "utf8" }).trim(),
    dirty: execFileSync("git", ["-C", repository, "status", "--porcelain"], { encoding: "utf8" }).trim().length > 0,
  };
  const createdAt = new Date().toISOString();
  const manifest = {
    schemaVersion: 1,
    runId: `preparation-${createdAt.replaceAll(/[^0-9]/g, "")}`,
    kind: "preparation",
    evidenceKind: "automated_test",
    createdAt,
    source,
    environment: { controller: null, controlled: null, network: { profile: "not_measured", transport: "not_measured" }, targetApplications: [] },
    measurement: measurementProtocol(),
  };
  await initRun(root, manifest);
  for (const [caseId, step, expected] of CASE_DEFINITIONS) {
    await addCase(root, { caseId, revision: 1, status: "blocked", observedAt: createdAt, steps: [step], expected, actual: reason, evidence: [] });
  }
  const report = buildReport(await loadRun(root));
  await writeFile(resolve(root, "preparation-report.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx", mode: 0o600 });
  return { directory: root, runId: manifest.runId, source, cases: CASE_DEFINITIONS.length, status: "blocked", samples: 0 };
}

async function main(args) {
  if (args.includes("--help")) {
    console.log("node scripts/acceptance/prepare.mjs --out NEW_DIRECTORY [--repository PATH] [--reason TEXT]\nCreates a preparation run with A01-A20 blocked, no samples and no acceptance claims. Does not operate any device.");
    return;
  }
  const options = {};
  for (let i = 0; i < args.length; i += 2) {
    const key = args[i];
    if (!["--out", "--repository", "--reason"].includes(key) || options[key] !== undefined || !args[i + 1] || args[i + 1].startsWith("--")) throw new Error("Invalid, missing or duplicate option; use --help");
    options[key] = args[i + 1];
  }
  if (!options["--out"]) throw new Error("--out is required");
  console.log(JSON.stringify(await prepare(options["--out"], { ...(options["--repository"] ? { repository: options["--repository"] } : {}), ...(options["--reason"] ? { reason: options["--reason"] } : {}) })));
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch(error => { console.error(error.message); process.exitCode = 1; });
}
