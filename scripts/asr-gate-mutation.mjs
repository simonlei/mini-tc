// 变异测试：确认 scripts/asr-gate-check.mjs 的断言真的有分辨力。
// 直接 `node scripts/asr-gate-mutation.mjs` 跑。
//
// METHODOLOGY 的硬约束：
//   🚨 「0 FAIL」先证明变异真的注入了 —— 替换用了跨行锚点而目标行是单行时
//      count==0，文件没被改，测试全绿被误读成「断言瞎」。所以每次注入后
//      **打印 anchor found 并 assert 恰好 1 处**。
//   🚨 被测组必须 import 生产代码，否则变异后仍全绿。
//   ⚠️ 变异 0 FAIL 先判「等价变异」还是「测试盲区」，如实记录，不要硬凑断言。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const GATE = path.join(ROOT, "src", "asrGate.js");
const VUE = path.join(ROOT, "src", "components", "VideoPreview.vue");
const SUITE = path.join(ROOT, "scripts", "asr-gate-check.mjs");

let failed = 0;
let caught = 0;
let equivalent = 0;

/**
 * @param {string} label
 * @param {string} file 要改的文件
 * @param {string} from 锚点（必须是单行、可数出恰好 1 处）
 * @param {string} to   替换成
 */
function mutate(label, file, from, to) {
  const orig = fs.readFileSync(file, "utf8");
  // ⚠️ 锚点里的 \n 必须匹配目标文件真实的换行符。.vue 是 CRLF、src/*.js 是 LF。
  const eol = orig.includes("\r\n") ? "\r\n" : "\n";
  const fromE = from.replace(/\n/g, eol);
  const toE = to.replace(/\n/g, eol);
  const count = orig.split(fromE).length - 1;
  if (count !== 1) {
    console.log(
      `  ANCHOR-MISS ${label} —— 锚点出现 ${count} 次（要求恰好 1，eol=${JSON.stringify(eol)}），变异未注入`
    );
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

console.log("== 变异：src/asrGate.js（判据本体）==");

mutate(
  "lands 恒返回 true（去掉守卫）",
  GATE,
  "      return !!token && token === current;",
  "      return true;"
);

mutate(
  "lands 只比非空（忽略身份）",
  GATE,
  "      return !!token && token === current;",
  "      return !!token;"
);

mutate(
  "begin 复用同一个对象（退化成恒真）",
  GATE,
  "      current = {};\n      return current;",
  "      current = current || {};\n      return current;"
);

mutate(
  "reset 不作废在飞 token",
  GATE,
  "    reset() {\n      current = null;\n    }",
  "    reset() {}"
);

mutate(
  "hasMatchingTrack 恒返回 true（永远认为已有字幕）",
  GATE,
  "  if (!stem) return false;",
  "  if (!stem) return false;\n  return true;"
);

mutate(
  "hasMatchingTrack 恒返回 false（永远认为没有字幕）",
  GATE,
  "  return (Array.isArray(tracks) ? tracks : []).some((t) => {",
  "  return false && (Array.isArray(tracks) ? tracks : []).some((t) => {"
);

console.log("== 变异：src/components/VideoPreview.vue（调用点）==");

mutate(
  "loadVideo 不再领取 asrGate token",
  VUE,
  "  const asrToken = asrGate.begin();",
  "  const asrToken = {};"
);

mutate(
  "startAsr 不再复核守卫（识别结果无条件落地）",
  VUE,
  "  if (!asrGate.lands(asrToken)) return;",
  "  if (false) return;"
);

mutate(
  "startAsr 不再跳过已有字幕",
  VUE,
  "  if (hasMatchingTrack(subtitleTracks.value, base)) return;",
  "  if (false) return;"
);

mutate(
  "startAsr 不检查自动生成开关",
  VUE,
  "  if (!asrAutoGenerate.value || !asrModelReady.value) return;",
  "  if (!asrModelReady.value) return;"
);

mutate(
  "识别完成后不重跑探测（新字幕进不了轨道）",
  VUE,
  "  await detectSubtitles(subtitleToken, filePath, base);\n}",
  "}"
);

mutate(
  "卸载时不作废在飞识别",
  VUE,
  "  asrGate.reset();",
  "  // asrGate.reset();"
);

console.log("== 变异：src-tauri/Cargo.toml（平台 gate）==");

mutate(
  "sherpa-onnx 移出 target 限定段（macOS 也会编译它）",
  path.join(ROOT, "src-tauri", "Cargo.toml"),
  "[target.'cfg(windows)'.dependencies]\nsherpa-onnx = \"2.0.4\"",
  "sherpa-onnx = \"2.0.4\""
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
