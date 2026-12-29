//! Windows 上的真实实现。
//!
//! 这一层是唯一接触 sherpa-onnx / symphonia 的地方，所以非 Windows 平台
//! 可以在不引入这些依赖的前提下编译（见 `super::platform` 的 stub 分支）。

use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::audio;
use super::download;
use super::recognize;
use super::ModelFileStatus;
use super::ModelStatus;
use super::RecognizeError;

/// 识别一个视频，产出 `.srt`。
///
/// 返回写出的字幕文件路径。同名 `.srt` 已存在时直接返回该路径（不覆盖用户
/// 文件）—— 前端的「已存在同名字幕则跳过」判断也在同一层生效。
///
/// `cancel` 在识别循环里检查；`progress` 回调参数是「已处理秒数」「音频总时长」
/// 与当前阶段（`extract` / `model` / `recognize`），让前端在长耗时的解码与模型
/// 加载阶段也能给出反馈，而不是一直卡在 0%。
pub fn generate_subtitle(
    video_path: &str,
    cancel: &AtomicBool,
    progress: impl Fn(f64, f64, &str),
) -> Result<String, RecognizeError> {
    let video = Path::new(video_path);
    if !video.exists() {
        return Err(RecognizeError::Failed(format!("文件不存在：{video_path}")));
    }

    let srt = recognize::srt_path_for(video);
    if srt.exists() {
        return Ok(srt.to_string_lossy().to_string());
    }

    if !download::all_ready() {
        return Err(RecognizeError::Failed("语音识别模型尚未下载完成".into()));
    }

    // 音轨解码 + 重采样可能持续几十秒到几分钟，先报一次阶段，前端不再停在一个死 0%。
    progress(0.0, 0.0, "extract");
    let audio = audio::extract(video)?;
    if audio.samples.is_empty() {
        return Err(RecognizeError::Failed("该视频没有可识别的音轨".into()));
    }

    // 紧接其后的 get_engine() 首次要加载 ~239 MB 的 ONNX 模型，同样可能很慢。
    let duration = audio.duration_secs;
    progress(0.0, duration, "model");
    let cues = recognize::recognize(&audio, cancel, |seconds, stage| {
        progress(seconds, duration, stage)
    })?;
    if cues.is_empty() {
        return Err(RecognizeError::Failed(
            "未能从该视频中识别出语音内容".into(),
        ));
    }

    let body = recognize::format_srt(&cues);
    crate::atomic_file::write_atomic(&srt, body.as_bytes())
        .map_err(|e| RecognizeError::Failed(format!("写入字幕文件失败: {e}")))?;

    Ok(srt.to_string_lossy().to_string())
}

/// 模型状态。
pub fn model_status() -> ModelStatus {
    let files: Vec<ModelFileStatus> = download::ALL_MODELS
        .iter()
        .map(|spec| {
            let path = download::model_path(spec);
            let exists = path.exists();
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let ready = exists && download::is_ready(spec);
            ModelFileStatus {
                name: spec.name.to_string(),
                path: path.to_string_lossy().to_string(),
                ready,
                // 文件在但哈希不对 = 下载损坏或被改动。
                corrupt: exists && !ready,
                size,
            }
        })
        .collect();

    let installed = files.iter().all(|f| f.ready);

    // 文件都就绪但引擎还没加载 —— 说明还没跑过识别，首次识别时才加载。
    // 反过来（引擎加载了但文件没了）说明模型被删了，需要重建引擎。
    if installed && !recognize::is_ready() {
        // 引擎未加载是正常状态，不需要处理。
    } else if !installed && recognize::is_ready() {
        // 模型文件被删/被替换，但引擎还指向旧文件 —— 丢掉它，下次重建。
        recognize::reset_engine();
    }

    ModelStatus {
        supported: true,
        installed,
        files,
        root: super::models_root().to_string_lossy().to_string(),
    }
}
