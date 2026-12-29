//! 语音识别（字幕自动生成）。
//!
//! 目标：把视频里的语音识别成中文字幕，产出 `.srt` 写到视频同目录，
//! 由现有的字幕探测管道（`subtitleGate.js` 的 `subtitleCandidates`）捡起来
//! 显示 —— 前端字幕渲染部分因此零改动。
//!
//! # 平台
//!
//! 目前只有 Windows 真正实现。其它平台走 `stub` 分支：命令照常注册，
//! 但直接返回「当前平台暂不支持」，前端用 `asr_supported()` 决定是否显示
//! 入口。这样即使前端逻辑有漏洞调到了命令，也只拿到一个明确错误，不会 panic。
//!
//! 依赖（sherpa-onnx / symphonia）只在 Windows 参与编译，因此 macOS / Linux
//! 既不会下载 sherpa-onnx 的预编译归档（Windows 侧 130 MB），也不会把
//! onnxruntime 链进二进制。
//!
//! # 引擎选型
//!
//! 中文场景用 SenseVoice（sherpa-onnx 内置），不是 Whisper：同一批 184 段
//! 中文测试集、同机 CPU 微平均字错率，SenseVoice 8.0% vs whisper.cpp small
//! 22.1%。SenseVoice 非自回归，CPU 上约 27× 实时（实测 RTF 0.037），且自带
//! 标点与数字规整。
//!
//! # 关键约束（均为实测，勿凭直觉改动）
//!
//! - **VAD 必须按 512 样本分块喂入**。整块喂入会漏掉绝大部分语音：实测
//!   整块喂 5.59s 只切出最后 0.34s，改分块后正确切出完整语音。症状有迷惑性
//!   —— 识别本身完全正常，只有分段结果不对，容易误判成 VAD 模型坏了。
//! - `symphonia` 必须开 `isomp4` + `aac` feature，否则 mp4 探测失败。
//! - `Wave::read()` 收 `&str`；`samples()` 返回 `&[f32]`；
//!   `OfflineRecognizer::create()` 返回 `Option`（不是 `Result`）；
//!   `result.timestamps` 是 `Option<Vec<f32>>`。

use std::path::PathBuf;

use serde::Serialize;

/// 该平台是否支持语音识别。
///
/// 纯平台判定 —— 不查模型文件。`asr_supported` 曾经走 `model_status()`，
/// 那会顺带把 239 MB 的模型哈希一遍（debug 构建实测 3.3 秒），而它只是
/// 想知道「这个平台能不能用」。
pub fn supported() -> bool {
    cfg!(windows)
}

/// 模型根目录：固定在 `~/.minitc/models/`，与其它配置同处一个目录。
///
/// 用项目统一的 `home_dir()` 解析，不自己读环境变量 —— 之前这里优先读
/// `HOME`，而项目其它地方优先读 `USERPROFILE`。两者不一致时模型会落到
/// 与配置文件不同的目录，于是「明明下载好了，界面却说没下载」。
pub fn models_root() -> PathBuf {
    crate::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".minitc")
        .join("models")
}

/// SenseVoice 模型目录。
pub fn sense_voice_dir() -> PathBuf {
    models_root().join("sense-voice")
}

/// Silero VAD 模型目录。
pub fn vad_dir() -> PathBuf {
    models_root().join("vad")
}

/// 模型清单里某个文件的状态。
#[derive(Serialize, Clone)]
pub struct ModelFileStatus {
    pub name: String,
    pub path: String,
    /// 文件存在且 SHA-256 校验通过。
    pub ready: bool,
    /// 文件存在但哈希不符（下载损坏 / 被改动）。
    pub corrupt: bool,
    pub size: u64,
}

/// 整体模型状态。
#[derive(Serialize, Clone)]
pub struct ModelStatus {
    /// 该平台是否支持语音识别。
    pub supported: bool,
    /// 模型是否已全部就绪，可以开始识别。
    pub installed: bool,
    pub files: Vec<ModelFileStatus>,
    pub root: String,
}

// 下载器不碰 sherpa-onnx，各平台都能编译。
pub mod commands;
pub mod download;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod real;
#[cfg(windows)]
mod recognize;

/// 识别失败的原因。
#[derive(Debug)]
pub enum RecognizeError {
    /// 用户取消。
    Cancelled,
    /// 其它失败，携带可展示给用户的原因。
    Failed(String),
}

impl std::fmt::Display for RecognizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecognizeError::Cancelled => write!(f, "已取消"),
            RecognizeError::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for RecognizeError {}

impl From<String> for RecognizeError {
    fn from(s: String) -> Self {
        RecognizeError::Failed(s)
    }
}

#[cfg(windows)]
pub use real::{generate_subtitle, model_status};

/// 丢弃已加载的识别引擎（模型被删除或重新下载后调用）。
#[cfg(windows)]
pub fn reset_engine() {
    recognize::reset_engine();
}

#[cfg(not(windows))]
pub fn reset_engine() {}

#[cfg(not(windows))]
mod platform {
    use std::sync::atomic::AtomicBool;

    use super::{models_root, ModelStatus, RecognizeError};

    /// 非 Windows 平台：命令存在但功能不可用。
    ///
    /// 前端用 `asr_supported()` 决定是否显示入口；万一前端逻辑有漏洞调到了
    /// 这里，也只是拿到一个明确错误，而不是 panic。
    pub fn generate_subtitle(
        _path: &str,
        _cancel: &AtomicBool,
        _progress: impl Fn(f64, f64, &str),
    ) -> Result<String, RecognizeError> {
        Err(RecognizeError::Failed("当前平台暂不支持语音识别".into()))
    }

    pub fn model_status() -> ModelStatus {
        ModelStatus {
            supported: false,
            installed: false,
            files: Vec::new(),
            root: models_root().to_string_lossy().to_string(),
        }
    }
}

#[cfg(not(windows))]
pub use platform::{generate_subtitle, model_status};

/// 诊断用：探测一个文件的音轨信息。仅供 examples/ 里的探针使用。
#[cfg(windows)]
pub fn debug_probe(path: &str) -> Result<String, String> {
    audio::debug_probe(path)
}
