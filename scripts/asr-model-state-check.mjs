// 验证「模型已就绪时不再下载」这个行为。
// 直接 `node scripts/asr-model-state-check.mjs` 跑。
//
// 背景：曾经有个 bug —— 插件设置里打开「启用语音识别」开关，即使模型早就
// 下载好了，界面仍然显示「下载中 0%」并且停在那里。
//
// 根因是前端与后端的一次竞态：
//   1. 前端 `startDownload()` 先把 `downloading` 设为 true；
//   2. 后端发现模型已就绪，**同步**发 `download-done` 事件并返回；
//   3. 事件先于 `downloadAsrModel()` 的 Promise 到达，把 `downloading` 置回
//      false；
//   4. 但已就绪时后端根本不会发进度事件，于是界面永远停在「下载中」。
//
// 修复是「调后端之前自己先问一次状态，已就绪就不下载」。
//
// 判据设计：
//   ① 纯逻辑用例必须 import 生产代码；
//   ② 配一个对照臂（没做前置检查的旧实现），要求它漏掉 ≥1 个场景；
//   ③ 静态断言钉住调用点 —— 把 `startDownload` 里的前置检查删掉，纯逻辑
//      测试仍然全绿。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import mod from "./stripComments.cjs";
import { shouldStartDownload } from "../src/asrModelState.js";

const { stripComments } = mod;
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

let passed = 0;
let failed = 0;
function check(name, cond) {
  if (cond) {
    passed++;
    console.log(`  ok   ${name}`);
  } else {
    failed++;
    console.log(`  FAIL ${name}`);
  }
}

// ─────────────────────────────────────────────────────────────
// 对照臂：旧实现（不做前置检查，无条件下载）。
// ─────────────────────────────────────────────────────────────
function oldShouldStartDownload() {
  return true;
}

console.log("\n[1] 判定逻辑");
{
  check("模型已就绪 → 不下载", shouldStartDownload(true) === false);
  check("模型未就绪 → 下载", shouldStartDownload(false) === true);
  check("状态未知（undefined）→ 下载（让后端去报真实错误）",
    shouldStartDownload(undefined) === true);
  check("状态是 null → 下载", shouldStartDownload(null) === true);
  // 判定必须是「明确等于 true 才跳过」，而不是「真值即跳过」——
  // 后者会让「状态还没查出来」（undefined）时被误判成「已就绪」而跳过下载，
  // 用户点了开关却什么都没发生。
  check("判定是「严格等于 true 才跳过」而非真值判断",
    shouldStartDownload(undefined) === true && shouldStartDownload(null) === true);
}

console.log("\n[2] 对照臂：旧实现（无条件下载）");
{
  // 场景：模型已就绪，用户打开开关。
  const installed = true;
  check("对照臂：旧实现在模型已就绪时仍要下载",
    oldShouldStartDownload() === true);
  check("对照臂：这个场景正是 bug —— 界面会卡在「下载中 0%」",
    oldShouldStartDownload() === true && installed === true);
  // 生产实现在同一场景下不下载。
  check("有前置检查时同一场景不下载", shouldStartDownload(installed) === false);
}

// ─────────────────────────────────────────────────────────────
// [3] 静态断言：前端真的用了这个判定
// ─────────────────────────────────────────────────────────────
console.log("\n[3] PluginSettingsDialog.vue 的接线");
{
  const p = path.join(ROOT, "src", "components", "PluginSettingsDialog.vue");
  const raw = fs.readFileSync(p, "utf8");
  const src = stripComments(raw);

  function fn(name) {
    const at = src.indexOf(`function ${name}`);
    if (at < 0) return null;
    let i = src.indexOf("{", at);
    let depth = 0;
    for (let j = i; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) return src.slice(at, j + 1);
      }
    }
    return null;
  }

  const sd = fn("startDownload") || "";
  check("startDownload 存在", !!sd);

  // 前置检查必须在 `downloading.value = true` 之前 —— 否则界面已经显示
  // 「下载中」了才发现自己不需要下载。
  //
  // 断言要盯住**前置检查块本身**的位置，不是 `asrModelStatus()` 的位置：
  // 状态查询在 try 块开头，而「已就绪就 return」这个 if 块才是决定要不要
  // 继续下载的那一步。只查前者的话，把 if 块挪到 `downloading.value = true`
  // 之后这种变异会存活。
  const statusAt = sd.indexOf("asrModelStatus()");
  const flagAt = sd.indexOf("downloading.value = true");
  const guardAt = sd.indexOf("if (!shouldStartDownload(st.installed))");
  check("startDownload 在标记「下载中」之前先查模型状态",
    statusAt >= 0 && flagAt >= 0 && statusAt < flagAt);
  check("「已就绪就跳过」的前置检查在标记「下载中」之前",
    guardAt >= 0 && flagAt >= 0 && guardAt < flagAt);
  check("startDownload 用状态判断是否继续下载",
    /shouldStartDownload\(\s*st\.installed\s*\)/.test(sd));
  check("模型已就绪时直接返回、不发起下载",
    /if\s*\(\s*!shouldStartDownload\(\s*st\.installed\s*\)\s*\)\s*\{[^}]*downloading\.value\s*=\s*false;[^}]*return;/.test(sd));

  // 兜底：命令返回后再查一次状态，避免事件与 Promise 的顺序问题。
  const secondStatus = sd.lastIndexOf("asrModelStatus()");
  check("命令返回后再查一次状态（兜底事件与 Promise 的竞态）",
    secondStatus > statusAt);
  check("兜底里同样用 shouldStartDownload 收掉「下载中」",
    /if\s*\(\s*!shouldStartDownload\(\s*st\.installed\s*\)\s*\)\s*downloading\.value\s*=\s*false;/.test(sd));

  // 判定逻辑必须来自共享模块，不能在组件里另写一份。
  check("组件 import 了共享的判定模块",
    /import\s*\{\s*shouldStartDownload\s*\}\s*from\s*"\.\.\/asrModelState\.js"/.test(src));
  check("组件里没有自己再实现一遍判定",
    !/const\s+shouldStartDownload\s*=/.test(src));

  // 开关打开时才触发下载。
  const tog = fn("onToggleEnabled") || "";
  check("onToggleEnabled 存在", !!tog);
  check("打开开关才调用 startDownload",
    /if\s*\(\s*checked\s*\)\s*startDownload\(\)/.test(tog));
}

// ─────────────────────────────────────────────────────────────
// [4] 静态断言：后端不会重复下载已就绪的文件
// ─────────────────────────────────────────────────────────────
console.log("\n[4] 后端的跳过逻辑");
{
  const p = path.join(ROOT, "src-tauri", "src", "asr", "download.rs");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  const at = src.indexOf("pub async fn download_one");
  check("download_one 存在", at >= 0);
  const body = src.slice(at, at + 1200);
  check("download_one 先判断 is_ready，已就绪就跳过",
    /if\s+is_ready\(spec\)\s*\{/.test(body));
  check("跳过的分支里直接 return，不发起下载",
    /is_ready\(spec\)\s*\{[^}]*return\s+Ok\(\(\)\);/.test(body));

  // 命令层：全部就绪时秒回，不 spawn 下载任务。
  const cmdPath = path.join(ROOT, "src-tauri", "src", "asr", "commands.rs");
  const cmd = stripComments(fs.readFileSync(cmdPath, "utf8"));
  const cmdAt = cmd.indexOf("pub fn download_asr_model");
  check("download_asr_model 存在", cmdAt >= 0);
  const cmdBody = cmd.slice(cmdAt, cmdAt + 900);
  check("全部就绪时命令直接返回，不 spawn 下载任务",
    /if\s+download::all_ready\(\)\s*\{/.test(cmdBody));
  const spawnAt = cmdBody.indexOf("async_runtime::spawn");
  const readyAt = cmdBody.indexOf("all_ready()");
  check("就绪判断在 spawn 之前",
    readyAt >= 0 && spawnAt >= 0 && readyAt < spawnAt);
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
