// 变异测试：确认 scripts/subtitle-autoselect-check.mjs 的断言有分辨力。
// 直接 `node scripts/subtitle-autoselect-mutation.mjs` 跑。
//
// 硬约束（见 INTERNALS.md 方法论）：每次注入后打印 anchor found 并 assert 恰好 1 处，
// 否则 count==0 会让「文件没被改、测试全绿」被误读成「断言瞎」。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const GATE = path.join(ROOT, "src", "subtitleGate.js");
const VUE = path.join(ROOT, "src", "components", "VideoPreview.vue");
const SUITE = path.join(ROOT, "scripts", "subtitle-autoselect-check.mjs");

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

console.log("== 变异：src/subtitleGate.js（选轨判据）==");

mutate(
  "回到旧规则：无命中时自动选第一条",
  GATE,
  "  const firstMatched = list.find((t) => t && t.matched);\n  if (firstMatched) return firstMatched.id;\n  return list.some((t) => t && t.id === previousId) ? previousId : null;",
  "  for (const t of list) { if (t && (t.matched || previousId === null)) return t.id; }\n  return previousId;"
);

mutate(
  "不检查 matched，直接返回第一条轨道",
  GATE,
  "  const firstMatched = list.find((t) => t && t.matched);",
  "  const firstMatched = list.find((t) => t);"
);

mutate(
  "未命中时自动选 previousId（哪怕 id 已不在列表里）",
  GATE,
  "  return list.some((t) => t && t.id === previousId) ? previousId : null;",
  "  return previousId;"
);

mutate(
  "无命中时返回第一条轨道 id",
  GATE,
  "  return list.some((t) => t && t.id === previousId) ? previousId : null;",
  "  return list[0]?.id ?? null;"
);

console.log("== 变异：src/components/VideoPreview.vue（调用点）==");

mutate(
  "不再给轨道带 matched 标记",
  VUE,
  "      tracks.push({ id, label: t.label, cues: t.cues, matched: t.matched });",
  "      tracks.push({ id, label: t.label, cues: t.cues });"
);

mutate(
  "detectSubtitles 不再调用 autoSelectTrackId（选轨不落地）",
  VUE,
  "    selectedTrackId.value = autoSelectTrackId(tracks, keepId);",
  "    // selectedTrackId.value = autoSelectTrackId(tracks, keepId);"
);

mutate(
  "不导入 autoSelectTrackId",
  VUE,
  'import { createSubtitleGate, subtitleCandidates, autoSelectTrackId } from "../subtitleGate.js";',
  'import { createSubtitleGate, subtitleCandidates } from "../subtitleGate.js";'
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
