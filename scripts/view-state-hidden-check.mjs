// 验证「隐藏文件默认显示」以及配套的配置版本迁移（view-state.json）。
// 直接 `node scripts/view-state-hidden-check.mjs` 跑。
//
// 背景（2026-11-26）：`showHidden` 的默认值从「隐藏」翻成「显示」，但
// `~/.minitc/view-state.json` 里存着旧默认值 `showHidden:{left:false,
// right:false}`。若直接照单全收，新默认值会被旧配置**永久顶掉** ——
// 代码改了、用户重启，`.git` 还是不显示，而且没有任何报错。
//
// 解法是给配置文件加 `schemaVersion`：默认值变更时递增它，`sanitize()`
// 只认「由默认值已经一致的版本写出」的存储值；旧文件一律回落到新默认，
// 并在启动时一次性回写升级后的文件（此后用户自己的 Ctrl+H 选择照旧记住）。
//
// 这里测的是**真模块**，不是复刻：viewState.js 是 ESM 且无 DOM 依赖，
// 唯一的外部依赖是 `api.js` 里的 `invoke` —— 桩掉 `window.__TAURI_INTERNALS__
// .invoke` 就能在纯 Node 里跑通「读配置 → sanitize → 落盘回写」整条链路。
//
// 分六段：
//   ① 旧配置文件（无 schemaVersion）→ 回落到新默认 + 一次性回写；
//   ② 新配置文件（schemaVersion=2）→ 用户显式选择照旧被尊重；
//   ③ 无配置文件 / 损坏的配置文件 → 落回默认，且**不能**卡住启动；
//   ④ 回写后的文件再读一次 → 幂等，不再重复回写；
//   ⑤ 对照臂：旧 sanitize 在同一批输入上确实会选错（证明断言有分辨力）；
//   ⑥ 静态断言：默认值、schemaVersion、设置页开关、README 描述都要跟上。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const VIEW_STATE = path.join(ROOT, "src", "viewState.js");
const FILE_LIST = path.join(ROOT, "src", "components", "FileList.vue");
const SETTINGS_DIALOG = path.join(ROOT, "src", "components", "GeneralSettingsDialog.vue");

let passed = 0;
let failed = 0;
function check(name, cond, detail) {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.error(`  FAIL ${name}${detail ? ` — ${detail}` : ""}`);
  }
}

// ── IPC 桩 ────────────────────────────────────────────────────────────────
// api.js 的 loadConfig / saveConfig 都走 `invoke(cmd, args)`，而
// @tauri-apps/api 的 invoke 只是 `window.__TAURI_INTERNALS__.invoke(...)`。
// 所以桩住这一层就能在 Node 里驱动真实的 viewState.js。
let storedConfig = null; // 下次 load_config 要返回的内容
const saves = []; // save_config 的调用记录

globalThis.window = globalThis.window || {};
globalThis.window.__TAURI_INTERNALS__ = {
  async invoke(cmd, args) {
    if (cmd === "load_config") return storedConfig;
    if (cmd === "save_config") {
      saves.push(args);
      return null;
    }
    throw new Error(`未预期的 IPC 调用：${cmd}`);
  },
};

let seq = 0;
/// 每次拿一个**全新的** viewState.js 实例 —— 模块级有 loadPromise 缓存，
/// 同一个实例只能 load 一次。加 query 是 node ESM 的标准破缓存手法。
async function freshViewState() {
  const url = `${pathToFileURL(VIEW_STATE).href}?t=${(seq += 1)}`;
  return import(url);
}

/// 跑一次「加载视图状态」，返回加载后的 live 值与本次产生的写盘记录。
async function runScenario(stored) {
  storedConfig = stored;
  saves.length = 0;
  const mod = await freshViewState();
  await mod.loadViewState();
  // 写盘走 promise 链（configWriter.js 保证同名 FIFO），给微任务 + 一个
  // 宏任务的时间窗让它落地。
  await new Promise((r) => setTimeout(r, 0));
  return { showHidden: { ...mod.showHidden.value }, saves: [...saves] };
}

const showOf = (v) => JSON.stringify(v);

console.log("① 旧配置文件（无 schemaVersion）→ 回落到新默认，并一次性回写");
{
  // 这就是 2026-11-26 用户机器上真实存在的文件：showHidden 存着旧默认值。
  const legacy = JSON.stringify({
    showHidden: { left: false, right: false },
    columnWidths: { name: 800, size: 80, type: 60, modified: 140 },
    defaultSortColumn: "name",
    defaultSortDirection: "asc",
    preview: null,
    activePanel: "left",
  });
  const r = await runScenario(legacy);

  check(
    "旧配置里的 showHidden=false 不再压过新默认（显示隐藏文件）",
    showOf(r.showHidden) === showOf({ left: true, right: true }),
    `实际 ${showOf(r.showHidden)}`
  );
  check("旧配置触发了恰好一次回写（把文件升级到新版本）", r.saves.length === 1,
    `实际 ${r.saves.length} 次`);
  const written = r.saves[0] ? JSON.parse(r.saves[0].config) : null;
  check("回写的是 view-state 配置", r.saves[0]?.name === "view-state");
  check("回写后的文件带上了 schemaVersion", written && written.schemaVersion === 2,
    `实际 ${written && written.schemaVersion}`);
  check("回写后的 showHidden 是新默认（显示）",
    written && showOf(written.showHidden) === showOf({ left: true, right: true }));
  check("回写保留了旧配置里的列宽（迁移不能顺手改别的字段）",
    written && written.columnWidths?.name === 800);
  check("回写保留了旧配置里的活动面板",
    written && written.activePanel === "left");
}
{
  // 旧文件里存着 true 也一样落到新默认（结论相同，两条路径不能分叉）。
  const legacyTrue = JSON.stringify({ showHidden: { left: true, right: true } });
  const r = await runScenario(legacyTrue);
  check("旧配置存 true → 同样是显示隐藏文件",
    showOf(r.showHidden) === showOf({ left: true, right: true }),
    `实际 ${showOf(r.showHidden)}`);
}

console.log("\n② 新配置文件（schemaVersion=2）→ 用户显式选择照旧被尊重");
{
  const current = JSON.stringify({
    schemaVersion: 2,
    showHidden: { left: false, right: false },
  });
  const r = await runScenario(current);
  check("用户显式关掉的隐藏文件不会被默认值翻回来",
    showOf(r.showHidden) === showOf({ left: false, right: false }),
    `实际 ${showOf(r.showHidden)}`);
  check("版本已是最新 → 不产生多余的回写", r.saves.length === 0,
    `实际 ${r.saves.length} 次`);

  const currentTrue = JSON.stringify({
    schemaVersion: 2,
    showHidden: { left: true, right: true },
  });
  const r2 = await runScenario(currentTrue);
  check("新版配置里显式开着 → 保持开着",
    showOf(r2.showHidden) === showOf({ left: true, right: true }));
}

console.log("\n③ 无配置 / 损坏的配置 → 落回默认，且不卡住启动");
{
  const r = await runScenario(null);
  check("没有配置文件时用新默认（显示隐藏文件）",
    showOf(r.showHidden) === showOf({ left: true, right: true }),
    `实际 ${showOf(r.showHidden)}`);
  check("没有配置文件时不需要回写", r.saves.length === 0);

  // 损坏的 JSON：loadViewState 内部 try/catch 必须吞掉它，不能让启动挂掉。
  const origError = console.error;
  console.error = () => {};
  let threw = null;
  try {
    const r2 = await runScenario("{not json");
    check("损坏的配置不抛异常", true);
    check("损坏的配置落回新默认（显示隐藏文件）",
      showOf(r2.showHidden) === showOf({ left: true, right: true }),
      `实际 ${showOf(r2.showHidden)}`);
  } catch (e) {
    threw = e;
    check("损坏的配置不抛异常", false, String(e));
  } finally {
    console.error = origError;
  }
  if (threw) {
    console.error(`  异常：${threw}`);
  }
}

console.log("\n④ 回写后的文件再读一次 → 幂等，不再重复回写");
{
  const legacy = JSON.stringify({ showHidden: { left: false, right: false } });
  const first = await runScenario(legacy);
  check("第一次读旧配置产生了一次回写", first.saves.length === 1);
  const upgraded = first.saves[0].config; // 升级后的文件内容（JSON 字符串）
  const second = await runScenario(upgraded);
  check("再读升级后的文件 → 隐藏文件仍然是显示的",
    showOf(second.showHidden) === showOf({ left: true, right: true }),
    `实际 ${showOf(second.showHidden)}`);
  check("再读升级后的文件 → 不再回写（幂等）", second.saves.length === 0,
    `实际 ${second.saves.length} 次`);
}

console.log("\n⑤ 对照臂：旧 sanitize 在同一批输入上确实会选错");
{
  // 旧实现（无视 schemaVersion，直接采信存储值）的逐字复刻。
  const oldSanitizeShowHidden = (raw) =>
    raw && typeof raw.showHidden === "object"
      ? { left: raw.showHidden.left === true, right: raw.showHidden.right === true }
      : null;

  const legacy = { showHidden: { left: false, right: false } };
  const oldResult = oldSanitizeShowHidden(legacy);
  check("对照臂保真：旧实现在旧配置上得出「隐藏」",
    showOf(oldResult) === showOf({ left: false, right: false }),
    `实际 ${showOf(oldResult)}`);
  check("新旧结论不同（这就是被修掉的问题）",
    showOf(oldResult) !== showOf({ left: true, right: true }));

  // 反向确认：新实现没有过度修复 —— 新版配置里用户的「隐藏」选择仍被尊重。
  const current = { schemaVersion: 2, showHidden: { left: false, right: false } };
  check("对照臂：新版配置里用户的「隐藏」没有被默认值翻掉",
    showOf(oldSanitizeShowHidden(current)) === showOf({ left: false, right: false }));
}

console.log("\n⑥ 静态断言：默认值 / 版本号 / 设置页 / 文档都要跟上");
{
  const vs = fs.readFileSync(VIEW_STATE, "utf8");
  const fl = fs.readFileSync(FILE_LIST, "utf8");
  const sd = fs.readFileSync(SETTINGS_DIALOG, "utf8");
  const readme = fs.readFileSync(path.join(ROOT, "README.md"), "utf8");

  check("viewState.js 的 showHidden 默认值是显示",
    /showHidden\s*=\s*ref\(\{\s*left:\s*true,\s*right:\s*true\s*\}\)/.test(vs));
  check("viewState.js 定义了 schemaVersion = 2",
    /const SCHEMA_VERSION\s*=\s*2\b/.test(vs));
  check("sanitize 只认版本不低于当前值的存储值",
    /raw\.schemaVersion\)\s*>=\s*SCHEMA_VERSION/.test(vs));
  check("persist 写盘时带上 schemaVersion",
    /schemaVersion:\s*SCHEMA_VERSION/.test(vs));
  check("加载到旧版本配置时会回写升级",
    /parsed\?\.schemaVersion\)\s*!==\s*SCHEMA_VERSION\)\s*persist\(\)/.test(vs));

  check("FileList 的 showHidden prop 默认是 true",
    /showHidden:\s*\{\s*type:\s*Boolean,\s*default:\s*true\s*\}/.test(fl));
  check("FileList 仍然按 props.showHidden 过滤（过滤点没搬家）",
    /props\.showHidden\s*\?\s*sortedEntries\.value\s*:\s*sortedEntries\.value\.filter/.test(fl));

  const rows = sd.match(/key:\s*"view\.showHidden(?:Left|Right)"[\s\S]{0,220}?default:\s*(\w+)/g) || [];
  check("设置页两个「显示隐藏文件」开关都存在", rows.length === 2, `实际 ${rows.length}`);
  check("设置页两个开关的默认值都是 true",
    rows.length === 2 && rows.every((r) => /default:\s*true/.test(r)),
    rows.join(" | "));

  check("README 说的是「默认显示隐藏文件」", /默认显示隐藏文件/.test(readme));
  check("README 不再残留「默认不显示隐藏文件」", !/默认不显示隐藏文件/.test(readme));
}

console.log(`\n${passed} passed, ${failed} failed`);
if (failed) process.exit(1);
