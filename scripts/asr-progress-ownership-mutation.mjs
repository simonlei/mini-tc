// 变异测试：确认 scripts/asr-progress-ownership-check.mjs 的断言有分辨力。
// 直接 `node scripts/asr-progress-ownership-mutation.mjs` 跑。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SUITE = path.join(ROOT, "scripts", "asr-progress-ownership-check.mjs");
const PROG = path.join(ROOT, "src", "asrProgress.js");
const VUE = path.join(ROOT, "src", "components", "VideoPreview.vue");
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
  "归属判断去掉 runningFor 校验（done 后迟到事件重新点亮进度条）",
  PROG,
  "  return byPath && runningFor === currentPath;",
  "  return byPath;"
);

mutate(
  "归属判断退回文件名匹配（同名不同目录串台）",
  PROG,
  "  const byPath = p.path\n    ? p.path === currentPath\n    : (p.file ? p.file === currentName : true);",
  "  const byPath = p.file ? p.file === currentName : true;"
);

mutate(
  "loadVideo 不清 asrProgress（旧进度留在当前画面）",
  VUE,
  "  asrProgress.value = -1;\n  asrStage.value = \"\";\n  asrError.value = \"\";\n  pendingAsr = null;",
  "  pendingAsr = null;"
);

mutate(
  "loadVideo 顺手清掉 asrRunningFor（丢失后端单任务占用事实）",
  VUE,
  "  asrError.value = \"\";\n  pendingAsr = null;",
  "  asrError.value = \"\";\n  asrRunningFor.value = \"\";\n  pendingAsr = null;"
);

mutate(
  "监听器去掉归属过滤（旧视频进度继续推进新画面）",
  VUE,
  "      if (!asrProgressBelongs(evt.payload, props.filePath, props.fileName, asrRunningFor.value)) return;",
  "      /* no ownership check */"
);

mutate(
  "进度条条件退回 v-if=\"asrBusy\"（旧任务占用时显示空进度条）",
  VUE,
  "        <div class=\"vp-asr\" v-if=\"asrProgress >= 0\">",
  "        <div class=\"vp-asr\" v-if=\"asrBusy\">"
);

mutate(
  "asrBusy 退回从展示进度派生",
  VUE,
  "const asrBusy = computed(() => !!asrRunningFor.value);",
  "const asrBusy = computed(() => asrProgress.value >= 0);"
);

mutate(
  "后端忙时直接 return（新视频永远不补跑）",
  VUE,
  "    pendingAsr = { asrToken, subtitleToken, filePath, base };\n    return;",
  "    return;"
);

mutate(
  "runPendingAsr 去掉 lands 校验（可能误跑已切走的旧文件）",
  VUE,
  "  if (p && asrGate.lands(p.asrToken)) {",
  "  if (p) {"
);

mutate(
  "后端进度事件不带完整路径（退回同名歧义）",
  CMDS,
  "                path: path.clone(),\n",
  ""
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 && equivalent === 0 ? 0 : 1);
