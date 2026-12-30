// 变异测试：确认 scripts/asr-completion-check.mjs 的断言真的有分辨力。
// 直接 `node scripts/asr-completion-mutation.mjs` 跑。
//
// 硬约束（沿用 METHODOLOGY）：
//   - 每次注入后 assert 锚点恰好 1 处，否则「0 FAIL」是被误读成「断言瞎」；
//   - 变异 0 FAIL 先判等价变异还是测试盲区，如实记录，不硬凑断言。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const API = path.join(ROOT, "src", "asrApi.js");
const VUE = path.join(ROOT, "src", "components", "VideoPreview.vue");
const SUITE = path.join(ROOT, "scripts", "asr-completion-check.mjs");

let failed = 0;
let caught = 0;
let equivalent = 0;

function mutate(label, file, from, to) {
  const orig = fs.readFileSync(file, "utf8");
  const eol = orig.includes("\r\n") ? "\r\n" : "\n";
  const fromE = from.replace(/\n/g, eol);
  const toE = to.replace(/\n/g, eol);
  const count = orig.split(fromE).length - 1;
  if (count !== 1) {
    console.log(`  ANCHOR-MISS ${label} —— 锚点出现 ${count} 次（要求恰好 1，eol=${JSON.stringify(eol)}）`);
    failed++;
    return;
  }
  console.log(`  anchor found: 1  (${label})`);
  fs.writeFileSync(file, orig.replace(fromE, toE), "utf8");
  let out = "";
  let code = 0;
  try {
    execFileSync(process.execPath, [SUITE], { cwd: ROOT, encoding: "utf8" });
  } catch (e) {
    code = e.status ?? 1;
    out = `${e.stdout || ""}${e.stderr || ""}`;
  } finally {
    fs.writeFileSync(file, orig, "utf8");
  }
  const m = out.match(/(\d+) passed \/ (\d+) failed/);
  const failedCount = m ? +m[2] : -1;
  if (code !== 0 && failedCount > 0) {
    caught++;
    console.log(`  CAUGHT  ${label}  (${failedCount} 例失败)`);
  } else {
    equivalent++;
    console.log(`  SURVIVED ${label} —— 需人工判别：等价变异 or 测试盲区`);
  }
}

console.log("== 变异：src/asrApi.js（完成事件接线）==");

mutate(
  "不再订阅 recognition-done（退回旧的「启动即返回」）",
  API,
  '  const unlisten = await listen("asr://recognition-done", (evt) => {',
  '  const unlisten = await listen("asr://recognition-never", (evt) => {'
);

mutate(
  "不 await 完成 promise，直接返回 invoke 结果",
  API,
  "    return await done;",
  "    return undefined;"
);

mutate(
  "取消时当成错误 reject",
  API,
  "    if (p.cancelled) resolveDone(null);",
  "    if (p.cancelled) rejectDone(new Error('cancelled'));"
);

mutate(
  "失败时 resolve 而非 reject（静默）",
  API,
  '    else rejectDone(new Error(p.error || "字幕识别失败"));',
  "    else resolveDone(null);"
);

console.log("== 变异：src/components/VideoPreview.vue（失败清进度）==");

mutate(
  "catch 分支不清 asrProgress（失败后 asrBusy 卡死）",
  VUE,
  "    asrProgress.value = -1;\n    asrStage.value = \"\";\n    // Only surface the error if the user is still looking at this video",
  "    asrStage.value = \"\";\n    // Only surface the error if the user is still looking at this video"
);

console.log("== 变异：src/components/VideoPreview.vue（重新探测的 token 归属）==");

mutate(
  "重新探测字幕时误用 asrToken（本次 bug：字幕生成后不自动加载）",
  VUE,
  "  await detectSubtitles(subtitleToken, filePath, base);",
  "  await detectSubtitles(asrToken, filePath, base);"
);

mutate(
  "调用 startAsr 时不传 subtitle token（退回单 token）",
  VUE,
  "    await startAsr(asrToken, token, filePath, base);",
  "    await startAsr(asrToken, asrToken, filePath, base);"
);

mutate(
  "识别归属判断误用 subtitleToken（换片时结果串台）",
  VUE,
  "  if (!asrGate.lands(asrToken)) return;",
  "  if (!asrGate.lands(subtitleToken)) return;"
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
