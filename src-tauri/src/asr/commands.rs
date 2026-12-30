//! ASR 的 Tauri 命令层：把 `asr` 模块接到 IPC，并把进度用事件回传给前端。
//!
//! 事件：
//! - `asr://download-progress` —— 模型下载进度
//! - `asr://download-done`    —— 下载结束（成功或失败）
//! - `asr://recognition-progress` —— 识别进度
//! - `asr://recognition-done` —— 识别结束
//!
//! 事件名带 `://` 前缀是为了和项目既有的 `search-batch` / `dedup-done`
//! 这类平铺名字区分开 —— 未来若引入其它插件，命名空间能避免撞车。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::Emitter;

use super::{download, model_status, RecognizeError};

/// 当前正在跑的识别任务的取消标志。
static RECOGNITION_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// 是否已有识别任务在跑。
static RECOGNITION_RUNNING: Mutex<bool> = Mutex::new(false);

/// 下载进度。
#[derive(Serialize, Clone)]
pub struct DownloadProgress {
    /// 正在下载的文件名。
    pub file: String,
    pub downloaded: u64,
    pub total: u64,
    /// 0.0 ~ 100.0。
    pub percent: f64,
}

/// 下载结束。
#[derive(Serialize, Clone)]
pub struct DownloadDone {
    pub ok: bool,
    /// 失败原因（成功时为空）。
    pub error: String,
}

/// 识别进度。
#[derive(Serialize, Clone)]
pub struct RecognitionProgress {
    /// 已处理到的音频位置（秒）。
    pub seconds: f64,
    /// 音频总时长（秒）。
    pub duration: f64,
    /// 0.0 ~ 100.0。
    pub percent: f64,
    /// 正在处理的文件名。
    pub file: String,
    /// 正在处理的完整路径，供前端按文件归属过滤进度事件（换片时旧识别仍在跑）。
    pub path: String,
    /// 当前阶段：extract（提取音频）/ model（加载模型）/ recognize（识别中）。
    pub stage: String,
}

/// 识别结束。
#[derive(Serialize, Clone)]
pub struct RecognitionDone {
    pub ok: bool,
    /// 成功时是字幕文件路径。
    pub srt_path: String,
    /// 失败原因。
    pub error: String,
    pub cancelled: bool,
}

/// 该平台是否支持语音识别。前端据此决定是否显示入口。
///
/// 只做平台判定 —— 不查模型文件。查的话会顺带把 239 MB 的模型哈希一遍
/// （debug 构建实测 3.3 秒），而这个问题的答案跟模型在不在磁盘上无关。
#[tauri::command]
pub fn asr_supported() -> bool {
    super::supported()
}

/// 模型状态。
#[tauri::command]
pub fn asr_model_status() -> super::ModelStatus {
    model_status()
}

/// 下载模型。已在后台任务执行，进度走 `asr://download-progress`。
#[tauri::command]
pub fn download_asr_model(app: tauri::AppHandle) -> Result<(), String> {
    // 已就绪就直接返回，不重复下载。
    if download::all_ready() {
        let _ = app.emit(
            "asr://download-done",
            DownloadDone {
                ok: true,
                error: String::new(),
            },
        );
        return Ok(());
    }

    // reqwest 的流式下载是异步的，必须跑在异步运行时上 —— Tauri 自带 tokio。
    tauri::async_runtime::spawn(async move {
        let mut progress = |file: &str, downloaded: u64, total: u64| {
            let percent = if total > 0 {
                (downloaded as f64 / total as f64 * 100.0).min(100.0)
            } else {
                0.0
            };
            let _ = app.emit(
                "asr://download-progress",
                DownloadProgress {
                    file: file.to_string(),
                    downloaded,
                    total,
                    percent,
                },
            );
        };

        let mut error = String::new();
        for spec in download::ALL_MODELS {
            // 每个文件单独下载，失败即中止 —— 部分下载没有意义。
            if let Err(e) = download::download_one(spec, &mut progress).await {
                error = e;
                break;
            }
        }

        let ok = error.is_empty();
        let _ = app.emit(
            "asr://download-done",
            DownloadDone {
                ok,
                error: error.clone(),
            },
        );
    });

    Ok(())
}

/// 删除已下载的模型。
#[tauri::command]
pub fn delete_asr_model() -> Result<(), String> {
    // 模型文件没了，内存里缓存的引擎也必须丢掉 —— 它指向的是已被删除的
    // 模型文件。
    super::reset_engine();
    download::delete_all()
}

/// 识别一个视频并生成字幕。后台线程执行，进度走 `asr://recognition-progress`。
#[tauri::command]
pub fn generate_subtitle(app: tauri::AppHandle, path: String) -> Result<(), String> {
    // 同一时刻只允许一个识别任务。
    {
        let mut running = RECOGNITION_RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *running {
            return Err("已有识别任务在进行中".into());
        }
        *running = true;
    }

    let flag = Arc::new(AtomicBool::new(false));
    {
        let mut guard = RECOGNITION_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(flag.clone());
    }

    let file_name = std::path::Path::new(&path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.clone());

    std::thread::spawn(move || {
        let log_app = app.clone();
        // 识别线程 panic 会静默结束，前端就永远等不到 done 事件。捕获它并
        // 报告失败 —— 与 `start_search` 的处理方式一致。
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_recognition(app, path, file_name, flag);
        }));

        if let Err(payload) = outcome {
            // catch_unwind 只吞掉 panic 的消息；不取出来的话界面只剩一句
            // 兜底文字，无从判断是模型、解码还是第三方库出了问题。
            let detail = if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else {
                "无详细消息（可能来自第三方库内部）".to_string()
            };
            let _ = log_app.emit(
                "asr://recognition-done",
                RecognitionDone {
                    ok: false,
                    srt_path: String::new(),
                    error: format!("识别线程异常终止：{detail}"),
                    cancelled: false,
                },
            );
        }

        let mut running = RECOGNITION_RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *running = false;
    });

    Ok(())
}

/// 取消正在跑的识别任务。
#[tauri::command]
pub fn cancel_subtitle_generation() {
    let guard = RECOGNITION_CANCEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(flag) = guard.as_ref() {
        flag.store(true, Ordering::SeqCst);
    }
}

/// 实际的识别流程（后台线程里跑）。
fn run_recognition(
    app: tauri::AppHandle,
    path: String,
    file_name: String,
    cancel: Arc<AtomicBool>,
) {
    let result = super::generate_subtitle(&path, &cancel, |seconds, duration, stage| {
        let percent = if duration > 0.0 {
            (seconds / duration * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let _ = app.emit(
            "asr://recognition-progress",
            RecognitionProgress {
                seconds,
                duration,
                percent,
                file: file_name.clone(),
                path: path.clone(),
                stage: stage.to_string(),
            },
        );
    });

    let (ok, srt_path, error, cancelled) = match result {
        Ok(p) => (true, p, String::new(), false),
        Err(RecognizeError::Cancelled) => (false, String::new(), "已取消".into(), true),
        Err(RecognizeError::Failed(e)) => (false, String::new(), e, false),
    };

    let _ = app.emit(
        "asr://recognition-done",
        RecognitionDone {
            ok,
            srt_path,
            error,
            cancelled,
        },
    );
}
