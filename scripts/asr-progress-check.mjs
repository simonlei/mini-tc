// 验证「识别进度不会一直停在 0%」：阶段上报 + 扫描期持续推进 + 前端细粒度显示。
// 直接 `node scripts/asr-progress-check.mjs` 跑。
//
// 背景（本次修的 bug）：
//   后端只在 VAD 切出语音段并解码完成后才回调 progress；音轨提取、模型加载、
//   扫描开头静音这三类长耗时阶段一条事件都不发。前端又用 `toFixed(0)` 显示，
//   一小时视频前几十秒即使有进度也是 0% —— 用户看到的就是「一直在 0%」。
//
// 判据设计（沿用项目方法论）：
//   ① 纯逻辑用例 import 生产代码（src/asrProgress.js）；
//   ② 对照臂：旧显示口径在同一批场景上必须漏掉 ≥3 个；
//   ③ 静态断言钉住后端阶段上报、扫描期上报、单调推进与前端接线。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { asrStageLabelOf, formatAsrPercent } from "../src/asrProgress.js";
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

/** 对照臂：修复前的显示口径（`正在识别字幕…{{ asrProgress.toFixed(0) }}%`）。 */
function oldDisplay(percent) {
  return `正在识别字幕…${Number(percent).toFixed(0)}%`;
}
function newDisplay(percent, stage = "") {
  return `${asrStageLabelOf(stage)}${formatAsrPercent(percent)}`;
}

console.log("\n[1] 对照臂：旧显示口径在长耗时阶段只会显示死 0%");
{
  const cases = [
    ["提取音轨阶段", 0, "extract", "正在提取音轨…"],
    ["加载模型阶段", 0, "model", "正在加载识别模型…"],
    ["一小时视频已识别 14 秒（0.4%）", 0.4, "recognize", "0.4%"],
    ["一小时视频已识别 7 秒（0.2%）", 0.2, "recognize", "0.2%"],
  ];
  for (const [name, percent, stage, want] of cases) {
    check(`对照臂·${name}：旧口径仍显示 0%`, oldDisplay(percent).endsWith("0%"));
    check(`生产实现·${name}：含阶段或小数进度`, newDisplay(percent, stage).includes(want));
  }
}

console.log("\n[2] src/asrProgress.js 显示口径");
{
  check("extract → 正在提取音轨…", asrStageLabelOf("extract") === "正在提取音轨…");
  check("model → 正在加载识别模型…", asrStageLabelOf("model") === "正在加载识别模型…");
  check("recognize → 正在识别字幕…", asrStageLabelOf("recognize") === "正在识别字幕…");
  check("空阶段 → 正在识别字幕…", asrStageLabelOf("") === "正在识别字幕…");
  check("未知阶段 → 正在识别字幕…", asrStageLabelOf("weird") === "正在识别字幕…");

  check("0% → 空串（交给流动亮带表达进行中）", formatAsrPercent(0) === "");
  check("负值 → 空串", formatAsrPercent(-1) === "");
  check("NaN → 空串", formatAsrPercent(NaN) === "");
  check("Infinity → 空串", formatAsrPercent(Infinity) === "");
  check("undefined → 空串", formatAsrPercent(undefined) === "");
  check("0.5% → 0.5%（长视频不再取整成 0%）", formatAsrPercent(0.5) === "0.5%");
  check("9.96% → 10.0%", formatAsrPercent(9.96) === "10.0%");
  check("10% → 10%（10% 起取整）", formatAsrPercent(10) === "10%");
  check("66.7% → 67%", formatAsrPercent(66.7) === "67%");
  check("100% → 100%", formatAsrPercent(100) === "100%");
}

console.log("\n[3] 静态断言：后端真的按阶段与扫描位置上报");
{
  const read = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8");
  const cmds = stripComments(read("src-tauri/src/asr/commands.rs"));
  const real = stripComments(read("src-tauri/src/asr/real.rs"));
  const rec = stripComments(read("src-tauri/src/asr/recognize.rs"));
  const stub = stripComments(read("src-tauri/src/asr/mod.rs"));
  const probe = stripComments(read("src-tauri/examples/asr_probe.rs"));

  check("RecognitionProgress 带 stage 字段", /pub\s+stage:\s*String/.test(cmds));
  check("命令层回调接三参 (seconds, duration, stage)",
    /\|seconds,\s*duration,\s*stage\|/.test(cmds));
  check("命令层把 stage 放进事件 payload", /stage:\s*stage\.to_string\(\)/.test(cmds));
  check("命令层仍按 seconds/duration 算 percent",
    /seconds\s*\/\s*duration\s*\*\s*100\.0/.test(cmds));

  check("real.rs 在 audio::extract 之前报 extract 阶段",
    real.indexOf('"extract"') >= 0 &&
    real.indexOf('"extract"') < real.indexOf("audio::extract("));
  check("real.rs 在 recognize 之前报 model 阶段",
    real.indexOf('"model"') >= 0 &&
    real.indexOf('"model"') < real.indexOf("recognize::recognize("));
  check("real.rs 把 duration 与 stage 透传给 recognize 回调",
    /\|seconds,\s*stage\|\s*\{\s*progress\(seconds,\s*duration,\s*stage\)/.test(real));

  check("recognize 回调签名带 stage", /mut\s+progress:\s*impl\s+FnMut\(f64,\s*&str\)/.test(rec));
  check("引擎就绪后立刻报 recognize 阶段",
    /progress\(0\.0,\s*"recognize"\)/.test(rec));
  check("VAD 喂入循环里按间隔持续上报",
    /if\s+i\s*%\s*report_every_chunks\s*==\s*0/.test(rec) &&
    /progress\(processed,\s*"recognize"\)/.test(rec));
  check("processed 单调取 max，进度条不回退",
    /\*processed\s*=\s*\(\*processed\)\.max\(start\s*\+\s*duration\)/.test(rec));
  check("非 Windows stub 同步改成三参回调", /_progress:\s*impl\s+Fn\(f64,\s*f64,\s*&str\)/.test(stub));
  check("asr_probe 示例同步改成三参回调", /\|seconds,\s*duration,\s*stage\|/.test(probe));
}

console.log("\n[4] 静态断言：VideoPreview.vue 真的接上了阶段与细粒度显示");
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
  const sa = fnBody("startAsr");

  check("从 asrProgress.js 导入两个显示函数",
    /import\s*\{[^}]*asrStageLabelOf[^}]*formatAsrPercent[^}]*\}\s*from\s*["']\.\.\/asrProgress\.js["']/.test(src));
  check("定义了 asrStage ref", /const\s+asrStage\s*=\s*ref\(/.test(src));
  check("asrStageLabel / asrPercent 都是 computed",
    /const\s+asrStageLabel\s*=\s*computed\(/.test(src) &&
    /const\s+asrPercent\s*=\s*computed\(/.test(src));
  check("进度事件里同步 stage", /asrStage\.value\s*=\s*String\(evt\.payload\?\.stage/.test(om));
  check("进度事件里同步 percent", /asrProgress\.value\s*=\s*Math\.max/.test(om));
  check("startAsr 启动时先标 extract", /asrStage\.value\s*=\s*"extract"/.test(sa));
  check("startAsr 成功与失败两条路径都清 asrStage",
    (sa.match(/asrStage\.value\s*=\s*""/g) || []).length >= 2);
  check("模板用 asrStageLabel + asrPercent",
    /\{\{\s*asrStageLabel\s*\}\}/.test(src) &&
    /v-if="asrPercent"/.test(src) &&
    !/asrProgress\.toFixed\(0\)/.test(src));
  check("0% 阶段有流动亮带", /vp-asr-bar-pending/.test(src) && /vp-asr-slide/.test(src));
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
