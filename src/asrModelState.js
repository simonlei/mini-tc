// 语音识别模型的状态判定。
//
// 单独成模块是为了让「模型已就绪时不再下载」这个判定**只有一份实现**，
// 前端与判据脚本共用（脚本直接 import 生产代码，否则「改实现不改测试」
// 照样全绿）。

/**
 * 决定「这次要不要真的下载模型」。
 *
 * 背景：这个判定曾经漏掉，导致插件设置里打开「启用语音识别」开关时，
 * 即使模型早就下载好了，界面仍然显示「下载中 0%」并且停在那里 ——
 * 因为后端在已就绪时是秒回（同步发 `download-done` 事件），不会发进度
 * 事件，前端的「下载中」标记没人收。
 *
 * @param {boolean|undefined|null} installed 模型是否已就绪
 * @returns {boolean} true 表示应当发起下载
 */
export function shouldStartDownload(installed) {
  // 只有明确知道「已就绪」才跳过。状态未知（undefined / null）时照常
  // 下载 —— 让后端去报真实的错误，比在这里猜要可靠。
  return installed !== true;
}
