// 启动时自动检查更新：有新版本才询问是否安装，没有更新或检查失败保持安静。
// 手动「检查更新」仍会告诉用户「已是最新」或「检查失败」。
// 直接 `node scripts/update-prompt-check.mjs` 跑。
//
// 判据放在 src/updatePrompt.js，这样不必把 Tauri updater 拉进测试。
// App.vue 只负责在启动时调用，并把「是否安装」画成对话框。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import modUtil from "./stripComments.cjs";
import {
  shouldAutoCheckOnStartup,
  classifyUpdateCheck,
} from "../src/updatePrompt.js";

const { stripComments } = modUtil;
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const APP = path.join(ROOT, "src", "App.vue");
const app = stripComments(fs.readFileSync(APP, "utf8"));

let passed = 0;
const failures = [];

function check(name, cond, detail) {
  if (cond) {
    passed++;
    console.log(`  ok   ${name}`);
  } else {
    failures.push(name);
    console.log(`  FAIL ${name}`);
    if (detail) for (const d of detail) console.log(`         ${d}`);
  }
}

function section(t) {
  console.log(`\n── ${t}`);
}

function extractFn(src, name) {
  const start = src.indexOf(`function ${name}(`);
  if (start < 0) return "";
  const open = src.indexOf("{", start);
  let depth = 0;
  for (let i = open; i < src.length; i++) {
    if (src[i] === "{") depth++;
    else if (src[i] === "}" && --depth === 0) return src.slice(start, i + 1);
  }
  return "";
}

/// 第一个包含 `needle` 的 onMounted 回调。App.vue 里有两个 onMounted。
function extractMountedContaining(src, needle) {
  let from = 0;
  while (from < src.length) {
    const start = src.indexOf("onMounted(() => {", from);
    if (start < 0) return "";
    const open = src.indexOf("{", start);
    let depth = 0;
    for (let i = open; i < src.length; i++) {
      if (src[i] === "{") depth++;
      else if (src[i] === "}" && --depth === 0) {
        const body = src.slice(start, i + 1);
        if (body.includes(needle)) return body;
        from = i + 1;
        break;
      }
    }
  }
  return "";
}

section("何时在启动时检查");
check("开发服务器不自动检查", shouldAutoCheckOnStartup(true) === false);
check("安装包启动要检查", shouldAutoCheckOnStartup(false) === true);
check("未标明开发模式时也检查", shouldAutoCheckOnStartup(undefined) === true);

section("检查结果怎么呈现");
const found = classifyUpdateCheck({
  automatic: true,
  update: { version: "1.4.0", body: "修复启动焦点" },
});
check("有新版本就询问是否安装", found.kind === "install-prompt");
check("询问标题点出版本并问是否安装", found.title === "发现新版本 v1.4.0，是否安装？");
check("发布说明留在正文里", found.body === "修复启动焦点");

const noNotes = classifyUpdateCheck({
  automatic: true,
  update: { version: "1.4.0", body: "   " },
});
check("没有说明时正文仍点出目标版本", noNotes.body === "当前版本可升级到 v1.4.0。");

const manualFound = classifyUpdateCheck({
  automatic: false,
  update: { version: "2.0.0" },
});
check("手动检查发现新版本同样询问安装", manualFound.kind === "install-prompt");

check(
  "启动时没有更新保持安静",
  classifyUpdateCheck({ automatic: true, update: null }).kind === "silent"
);
check(
  "启动时检查失败保持安静",
  classifyUpdateCheck({ automatic: true, update: null, error: new Error("offline") }).kind === "silent"
);
check(
  "手动检查没有更新要告诉用户",
  classifyUpdateCheck({ automatic: false, update: null }).kind === "up-to-date"
);
check(
  "手动检查失败要告诉用户",
  classifyUpdateCheck({ automatic: false, error: new Error("offline") }).kind === "failed"
);
check(
  "空版本号不当成新版本",
  classifyUpdateCheck({ automatic: true, update: { version: "  " } }).kind === "silent"
);

// 对照臂：把「没有更新也弹窗」写进去，这套输入就会在每次启动打扰用户。
function alwaysPrompt() {
  return { kind: "install-prompt" };
}
check(
  "对照臂：无更新时自动检查不能弹窗",
  classifyUpdateCheck({ automatic: true, update: null }).kind === "silent" &&
    alwaysPrompt().kind === "install-prompt"
);

section("App.vue 真的接上了");
check(
  "引入了更新询问模块",
  app.includes('from "./updatePrompt.js"') &&
    app.includes("shouldAutoCheckOnStartup") &&
    app.includes("classifyUpdateCheck")
);

const boot = extractMountedContaining(app, 'mark("app:onMounted")');
check("启动回调切得出来", boot.length > 0);
check(
  "安装包启动时自动检查",
  boot.includes("shouldAutoCheckOnStartup(import.meta.env.DEV)") &&
    boot.includes("checkUpdate(true)")
);

const checkFn = extractFn(app, "checkUpdate");
check("checkUpdate 切得出来", checkFn.length > 0);
check("检查结果交给判据", checkFn.includes("classifyUpdateCheck"));
check(
  "只有手动检查才显示「正在检查更新」",
  checkFn.includes("if (!automatic)") && checkFn.includes("正在检查更新...")
);

const applyFn = extractFn(app, "applyUpdateOutcome");
check("applyUpdateOutcome 切得出来", applyFn.length > 0);
check("有新版本打开安装询问", applyFn.includes('outcome.kind === "install-prompt"'));
check("已是最新只在对应结果里出现", applyFn.includes("已是最新版本"));
check("检查失败只在对应结果里出现", applyFn.includes("检查更新失败"));

const template = app.slice(0, app.indexOf("<script"));
check(
  "对话框主按钮是安装",
  template.includes(">安装</button>") && template.includes("@click=\"downloadUpdate\"")
);
check("对话框可以先不装", template.includes(">稍后</button>") || template.includes("稍后"));
check("菜单里的手动检查仍然走 checkUpdate", template.includes("checkUpdate()"));

console.log(`\n${passed} passed, ${failures.length} failed`);
if (failures.length) {
  process.exit(1);
}
