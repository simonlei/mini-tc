// 验证「只自动展示与当前视频同名的字幕，绝不自动展示别家视频的字幕」。
// 直接 `node scripts/subtitle-autoselect-check.mjs` 跑。
//
// 背景（本次修的 bug）：
//   ASR 自动识别期间，当前视频还没有自己的 .srt。`detectSubtitles` 扫同目录时
//   会把别的视频的 .srt 作为未命中候选收进下拉框，旧代码
//   `if (t.matched || selectedTrackId.value === null) selectedTrackId.value = id`
//   在没有命中项时退而选中第一条未命中轨道 —— 于是画面上出现无关视频的字幕。
//
// 判据设计（沿用项目方法论）：
//   ① 纯逻辑用例必须 import 生产代码（autoSelectTrackId / subtitleCandidates）；
//   ② 配对照臂：旧规则在同一批场景上必须漏掉 ≥3 个；
//   ③ 静态断言钉住调用点（VideoPreview.vue 真的用了 autoSelectTrackId，且
//      轨道真的带 matched 标记），否则把调用删掉纯逻辑仍全绿。

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { autoSelectTrackId, subtitleCandidates } from "../src/subtitleGate.js";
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

// 对照臂：修复前的选轨规则。
function oldAutoSelect(tracks, previousId = null) {
  let selected = previousId;
  for (const t of tracks) {
    if (t.matched || selected === null) selected = t.id;
  }
  return selected;
}

const TRACKS = [
  { id: 1, label: "AAA.srt", matched: false },
  { id: 2, label: "b.srt", matched: false },
  { id: 3, label: "a.srt", matched: true },
  { id: 4, label: "a.en.srt", matched: true },
];
const UNMATCHED_ONLY = TRACKS.filter((t) => !t.matched);

console.log("\n[1] 对照臂：旧规则会把无关字幕铺到当前视频上（必须漏掉 ≥3 个）");
{
  const cases = [
    ["同目录有多条别家字幕", UNMATCHED_ONLY, null, 1],
    ["同目录仅一条别家字幕", [{ id: 9, label: "x.srt", matched: false }], null, 9],
    ["别家字幕带语言后缀 / 大写扩展名", [{ id: 4, label: "AAA.en.SRT", matched: false }], null, 4],
  ];
  for (const [name, tracks, prev, wrongId] of cases) {
    check(`对照臂·${name}：旧规则选中了别家字幕`, oldAutoSelect(tracks, prev) === wrongId);
    check(`生产实现·${name}：返回 null 不自动展示`, autoSelectTrackId(tracks, prev) === null);
  }
}

console.log("\n[2] autoSelectTrackId：命中优先，未命中绝不自动展示");
{
  check("有命中轨道 → 选第一条命中（而不是字典序最前的未命中）",
    autoSelectTrackId([UNMATCHED_ONLY[0], TRACKS[2], TRACKS[3]], null) === 3);
  check("命中项排在后面也照样选它",
    autoSelectTrackId(TRACKS, null) === 3);
  check("只有未命中轨道 → 返回 null（下拉框停在「无字幕」）",
    autoSelectTrackId(UNMATCHED_ONLY, null) === null);
  check("只有未命中轨道且此前手动选过其中一条 → 保留该选择",
    autoSelectTrackId(UNMATCHED_ONLY, 2) === 2);
  check("此前手动选的轨道已不在本批列表里 → 返回 null",
    autoSelectTrackId(UNMATCHED_ONLY, 99) === null);
  check("有命中轨道时，即使此前手动选了未命中轨道也切回本视频字幕",
    autoSelectTrackId(TRACKS, 1) === 3);
  check("空列表 → null", autoSelectTrackId([], 2) === null);
  check("非数组 → null，不抛", autoSelectTrackId(null, 2) === null);
  check("脏条目不抛", autoSelectTrackId([null, undefined, { id: 7, matched: true }], null) === 7);
  check("未显式传 previousId → 默认 null", autoSelectTrackId(UNMATCHED_ONLY) === null);
}

console.log("\n[3] 与 subtitleCandidates 的 matched 判定联动");
{
  // 视频 a.mp4 还没有 a.srt（正在识别中）→ 目录里只有别家的 AAA.srt / b.srt。
  const entries = [
    { name: "AAA.srt", is_dir: false, path: "D:\\v\\AAA.srt" },
    { name: "b.srt", is_dir: false, path: "D:\\v\\b.srt" },
  ];
  const candidates = subtitleCandidates(entries, "a", ["srt", "vtt", "ass", "ssa"]);
  const tracks = candidates.map((c, i) => ({ id: i + 1, label: c.name, matched: c.matched }));

  check("识别中（无同名 .srt）→ 一条都不自动展示",
    autoSelectTrackId(tracks, null) === null);
  check("别家字幕仍在轨道列表里，可供手动选择",
    tracks.length === 2 && tracks.every((t) => !t.matched));

  // 识别完成，a.srt 落盘后重跑探测。
  const after = subtitleCandidates(
    [...entries, { name: "a.srt", is_dir: false, path: "D:\\v\\a.srt" }],
    "a",
    ["srt"]
  );
  const afterTracks = after.map((c, i) => ({ id: i + 10, label: c.name, matched: c.matched }));
  const picked = afterTracks.find((t) => t.id === autoSelectTrackId(afterTracks, null));
  check("识别完成后重跑探测 → 自动切到刚生成的同名 a.srt",
    picked?.label === "a.srt" && picked?.matched === true);
}

console.log("\n[4] 静态断言：VideoPreview.vue 真的接上了");
{
  const src = stripComments(fs.readFileSync(
    path.join(ROOT, "src", "components", "VideoPreview.vue"), "utf8"
  ));
  const dsAt = src.indexOf("async function detectSubtitles");
  let ds = "";
  if (dsAt >= 0) {
    const open = src.indexOf("{", dsAt);
    let depth = 0;
    for (let j = open; j < src.length; j++) {
      if (src[j] === "{") depth++;
      else if (src[j] === "}") {
        depth--;
        if (depth === 0) { ds = src.slice(dsAt, j + 1); break; }
      }
    }
  }

  check("detectSubtitles 块抽到了", ds.length > 0);
  check("从 subtitleGate.js 导入 autoSelectTrackId",
    /import\s*\{[^}]*autoSelectTrackId[^}]*\}\s*from\s*["']\.\.\/subtitleGate\.js["']/.test(src));
  check("detectSubtitles 调用 autoSelectTrackId", /autoSelectTrackId\s*\(/.test(ds));
  check("提交轨道后设置 selectedTrackId",
    ds.indexOf("subtitleTracks.value = tracks") < ds.indexOf("selectedTrackId.value ="));
  check("轨道对象带上 matched 标记", /matched:\s*t\.matched/.test(ds));
  check("不再有「selectedTrackId === null 就自动选第一条」的回落分支",
    !/selectedTrackId\.value\s*===\s*null/.test(ds));
  check("autoSelectTrackId 调用在守卫复核之后",
    ds.indexOf("if (!subtitleGate.lands(token)) return;") < ds.indexOf("autoSelectTrackId("));
}

console.log(`\n${passed} passed / ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
