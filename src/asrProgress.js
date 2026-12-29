// 字幕识别进度的显示口径（VideoPreview.vue 与判据脚本共用）。
//
// 后端把识别拆成 extract（解码/重采样整条音轨）→ model（加载 ~239 MB 模型）→
// recognize（VAD + SenseVoice）三段，前两段没有「音频已处理秒数」可用，percent
// 只能报 0。前端不能只显示一个静止的「0%」，否则长视频上看起来像卡死。

/** 阶段码 → 界面文字。未知阶段一律按「正在识别字幕…」处理。 */
export function asrStageLabelOf(stage) {
  if (stage === "extract") return "正在提取音轨…";
  if (stage === "model") return "正在加载识别模型…";
  return "正在识别字幕…";
}

/**
 * 百分比文字。0（含尚未拿到有效时长）返回空串，由界面的流动亮带表达「进行中」；
 * 10% 以下保留一位小数，让一小时的视频在最初几十秒也能看到数字在涨。
 */
export function formatAsrPercent(percent) {
  const p = Number(percent);
  if (!Number.isFinite(p) || p <= 0) return "";
  return `${p < 10 ? p.toFixed(1) : p.toFixed(0)}%`;
}

/**
 * 判断一条全局 `asr://recognition-progress` 事件是否属于当前预览的文件。
 *
 * 后端同一时刻只跑一个识别，且用户切走后旧识别仍会跑完并落盘 .srt；它的
 * 进度事件是全局广播的，不按归属过滤就会把上一个视频的阶段与百分比铺到
 * 当前视频上。优先用完整路径精确匹配（兼容只有文件名的旧 payload），再要求
 * 后端当前占用的正是这个文件，防止完成事件之后迟到的进度重新点亮进度条。
 */
export function asrProgressBelongs(payload, currentPath, currentName, runningFor) {
  const p = payload || {};
  if (!currentPath) return false;
  const byPath = p.path
    ? p.path === currentPath
    : (p.file ? p.file === currentName : true);
  return byPath && runningFor === currentPath;
}
