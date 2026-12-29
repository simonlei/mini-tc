// 变异测试：确认 scripts/asr-progress-check.mjs 的断言有分辨力。
// 直接 `node scripts/asr-progress-mutation.mjs` 跑。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SUITE = path.join(ROOT, "scripts", "asr-progress-check.mjs");
const VUE = path.join(ROOT, "src", "components", "VideoPreview.vue");
const REAL = path.join(ROOT, "src-tauri", "src", "asr", "real.rs");
const REC = path.join(ROOT, "src-tauri", "src", "asr", "recognize.rs");
const CMDS = path.join(ROOT, "src-tauri", "src", "asr", "commands.rs");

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
    console.log(`  SURVIVED ${label}  —— 需人工判别：等价变异 or 测试盲区`);
  }
}

mutate(
  "formatAsrPercent 退回整数取整（长视频又是 0%）",
  path.join(ROOT, "src", "asrProgress.js"),
  "  return `${p < 10 ? p.toFixed(1) : p.toFixed(0)}%`;",
  "  return `${p.toFixed(0)}%`;"
);

mutate(
  "后端不再报 extract 阶段",
  REAL,
  '    progress(0.0, 0.0, "extract");',
  "    // progress(0.0, 0.0, \"extract\");"
);

mutate(
  "后端不再报 model 阶段",
  REAL,
  '    progress(0.0, duration, "model");',
  "    // progress(0.0, duration, \"model\");"
);

mutate(
  "VAD 喂入循环不再持续上报",
  REC,
  "        if i % report_every_chunks == 0 {",
  "        if false {"
);

mutate(
  "processed 不再单调取 max（进度条倒退）",
  REC,
  "        *processed = (*processed).max(start + duration);",
  "        *processed = start + duration;"
);

mutate(
  "事件 payload 不再带 stage",
  CMDS,
  "                stage: stage.to_string(),",
  '                stage: String::new(),'
);

mutate(
  "前端进度事件不再同步 stage",
  VUE,
  '      asrStage.value = String(evt.payload?.stage || "");',
  "      // asrStage.value = String(evt.payload?.stage || \"\");"
);

mutate(
  "前端退回旧模板（整数百分比）",
  VUE,
  '{{ asrStageLabel }}<span v-if="asrPercent">{{ asrPercent }}</span>',
  '正在识别字幕…{{ asrProgress.toFixed(0) }}%'
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
