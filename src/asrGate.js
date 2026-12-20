// 字幕自动生成的并发守卫。
//
// 病根与 `subtitleGate.js` 是同一个：识别是长任务（1 小时视频 CPU 上约
// 2 分钟），期间用户完全可能换到别的视频、关掉预览、或者再点一次别的
// 文件。识别完成时如果不做归属判断，结果就会落到不该落的地方 ——
// 最典型的是「视频 B 的预览里出现了视频 A 的字幕」。
//
// 判据是「意图身份」：每次 loadVideo() 领一个全新对象 token，只有 token
// 仍等于 current 的那次识别才允许把字幕加进轨道列表。用对象身份而不是
// 自增序号，是因为本项目里序号已经被反复证伪（`rerunSearch` 用
// `Date.now() % 1000000`，16.7 分钟循环一次；A→B→A 返程时第一个 A 的
// 序号也会被第三个请求作废）。
//
// **写文件不受 gate 约束。** 识别任务绑定的是具体文件路径，与当前预览
// 指向谁无关 —— 识别完就该把 .srt 落盘，那是这个视频的产物，即使用户
// 已经切走也不该丢弃。受约束的只有「把字幕加进当前预览的轨道列表」。

/**
 * 字幕生成的意图登记表。
 *
 * `begin()` 由每次 loadVideo() 调用（无条件调用，包括 isExternalOnly 的
 * 分支 —— 那些分支不识别字幕，但它们同样换了目的地，必须作废仍在飞的
 * 识别）。
 * `lands(token)` 在每个 await 之后复核。
 * `reset()` 在组件卸载时作废全部在飞识别。
 */
export function createAsrGate() {
  let current = null;
  return {
    begin() {
      // A fresh object per load: identity is the whole point, so two loads
      // can never collide the way two timestamps can.
      current = {};
      return current;
    },
    lands(token) {
      return !!token && token === current;
    },
    // Not the same as "the destination changed": unmounting doesn't navigate
    // anywhere, but nothing landing after unmount may touch the dead
    // component. Kept separate from ctxMenuGate.reset() for the same reason.
    reset() {
      current = null;
    },
  };
}

/**
 * 从字幕轨道列表里找与某个视频同名的轨道。
 *
 * 识别完成后要把新写好的 .srt 纳入轨道，但它此刻还不在 `subtitleTracks`
 * 里 —— 那份列表是字幕探测时扫目录得到的。所以这里只做匹配判断，
 * 真正的刷新靠重跑一次探测。
 *
 * @param {Array<{id: number, label: string}>} tracks 当前轨道列表
 * @param {string} base 视频去掉扩展名后的主干名
 * @returns {boolean} 是否已有同名轨道
 */
export function hasMatchingTrack(tracks, base) {
  const stem = String(base || "");
  if (!stem) return false;
  return (Array.isArray(tracks) ? tracks : []).some((t) => {
    const label = String(t?.label || "");
    // 与 subtitleCandidates 的匹配规则保持一致：词干相同，或词干 + "."
    // 开头（`movie.en.srt` 也算 `movie` 的字幕）。
    const labelStem = label.replace(/\.[^.]+$/, "");
    return labelStem === stem || labelStem.startsWith(stem + ".");
  });
}
