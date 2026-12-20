import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// ── 语音识别（字幕自动生成）──
//
// 模型在运行时下载到 ~/.minitc/models/，不进安装包。启用开关一打开就
// 开始下载，进度通过 `asr://download-progress` 事件回传。

/// 该平台是否支持语音识别。非支持平台前端不显示入口。
export async function asrSupported() {
  return invoke("asr_supported");
}

/// 模型状态：是否已就绪、每个文件的状态、模型根目录。
export async function asrModelStatus() {
  return invoke("asr_model_status");
}

/// 开始下载模型。已在后台任务执行，进度走 `asr://download-progress` 事件。
export async function downloadAsrModel() {
  return invoke("download_asr_model");
}

/// 删除已下载的模型。
export async function deleteAsrModel() {
  return invoke("delete_asr_model");
}

/// 识别一个视频并生成同名 .srt。进度走 `asr://recognition-progress` 事件。
///
/// 后端 `generate_subtitle` 只是**启动**后台识别线程、随即返回；真正的结束
/// 由 `asr://recognition-done` 事件通知（见 asr/commands.rs）。所以这里返回的
/// Promise 必须等那个事件 —— 直接把 invoke 的结果交出去，`await` 会在字幕还没
/// 写出时就 resolve，调用方随即便去探测字幕，自然探测不到；识别失败的原因
/// 也同样无人接收。
///
/// 成功时 resolve 出 srt 路径；被取消时 resolve(null)（不算错误）；其余失败
/// reject 一个带后端原因的 Error。
export async function generateSubtitle(path) {
  let resolveDone;
  let rejectDone;
  const done = new Promise((resolve, reject) => {
    resolveDone = resolve;
    rejectDone = reject;
  });

  // 先订阅再启动：识别跑在后端独立线程里，先订阅才不会漏掉完成事件。
  // 后端同一时刻只允许一个识别任务（RECOGNITION_RUNNING），所以收到的 done
  // 必然对应这次调用。
  const unlisten = await listen("asr://recognition-done", (evt) => {
    const p = evt.payload || {};
    if (p.cancelled) resolveDone(null);
    else if (p.ok) resolveDone(p.srt_path || null);
    else rejectDone(new Error(p.error || "字幕识别失败"));
  });

  try {
    await invoke("generate_subtitle", { path });
    return await done;
  } finally {
    // 成功、失败、被后端拒绝（如已有任务在跑）都要解绑，避免监听器叠加。
    unlisten();
  }
}

/// 取消正在进行的识别。
export async function cancelSubtitleGeneration() {
  return invoke("cancel_subtitle_generation");
}
