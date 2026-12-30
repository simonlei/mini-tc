// 变异测试：确认 scripts/asr-status-pending-check.mjs 的断言真的有分辨力。
// 直接 `node scripts/asr-status-pending-mutation.mjs` 跑。
//
// METHODOLOGY 的硬约束：
//   🚨 「0 FAIL」先证明变异真的注入了 —— 锚点出现次数不等于 1 时，文件没被
//      改、测试全绿被误读成「断言瞎」。所以每次注入后打印 anchor found 并
//      assert 恰好 1 处。
//   🚨 被测组必须读生产代码，否则变异后仍全绿。

import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const VUE = path.join(ROOT, "src", "components", "PluginSettingsDialog.vue");
const DL = path.join(ROOT, "src-tauri", "src", "asr", "download.rs");
const CMD = path.join(ROOT, "src-tauri", "src", "asr", "commands.rs");
const MOD = path.join(ROOT, "src-tauri", "src", "asr", "mod.rs");
const SUITE = path.join(ROOT, "scripts", "asr-status-pending-check.mjs");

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

console.log("== 变异：src/components/PluginSettingsDialog.vue（状态显示）==");

mutate(
  "refreshStatus 不再把 statusLoaded 置为 true（永远显示「检查中」）",
  VUE,
  "    statusLoaded.value = true;",
  "    // 不置位了"
);

mutate(
  "去掉「状态未知」分支（未查询时就显示「未下载」）",
  VUE,
  `            <!-- 状态未知（还在查） -->
            <div v-else-if="!statusLoaded" class="model-note">
              正在检查模型状态…
            </div>

`,
  ""
);

mutate(
  "状态文字不再区分「检查中」",
  VUE,
  `  if (!statusLoaded.value) return "检查中";
`,
  ""
);

console.log("== 变异：src-tauri/src/asr/download.rs（校验缓存）==");

mutate(
  "is_ready 命中记录时仍要重算哈希（缓存失效）",
  DL,
  `    if cached {
        return true;
    }`,
  `    if cached {
        let _ = sha256_file(&path);
        return true;
    }`
);

mutate(
  "记录失效条件去掉修改时间（文件被换过也察觉不到）",
  DL,
  "            && self.mtime == mtime\n",
  ""
);

mutate(
  "校验通过后不写回记录（下次还得重算）",
  DL,
  "    record_verified(spec, &path);\n    true\n}",
  "    true\n}"
);

console.log("== 变异：src-tauri/src/asr/commands.rs（平台判定）==");

mutate(
  "asr_supported 又去查模型状态（顺带哈希 239 MB）",
  CMD,
  "    super::supported()",
  "    model_status().supported"
);

console.log("== 变异：src-tauri/src/asr/mod.rs（主目录解析）==");

mutate(
  "models_root 自己读 HOME（与项目其它地方不一致）",
  MOD,
  `    crate::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".minitc")
        .join("models")`,
  `    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".minitc").join("models")`
);

console.log(`\n${caught} caught / ${equivalent} survived / ${failed} anchor-miss`);
process.exit(failed === 0 ? 0 : 1);
