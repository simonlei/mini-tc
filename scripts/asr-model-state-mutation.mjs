// 变异测试：确认 scripts/asr-model-state-check.mjs 的断言真的有分辨力。
// 直接 `node scripts/asr-model-state-mutation.mjs` 跑。
//
// METHODOLOGY 的硬约束：
//   🚨 「0 FAIL」先证明变异真的注入了 —— 锚点出现次数不等于 1 时，文件没被
//      改、测试全绿被误读成「断言瞎」。所以每次注入后打印 anchor found 并
//      assert 恰好 1 处。
//   🚨 被测组必须 import 生产代码，否则变异后仍全绿。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const STATE = path.join(ROOT, "src", "asrModelState.js");
const VUE = path.join(ROOT, "src", "components", "PluginSettingsDialog.vue");
const DL = path.join(ROOT, "src-tauri", "src", "asr", "download.rs");
const CMD = path.join(ROOT, "src-tauri", "src", "asr", "commands.rs");
const SUITE = path.join(ROOT, "scripts", "asr-model-state-check.mjs");

let failed = 0;
let caught = 0;
let equivalent = 0;

/**
 * @param {string} label
 * @param {string} file 要改的文件
 * @param {string} from 锚点（必须是单行、可数出恰好 1 处）
 * @param {string} to   替换成
 * @param {string} [note] 预期为等价变异时的说明
 */
function mutate(label, file, from, to, note) {
  const orig = fs.readFileSync(file, "utf8");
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
    console.log(
      `  SURVIVED ${label}  —— ${note || "需人工判别：等价变异 or 测试盲区"}`
    );
  }
}

console.log("== 变异：src/asrModelState.js（判定本体）==");

mutate(
  "shouldStartDownload 恒返回 true（退回旧行为）",
  STATE,
  "  return installed !== true;",
  "  return true;"
);

mutate(
  "shouldStartDownload 恒返回 false（永远不下载）",
  STATE,
  "  return installed !== true;",
  "  return false;"
);

mutate(
  "shouldStartDownload 用真值判断（状态未知时也不下载）",
  STATE,
  "  return installed !== true;",
  "  return !installed;",
  "等价变异：installed 只可能是 true / false / undefined / null，两种写法在这四种取值上完全一致（实测确认）。保留此变异是为了提醒 —— 若将来 installed 变成别的类型，这个等价就会破。"
);

console.log("== 变异：src/components/PluginSettingsDialog.vue（调用点）==");

mutate(
  "去掉前置的状态检查（无条件下载）",
  VUE,
  "    if (!shouldStartDownload(st.installed)) {\n      downloading.value = false;\n      return;\n    }",
  "    // 前置检查被删掉了"
);

mutate(
  "前置检查放在标记「下载中」之后",
  VUE,
  "    if (!shouldStartDownload(st.installed)) {\n      downloading.value = false;\n      return;\n    }",
  "    downloading.value = true;\n    if (!shouldStartDownload(st.installed)) {\n      downloading.value = false;\n      return;\n    }"
);

mutate(
  "去掉命令返回后的兜底复查",
  VUE,
  "    if (!shouldStartDownload(st.installed)) downloading.value = false;",
  "    // 兜底被删掉了"
);

mutate(
  "组件里自己另写一份判定（绕过共享模块）",
  VUE,
  'import { shouldStartDownload } from "../asrModelState.js";',
  'const shouldStartDownload = (installed) => installed !== true;'
);

console.log("== 变异：src-tauri/src/asr/download.rs（后端跳过逻辑）==");

mutate(
  "download_one 不再判断 is_ready（已就绪也重下）",
  DL,
  "    if is_ready(spec) {",
  "    if false {"
);

console.log("== 变异：src-tauri/src/asr/commands.rs（命令层）==");

mutate(
  "命令层不再提前返回（已就绪也 spawn 下载任务）",
  CMD,
  "    if download::all_ready() {",
  "    if false {"
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
