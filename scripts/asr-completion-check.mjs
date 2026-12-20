// 验证「识别完成事件」链路：generateSubtitle 必须等后端的 recognition-done，
// 而不是把「任务已启动」当成「识别完成」。
//
// 背景（本次修的 bug）：
//   后端 generate_subtitle 是 spawn 后台线程后立即返回 Ok(())；真正结束靠
//   asr://recognition-done 事件通知。前端旧实现 `await generateSubtitle()`
//   拿到的是「已启动」，于是立刻清进度 + 重新探测字幕 —— 此时 SRT 还没写出。
//   后果三条：字幕生成后不自动进轨道、失败静默无提示、进度条卡住让后续视频
//   全部不再自动生成。用户看到的就是「开了功能但没字幕生成」。
//
// 判据设计（沿用项目方法论）：
//   ① 静态断言钉住调用点 —— 订阅 done、先订阅再 invoke、三种结果分流、
//      finally 解绑、catch 清进度；
//   ② 变异测试证明这些断言真的有分辨力（见 asr-completion-mutation.mjs）。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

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

/** 从源码里截出一个函数体（按大括号配平）。 */
function fn(src, name) {
  const re = new RegExp(
    `(?:pub\\s+)?fn\\s+${name}\\s*\\(|(?:async\\s+)?function\\s+${name}\\s*\\(`
  );
  const m = re.exec(src);
  if (!m) return null;
  const at = m.index;
  let i = src.indexOf("{", at);
  if (i < 0) return null;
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

// ─────────────────────────────────────────────────────────────
// [1] asrApi.js：generateSubtitle 等真正的完成事件
// ─────────────────────────────────────────────────────────────
console.log("\n[1] asrApi.js：generateSubtitle 等待 recognition-done");
{
  const p = path.join(ROOT, "src", "asrApi.js");
  const src = stripComments(fs.readFileSync(p, "utf8"));
  const gs = fn(src, "generateSubtitle") || "";

  check("generateSubtitle 存在", !!gs);
  check("订阅 recognition-done 事件", /listen\(\s*["']asr:\/\/recognition-done["']/.test(gs));

  // 先订阅再启动：识别在后端线程里跑，漏订阅 = 永远等不到完成。
  const listenAt = gs.indexOf("listen(");
  const invokeAt = gs.indexOf("invoke(");
  check("先订阅完成事件，再调用 generate_subtitle",
    listenAt >= 0 && invokeAt > listenAt);

  // await 的必须是「完成」promise，不是 invoke 的「已启动」返回。
  check("await 等待完成 promise（await done）", /await\s+done\b/.test(gs));

  // 三种结果分流：取消、成功、失败。
  check("取消时 resolve(null)（不当错误）", /cancelled[\s\S]{0,80}resolveDone\(null\)/.test(gs));
  check("成功时 resolve 出 srt 路径", /\.ok[\s\S]{0,80}resolveDone\(/.test(gs));
  check("失败时 reject 带 Error", /rejectDone\(new Error/.test(gs));

  // 无论成功失败都要解绑，否则重复预览会叠加监听器。
  check("finally 里解绑完成事件监听", /finally\s*\{[\s\S]{0,160}unlisten\(\)/.test(gs));
}

// ─────────────────────────────────────────────────────────────
// [2] VideoPreview.vue：失败时也要收起进度条
// ─────────────────────────────────────────────────────────────
console.log("\n[2] VideoPreview.vue：失败路径清进度");
{
  const p = path.join(ROOT, "src", "components", "VideoPreview.vue");
  const src = stripComments(fs.readFileSync(p, "utf8"));
  const sa = fn(src, "startAsr") || "";

  check("startAsr 存在", !!sa);
  // 成功路径与 catch 分支各清一次进度：少一次都会让 asrBusy 卡住，
  // 静默阻断后续所有视频的自动生成。
  const clears = (sa.match(/asrProgress\.value\s*=\s*-1/g) || []).length;
  check("startAsr 里成功与失败两条路径都清 asrProgress", clears >= 2);
}

// ─────────────────────────────────────────────────────────────
// [3] VideoPreview.vue：识别完成后用 subtitle token 重新探测
// ─────────────────────────────────────────────────────────────
console.log("\n[3] 识别完成后重新探测字幕的 token 归属");
{
  const p = path.join(ROOT, "src", "components", "VideoPreview.vue");
  const src = stripComments(fs.readFileSync(p, "utf8"));
  const sa = fn(src, "startAsr") || "";

  check("startAsr 声明了独立的 asrToken 与 subtitleToken 两个参数",
    /function\s+startAsr\s*\(\s*asrToken\s*,\s*subtitleToken\s*[,)]/.test(sa));

  // 归属判断必须用 asrToken —— 换成 subtitleToken 会在识别期间换片时误落地。
  // 函数里有两处 lands（catch 分支 + 成功路径），只查「存在一处」会漏掉
  // 其中一处被改错，所以直接禁止 asrGate.lands 接 subtitleToken。
  check("识别归属判断用 asrGate.lands(asrToken)",
    /asrGate\.lands\(asrToken\)/.test(sa) && !/asrGate\.lands\(subtitleToken\)/.test(sa));

  // 核心 bug 点：识别完成后重新探测必须用 subtitleToken。若误用 asrToken，
  // detectSubtitles 里的 subtitleGate.lands(token) 第一关就 return，
  // 字幕文件写了却永不进轨道列表。
  check("重新探测字幕传的是 subtitleToken（不是 asrToken）",
    /detectSubtitles\(\s*subtitleToken\s*,/.test(sa));

  // 函数体内不应残留裸 token 参数（旧实现把它当 asrToken 又当 subtitleToken）。
  check("startAsr 函数体内没有裸 token 变量",
    !/\btoken\b/.test(sa.replace(/asrToken|subtitleToken/g, "")));

  // 调用点必须把两个 token 都传进去，且顺序正确。
  const call = src.match(/startAsr\(\s*asrToken\s*,\s*token\s*,/);
  check("loadVideo 调用 startAsr 时依次传 asrToken 与 subtitle token",
    !!call);
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
