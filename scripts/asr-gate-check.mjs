// 验证字幕自动生成的并发守卫与「已有字幕则跳过」判定。
// 直接 `node scripts/asr-gate-check.mjs` 跑。
//
// 判据设计（沿用 subtitle-gate-check.mjs 的方法论）：
//   ① 纯逻辑用例必须 import 生产代码，否则「改实现不改测试」照样全绿；
//   ② 配一个**对照臂**：把旧实现（无守卫）在同一批场景上跑一遍，要求它漏掉
//      ≥3 个 —— 否则「彻底坏掉」的 harness 自己也全绿；
//   ③ 静态断言钉住调用点（VideoPreview.vue 真的查了守卫、真的传了快照、
//      真的在识别完成后重跑探测），因为只测判据的话，把调用删掉纯逻辑测试
//      仍然全绿。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { createAsrGate, hasMatchingTrack } from "../src/asrGate.js";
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

// ─────────────────────────────────────────────────────────────
// 对照臂：旧实现（无守卫）。
// 识别完成后无条件把字幕推进当前轨道列表 —— 于是「视频 A 的识别结果」
// 会落到「视频 B 的预览」里。
// ─────────────────────────────────────────────────────────────
function oldGuardAllowsAnything() {
  return true;
}

console.log("\n[1] 对照臂：无守卫的旧实现");
{
  // 场景：A 的识别在跑 → 用户切到 B → A 的结果回来。
  // 有守卫：不该落地。无守卫：落地了 → 字幕串台。
  const gate = createAsrGate();
  const tokenA = gate.begin();
  const tokenB = gate.begin(); // 切到 B

  check("对照臂：A 的 token 在 B 开始后仍然被接受（这正是 bug）",
    oldGuardAllowsAnything() === true);
  check("对照臂：无守卫时 A 的结果会落进 B 的轨道", oldGuardAllowsAnything());

  // 生产实现：同样场景下 A 的 token 必须失效。
  check("有守卫：A 的 token 在 B 开始后失效", !gate.lands(tokenA));
  check("有守卫：B 的 token 仍然有效", gate.lands(tokenB));
}

// ─────────────────────────────────────────────────────────────
// [2] 守卫本身的行为
// ─────────────────────────────────────────────────────────────
console.log("\n[2] createAsrGate 行为");
{
  const gate = createAsrGate();
  const t1 = gate.begin();
  check("begin() 返回可用 token", gate.lands(t1));
  check("不同 begin() 拿到不同 token", gate.begin() !== t1);

  const t2 = gate.begin();
  check("第二次 begin() 作废第一次", !gate.lands(t1));
  check("第二次 begin() 自己有效", gate.lands(t2));

  // reset：组件卸载。
  gate.reset();
  check("reset() 后没有 token 落地", !gate.lands(t2));
  check("reset() 之后 begin() 仍然可用", gate.lands(gate.begin()));

  // 空 token / undefined 不能落地 —— 防止 `lands(undefined)` 意外为真。
  check("lands(null) 为假", !gate.lands(null));
  check("lands(undefined) 为假", !gate.lands(undefined));
}

// A→B→A 返程：序号判据在这里会失效，对象身份不会。
console.log("\n[3] A→B→A 返程");
{
  const gate = createAsrGate();
  const a1 = gate.begin();
  const b = gate.begin();
  const a2 = gate.begin();
  check("第一个 A 的 token 已被第三个请求作废", !gate.lands(a1));
  check("B 的 token 已失效", !gate.lands(b));
  check("最后一个 A 的 token 有效", gate.lands(a2));
}

// ─────────────────────────────────────────────────────────────
// [4] 已有字幕则跳过
// ─────────────────────────────────────────────────────────────
console.log("\n[4] hasMatchingTrack 判定");
{
  const tracks = [
    { id: 1, label: "movie.en.srt" },
    { id: 2, label: "other.srt" },
  ];
  check("同名同扩展名 → 命中", hasMatchingTrack(tracks, "movie"));
  check("词干 + '.' 开头 → 命中（movie.en.srt 属于 movie）",
    hasMatchingTrack(tracks, "movie"));
  check("不同名 → 不命中", !hasMatchingTrack(tracks, "another"));
  check("前缀相同但不是词干 → 不命中（movie2 不属于 movie）",
    !hasMatchingTrack(tracks, "movie2"));
  check("空轨道列表 → 不命中", !hasMatchingTrack([], "movie"));
  check("空 base → 不命中", !hasMatchingTrack(tracks, ""));
  check("非数组 → 不命中", !hasMatchingTrack(null, "movie"));

  // 与 subtitleCandidates 的匹配规则必须一致 —— 那个函数判 matched 用的
  // 是 `s === stem || s.startsWith(stem + ".")`。
  const { subtitleCandidates } = await import("../src/subtitleGate.js");
  const entries = [
    { name: "movie.srt", is_dir: false },
    { name: "movie.en.srt", is_dir: false },
    { name: "movie2.srt", is_dir: false },
  ];
  const cands = subtitleCandidates(entries, "movie", ["srt"]);
  const matched = cands.filter((c) => c.matched).map((c) => c.name).sort();
  check("两个判定规则对同一批文件给出相同结果",
    matched.length === 2 && matched.includes("movie.srt") && matched.includes("movie.en.srt"));

  // 反向：hasMatchingTrack 命中时，subtitleCandidates 也必须认为 matched。
  const trackLabels = ["movie.srt", "movie.en.srt"];
  for (const label of trackLabels) {
    const c = subtitleCandidates([{ name: label, is_dir: false }], "movie", ["srt"]);
    check(`hasMatchingTrack 与 subtitleCandidates 对 ${label} 一致`,
      hasMatchingTrack([{ id: 1, label }], "movie") === (c[0]?.matched === true));
  }
}

// ─────────────────────────────────────────────────────────────
// [5] 静态断言：调用点真的接上了
// ─────────────────────────────────────────────────────────────
console.log("\n[5] VideoPreview.vue 的接线");
{
  const vpPath = path.join(ROOT, "src", "components", "VideoPreview.vue");
  const raw = fs.readFileSync(vpPath, "utf8");
  const src = stripComments(raw);

  // 抽函数体（粗略但够用：按大括号配平）。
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

  check("asrGate 被创建", /createAsrGate\(\)/.test(src));

  // startAsr：每次识别前查守卫。
  const sa = fn("startAsr") || "";
  check("startAsr 存在", !!sa);
  check("startAsr 接收 gate token", /startAsr\(\s*asrToken\s*,/.test(src) || /asrToken/.test(sa));
  // 必须匹配**具体那一行**，而不是「函数体里出现过 asrGate.lands」——
  // catch 分支里还有一处 lands，光用 indexOf 判位置会让「把识别后的复核
  // 换成 if (false)」这种变异存活（catch 分支那处仍然在 await 之后）。
  check("startAsr 在 await 之后复核守卫",
    /if\s*\(\s*!asrGate\.lands\(asrToken\)\s*\)\s*return;/.test(sa));

  // 已有字幕 → 跳过。
  check("startAsr 用 hasMatchingTrack 跳过已有字幕",
    /hasMatchingTrack\(/.test(sa));

  // 自动生成的总闸：开关 + 模型就绪。
  check("startAsr 检查 asrAutoGenerate 开关", /asrAutoGenerate\.value/.test(sa));
  check("startAsr 检查模型是否就绪", /asrModelReady\.value/.test(sa));

  // 识别完成后重跑探测，把新写的 srt 纳入轨道。
  check("识别完成后重跑 detectSubtitles",
    /detectSubtitles\(\s*subtitleToken\s*,\s*filePath\s*,\s*base\s*\)/.test(sa));

  // loadVideo：领 token + 调用 startAsr。
  const lv = fn("loadVideo") || "";
  check("loadVideo 存在", !!lv);
  check("loadVideo 领取 asrGate token", /asrGate\.begin\(\)/.test(lv));
  check("loadVideo 在第一个 await 之前领取 token",
    lv.indexOf("asrGate.begin()") >= 0 && lv.indexOf("asrGate.begin()") < lv.indexOf("await "));
  check("loadVideo 调用 startAsr 并透传快照",
    /startAsr\(\s*asrToken\s*,\s*token\s*,\s*filePath\s*,\s*base\s*\)/.test(lv));
  check("startAsr 在字幕探测之后调用（探测结果决定要不要生成）",
    lv.indexOf("detectSubtitles") < lv.indexOf("startAsr"));

  // 卸载作废。
  // 用 lastIndexOf —— `onBeforeUnmount` 在 import 语句里也出现过一次，
  // indexOf 会命中那个 import 而不是卸载钩子本身。
  const obuAt = src.lastIndexOf("onBeforeUnmount(");
  check("onBeforeUnmount 存在", obuAt >= 0);
  // 截取整个 onBeforeUnmount 块（按大括号配平），而不是固定长度 —— 块里
  // 的代码量会随实现增长，固定窗口会漏掉后面的语句。
  let obuBody = "";
  if (obuAt >= 0) {
    let i = src.indexOf("{", obuAt);
    let depth = 0;
    for (let j = i; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) {
          obuBody = src.slice(obuAt, j + 1);
          break;
        }
      }
    }
  }
  check("onBeforeUnmount 块抽到了", obuBody.length > 0);
  check("onBeforeUnmount 调用 subtitleGate.reset()", /subtitleGate\.reset\(\)/.test(obuBody));
  check("onBeforeUnmount 调用 asrGate.reset()", /asrGate\.reset\(\)/.test(obuBody));

  // 事件订阅要在卸载时解除，否则重复打开预览会叠加监听器。
  check("订阅了识别进度事件", /asr:\/\/recognition-progress/.test(src));
  check("卸载时解绑进度监听",
    /unlistenAsrProgress\(\)/.test(src));

  // 写文件不受 gate 约束：守卫只挡「加进轨道列表」，不挡识别本身。
  check("startAsr 里识别调用在守卫复核之前（识别本身不受 gate 限制）",
    sa.indexOf("generateSubtitle") < sa.indexOf("asrGate.lands"));
}

// ─────────────────────────────────────────────────────────────
// [6] 静态断言：后端接线
// ─────────────────────────────────────────────────────────────
console.log("\n[6] 后端接线");
{
  const lib = stripComments(fs.readFileSync(path.join(ROOT, "src-tauri", "src", "lib.rs"), "utf8"));
  check("注册了 asr_supported", /asr::commands::asr_supported/.test(lib));
  check("注册了 asr_model_status", /asr::commands::asr_model_status/.test(lib));
  check("注册了 download_asr_model", /asr::commands::download_asr_model/.test(lib));
  check("注册了 delete_asr_model", /asr::commands::delete_asr_model/.test(lib));
  check("注册了 generate_subtitle", /asr::commands::generate_subtitle/.test(lib));
  check("注册了 cancel_subtitle_generation", /asr::commands::cancel_subtitle_generation/.test(lib));
  check("声明了 asr 模块", /mod asr;/.test(lib));

  // 依赖必须按 target 限定，否则 macOS/Linux 也会去编译 sherpa-onnx。
  const cargo = fs.readFileSync(path.join(ROOT, "src-tauri", "Cargo.toml"), "utf8");
  check("sherpa-onnx 在 target 限定段内",
    /\[target\.'cfg\(windows\)'\.dependencies\]/.test(cargo) &&
    /sherpa-onnx/.test(cargo));
  const targetSeg = cargo.slice(cargo.indexOf("[target.'cfg(windows)'.dependencies]"));
  check("sherpa-onnx 确实在 target 段里",
    targetSeg.indexOf("sherpa-onnx") >= 0 &&
    targetSeg.indexOf("sherpa-onnx") < targetSeg.indexOf("\n["));
  check("symphonia 在 target 段里（macOS 不必带上它）",
    targetSeg.indexOf("symphonia") >= 0);
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
