// 验证「换片后进度条不串到上一个视频」：按文件归属过滤全局进度事件、
// 换片复位展示状态、旧识别收尾后自动补跑当前视频。
// 直接 `node scripts/asr-progress-ownership-check.mjs` 跑。
//
// 背景（本次修的 bug）：
//   视频 A 识别未完成时切到 B，A 的 `asr://recognition-progress` 仍在广播；
//   监听器不判断归属，且 loadVideo() 没清 asrProgress/asrStage，于是 B 的
//   画面上一直显示 A 的进度与阶段。同时 asrBusy 派生自 asrProgress >= 0，
//   B 的自动识别也被 A 的进度挡住（或直接报「已有识别任务在进行中」）。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { asrProgressBelongs } from "../src/asrProgress.js";
import mod from "./stripComments.cjs";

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

const A = "D:\\v\\a.mp4";
const B = "D:\\v\\b.mp4";
const evtA = { path: A, file: "a.mp4", stage: "recognize", percent: 37 };

console.log("\n[1] 对照臂：旧实现（无归属过滤、无换片复位）必然串台");
{
  // 旧监听器：`asrProgress = evt.payload.percent`，不看 path/runningFor。
  const oldApply = (percent) => percent;
  check("对照臂·A 的 37% 被直接写进 B 的进度条", oldApply(evtA.percent) === 37);
  check("生产实现·A 的事件对 B 返回 false",
    asrProgressBelongs(evtA, B, "b.mp4", A) === false);
}

console.log("\n[2] src/asrProgress.js：asrProgressBelongs 纯逻辑用例");
{
  check("同文件且后端正占用它 → 接受",
    asrProgressBelongs(evtA, A, "a.mp4", A) === true);
  check("已切到 B，A 的事件 → 拒绝",
    asrProgressBelongs(evtA, B, "b.mp4", A) === false);
  check("同名不同目录（A2 的 path 不同）→ 拒绝",
    asrProgressBelongs(evtA, "E:\\other\\a.mp4", "a.mp4", A) === false);
  check("同名不同目录且后端正占用当前文件 → 拒绝",
    asrProgressBelongs(evtA, "E:\\other\\a.mp4", "a.mp4", "E:\\other\\a.mp4") === false);
  check("旧 payload 无 path，file 匹配 → 接受",
    asrProgressBelongs({ file: "a.mp4", percent: 12 }, A, "a.mp4", A) === true);
  check("旧 payload 无 path，file 不匹配 → 拒绝",
    asrProgressBelongs({ file: "a.mp4", percent: 12 }, B, "b.mp4", A) === false);
  check("done 后迟到的进度（runningFor 已清空）→ 拒绝",
    asrProgressBelongs(evtA, A, "a.mp4", "") === false);
  check("后端占用 B 却收到 A 的事件 → 拒绝",
    asrProgressBelongs(evtA, A, "a.mp4", B) === false);
  check("无当前文件 → 拒绝",
    asrProgressBelongs(evtA, "", "", A) === false);
  check("空 payload → 按 path 缺失退回文件名判断",
    asrProgressBelongs(null, A, "a.mp4", A) === true);
}

console.log("\n[3] 静态断言：VideoPreview.vue 接线");
{
  const src = stripComments(fs.readFileSync(
    path.join(ROOT, "src", "components", "VideoPreview.vue"), "utf8"
  ));
  const fnBody = (name) => {
    const at = src.indexOf(`function ${name}`);
    if (at < 0) return "";
    const open = src.indexOf("{", at);
    let depth = 0;
    for (let j = open; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) return src.slice(at, j + 1);
      }
    }
    return "";
  };
  const lv = fnBody("loadVideo");
  const sa = fnBody("startAsr");
  const rpa = fnBody("runPendingAsr");
  const omAt = src.indexOf("onMounted(");
  let om = "";
  if (omAt >= 0) {
    const brace = src.indexOf("{", src.indexOf("=>", omAt));
    let depth = 0;
    for (let j = brace; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) { om = src.slice(omAt, j + 1); break; }
      }
    }
  }
  const obuAt = src.lastIndexOf("onBeforeUnmount(");
  let obu = "";
  if (obuAt >= 0) {
    const brace = src.indexOf("{", obuAt);
    let depth = 0;
    for (let j = brace; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) { obu = src.slice(obuAt, j + 1); break; }
      }
    }
  }

  check("导入 asrProgressBelongs", /asrProgressBelongs/.test(src));
  check("进度条条件绑定到当前文件进度而非全局 asrBusy",
    /v-if="asrProgress >= 0"/.test(src) && !/class="vp-asr"\s+v-if="asrBusy"/.test(src));
  check("asrBusy 派生自后端占用 asrRunningFor",
    /const\s+asrBusy\s*=\s*computed\(\(\)\s*=>\s*!!asrRunningFor\.value\)/.test(src));
  check("监听器用 asrProgressBelongs 按归属过滤",
    /asrProgressBelongs\(evt\.payload,\s*props\.filePath,\s*props\.fileName,\s*asrRunningFor\.value\)/.test(om));
  check("loadVideo 复位 asrProgress", /asrProgress\.value\s*=\s*-1/.test(lv));
  check("loadVideo 复位 asrStage", /asrStage\.value\s*=\s*""/.test(lv));
  check("loadVideo 复位 asrError 与 pendingAsr",
    /asrError\.value\s*=\s*""/.test(lv) && /pendingAsr\s*=\s*null/.test(lv));
  check("loadVideo 不清 asrRunningFor（保留后端单任务占用事实）",
    !/asrRunningFor\.value\s*=/.test(lv));

  check("startAsr 后端忙时记下 pendingAsr（不直接报错）",
    /if\s*\(asrBusy\.value\)\s*\{\s*pendingAsr\s*=\s*\{\s*asrToken,\s*subtitleToken,\s*filePath,\s*base\s*\};\s*return;/.test(sa));
  check("startAsr 成功与失败两条路径都调 runPendingAsr",
    (sa.match(/runPendingAsr\(\)/g) || []).length >= 2);
  check("runPendingAsr 用 asrGate.lands 校验归属再调 startAsr",
    /asrGate\.lands\(p\.asrToken\)/.test(rpa) && /startAsr\(p\.asrToken,\s*p\.subtitleToken,\s*p\.filePath,\s*p\.base\)/.test(rpa));
  check("卸载时清 pendingAsr", /pendingAsr\s*=\s*null/.test(obu));
}

console.log("\n[4] 静态断言：后端进度事件带完整路径");
{
  const cmds = stripComments(fs.readFileSync(
    path.join(ROOT, "src-tauri", "src", "asr", "commands.rs"), "utf8"
  ));
  const struct = cmds.slice(cmds.indexOf("pub struct RecognitionProgress"), cmds.indexOf("pub struct RecognitionDone"));
  check("RecognitionProgress 带 path 字段", /pub\s+path:\s*String/.test(struct));
  check("进度事件 payload 填 path: path.clone()", /path:\s*path\.clone\(\)/.test(cmds));
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
