// 验证「模型状态未知时不得显示成未下载」这组行为。
// 直接 `node scripts/asr-status-pending-check.mjs` 跑。
//
// 背景（用户实际遇到的 bug）：
//   插件设置里打开「启用语音识别」，每次都提示要下载。
//
// 根因有两层：
//   ① 前端把「还没查状态」等同于「没下载」。状态查询要读 239 MB 的模型
//      文件（算 SHA-256），这段时间里界面显示「模型尚未下载…立即下载」，
//      用户以为模型不见了，于是点下载 —— 于是真的开始下载。
//   ② 后端每次状态查询都重算 239 MB 的 SHA-256（debug 构建实测 3.3 秒），
//      把上面那个窗口拉得很长。`asr_supported` 这种纯平台判定更荒唐 ——
//      它也顺带把模型哈希了一遍。
//
// 判据设计：
//   ① 静态断言钉住调用点 —— 把状态缓存删掉，纯逻辑测试仍然全绿；
//   ② 断言前端「未下载」分支必须在状态已知之后才可能出现；
//   ③ 断言后端的状态查询走缓存，而不是每次重算哈希。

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

/**
 * 从源码里截出一个函数体。
 *
 * 要同时认这些写法：
 *   `fn name(`        —— Rust
 *   `pub fn name(`    —— Rust
 *   `function name(`  —— JS
 *   `async function name(` —— JS（Vue 组件里的异步函数都是这个写法）
 *
 * @param {string} src
 * @param {string} name
 */
function fn(src, name) {
  // 用「标识符 + (」定位，避免 `fn` 匹配到 `pub fn` 里的那个片段时截断。
  const re = new RegExp(
    `(?:pub\\s+)?fn\\s+${name}\\s*\\(|(?:async\\s+)?function\\s+${name}\\s*\\(`,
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
// [1] 前端：状态未知 ≠ 未下载
// ─────────────────────────────────────────────────────────────
console.log("\n[1] PluginSettingsDialog.vue 的状态显示");
{
  const p = path.join(ROOT, "src", "components", "PluginSettingsDialog.vue");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  check("定义了 statusLoaded", /const\s+statusLoaded\s*=\s*ref\(/.test(src));

  // refreshStatus 必须在查询结束后（无论成功失败）标记状态已知。
  const rs = fn(src, "refreshStatus") || "";
  check("refreshStatus 存在", !!rs);
  check(
    "refreshStatus 在 finally 里把 statusLoaded 置为 true",
    /finally\s*\{[^}]*statusLoaded\.value\s*=\s*true;/.test(rs)
  );

  // 「未下载」分支（带「立即下载」按钮的那个）必须排在 !statusLoaded 之后。
  const pendingAt = src.indexOf('v-else-if="!statusLoaded"');
  const notDownloadedAt = src.indexOf("模型尚未下载");
  check("模板里有「状态未知」分支", pendingAt >= 0);
  check(
    "「未下载」分支排在「状态未知」分支之后 —— 否则未查询时就会显示「立即下载」",
    pendingAt >= 0 && notDownloadedAt > pendingAt
  );
  check(
    "「未下载」分支明确带 statusLoaded 守卫",
    /v-else-if="!statusLoaded"[\s\S]{0,400}?模型尚未下载/.test(src)
  );

  // 状态文字也要区分「检查中」。
  check("状态文字区分「检查中」", /return\s+"检查中";/.test(src));

  // onMounted 必须先查状态（否则 statusLoaded 永远为 false）。
  // Vue 的生命周期钩子是箭头函数，不是 `function onMounted(...)`，
  // 所以单独截「onMounted( 到配对的右花括号」。
  const omAt = src.indexOf("onMounted(");
  check("onMounted 存在", omAt >= 0);
  let om = "";
  if (omAt >= 0) {
    let depth = 0;
    let started = false;
    for (let j = omAt; j < src.length; j++) {
      if (src[j] === "{") {
        depth++;
        started = true;
      } else if (src[j] === "}") {
        depth--;
        if (started && depth === 0) {
          om = src.slice(omAt, j + 1);
          break;
        }
      }
    }
  }
  check("onMounted 会查一次模型状态", om.includes("refreshStatus()"));
}

// ─────────────────────────────────────────────────────────────
// [2] 前端：开关打开时的下载前置检查仍在
// ─────────────────────────────────────────────────────────────
console.log("\n[2] 开关的下载前置检查");
{
  const p = path.join(ROOT, "src", "components", "PluginSettingsDialog.vue");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  const sd = fn(src, "startDownload") || "";
  check("startDownload 存在", !!sd);
  check(
    "startDownload 仍先查状态再决定是否下载",
    /asrModelStatus\(\)/.test(sd) && /shouldStartDownload\(/.test(sd)
  );
  const statusAt = sd.indexOf("asrModelStatus()");
  const flagAt = sd.indexOf("downloading.value = true");
  check(
    "状态查询在标记「下载中」之前",
    statusAt >= 0 && flagAt >= 0 && statusAt < flagAt
  );
}

// ─────────────────────────────────────────────────────────────
// [3] 后端：状态查询走缓存，不每次重算哈希
// ─────────────────────────────────────────────────────────────
console.log("\n[3] 后端的状态查询不重算哈希");
{
  const p = path.join(ROOT, "src-tauri", "src", "asr", "download.rs");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  const ir = fn(src, "is_ready") || "";
  check("is_ready 存在", !!ir);
  check(
    "is_ready 先看校验记录，命中就不重新哈希",
    /with_verified\(/.test(ir) && /v\.matches\(/.test(ir)
  );
  check(
    "is_ready 记录命中时直接返回，不调用 sha256_file",
    /if\s+cached\s*\{\s*return\s+true;/.test(ir)
  );
  check(
    "is_ready 哈希校验通过后写回记录",
    /record_verified\(spec,\s*&path\)/.test(ir)
  );

  // 记录以「大小 + 修改时间」为键 —— 内容变了必须能被察觉。
  check("校验记录包含大小", /size:\s*u64/.test(src));
  check("校验记录包含修改时间", /mtime:\s*Option<u128>/.test(src));
  // 只要求两个字段都参与核对，不钉死 && 的书写顺序：
  // 实现把 mtime 写在 size 之前，还多了 is_some() 前置，语义等价。
  const mt = fn(src, "matches") || "";
  check("matches 存在", !!mt);
  check(
    "记录失效条件同时核对大小和修改时间（与书写顺序无关）",
    /\bself\.size\s*==\s*size\b/.test(mt) && /\bself\.mtime\s*==\s*mtime\b/.test(mt)
  );
}

// ─────────────────────────────────────────────────────────────
// [4] 后端：纯平台判定不碰模型文件
// ─────────────────────────────────────────────────────────────
console.log("\n[4] asr_supported 是纯平台判定");
{
  const p = path.join(ROOT, "src-tauri", "src", "asr", "commands.rs");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  const as = fn(src, "asr_supported") || "";
  check("asr_supported 存在", !!as);
  check(
    "asr_supported 不调用 model_status（否则会顺带哈希 239 MB 模型）",
    !!as && !/model_status\(\)/.test(as)
  );
  check("asr_supported 用平台判定函数", /super::supported\(\)/.test(as));
}

// ─────────────────────────────────────────────────────────────
// [5] 后端：模型目录与其它配置同源
// ─────────────────────────────────────────────────────────────
console.log("\n[5] 模型目录与项目其它配置同一个主目录");
{
  const p = path.join(ROOT, "src-tauri", "src", "asr", "mod.rs");
  const src = stripComments(fs.readFileSync(p, "utf8"));

  const mr = fn(src, "models_root") || "";
  check("models_root 存在", !!mr);
  check(
    "models_root 用项目统一的 home_dir()，不自己读 HOME/USERPROFILE",
    /crate::home_dir\(\)/.test(mr) && !/env::var/.test(mr)
  );
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
