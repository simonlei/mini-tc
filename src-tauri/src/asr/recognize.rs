//! 识别管线：VAD 切段 → 逐段识别 → 生成 SRT。
//!
//! 流程与 sherpa-onnx 官方 `generate-subtitles.py` 一致：先用 Silero VAD 把
//! 音频切成连续语音段（每段自带精确的起止时间），再对每段跑一次离线识别。
//!
//! # 关键约束
//!
//! **VAD 必须按 512 样本分块喂入。** 整块喂会漏掉绝大部分语音 —— 实测整块喂
//! 5.59s 音频只切出最后 0.34s，改成按 window_size 分块后正确切出完整语音。
//! 症状有迷惑性：识别本身完全正常，只有分段结果不对，容易误判成 VAD 模型
//! 坏了。根因是 VAD 内部按窗口推进状态机，一次灌入整块时只有末尾那一帧被
//! 正确处理。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};

use super::audio::Audio;
use super::download::{model_path, SENSE_VOICE_MODEL, SENSE_VOICE_TOKENS, SILERO_VAD};
use super::RecognizeError;

/// VAD 的窗口大小，也是喂入时的分块粒度。
const VAD_WINDOW: usize = 512;

/// 一条字幕。
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// 识别引擎。
///
/// `OfflineRecognizer` 的创建要加载 228 MB 的模型（实测 0.95s），所以创建一次
/// 长期持有，而不是每个文件重建一次。
pub struct Engine {
    recognizer: OfflineRecognizer,
    vad: VoiceActivityDetector,
}

/// 引擎是全局单例：ONNX Runtime 的 session 不是线程安全的，识别任务串行消费。
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

/// 引擎是否已加载。
///
/// 用原子量而不是去抢 `ENGINE` 锁 —— 识别进行中那把锁被整个识别过程持有
/// （一次 1 小时视频的识别可能持续几分钟），而状态查询会被前端频繁调用。
/// 若这里去抢锁，打开插件面板就会被识别任务拖住，看起来像界面卡死。
static ENGINE_LOADED: AtomicBool = AtomicBool::new(false);

/// 取得引擎（首次调用时创建）。
///
/// 创建失败返回错误信息（最常见的是模型没下载或被删）。
pub fn get_engine() -> Result<(), String> {
    let mut guard = ENGINE.lock().map_err(|_| "引擎锁已中毒".to_string())?;

    let model = model_path(&SENSE_VOICE_MODEL);
    let tokens = model_path(&SENSE_VOICE_TOKENS);
    let vad_model = model_path(&SILERO_VAD);

    for p in [&model, &tokens, &vad_model] {
        if !p.exists() {
            // 模型文件没了，缓存的引擎指向的是已删除的文件 —— 丢掉重建。
            *guard = None;
            ENGINE_LOADED.store(false, Ordering::Relaxed);
            return Err(format!("模型尚未下载：{}", p.display()));
        }
    }

    if guard.is_some() {
        return Ok(());
    }

    let mut rcfg = OfflineRecognizerConfig::default();
    rcfg.model_config.sense_voice = OfflineSenseVoiceModelConfig {
        model: Some(model.to_string_lossy().to_string()),
        language: Some("auto".into()),
        use_itn: true,
    };
    rcfg.model_config.tokens = Some(tokens.to_string_lossy().to_string());
    rcfg.model_config.provider = Some("cpu".into());
    rcfg.model_config.num_threads = 2;

    let recognizer = OfflineRecognizer::create(&rcfg)
        .ok_or_else(|| "创建识别引擎失败（模型可能损坏，请重新下载）".to_string())?;

    let mut vcfg = VadModelConfig::default();
    vcfg.silero_vad = SileroVadModelConfig {
        model: Some(vad_model.to_string_lossy().to_string()),
        threshold: 0.2,
        min_silence_duration: 0.25,
        min_speech_duration: 0.25,
        window_size: VAD_WINDOW as i32,
        max_speech_duration: 5.0,
    };
    vcfg.sample_rate = 16_000;
    vcfg.num_threads = 2;
    vcfg.provider = Some("cpu".into());

    let vad = VoiceActivityDetector::create(&vcfg, 100.0)
        .ok_or_else(|| "创建语音活动检测器失败（VAD 模型可能损坏）".to_string())?;

    *guard = Some(Engine { recognizer, vad });
    ENGINE_LOADED.store(true, Ordering::Relaxed);
    Ok(())
}

/// 引擎是否已加载。
///
/// 与「模型文件是否就绪」是两件事：文件就绪是 `download::all_ready()`，
/// 这里只反映引擎对象是否已在内存里。
pub fn is_ready() -> bool {
    ENGINE_LOADED.load(Ordering::Relaxed)
}

/// 丢弃已加载的引擎。
///
/// 用于模型文件被删除或重新下载之后 —— 缓存的 `OfflineRecognizer` 指向的是
/// 旧模型文件，文件换掉后必须重建，否则识别会用到已被替换的模型（或直接
/// 失败）。
///
/// 抢不到锁说明识别正在进行 —— 那时引擎正被使用，不能丢，跳过即可：
/// 下次 `get_engine()` 会因为文件对不上而重建它。
pub fn reset_engine() {
    if let Ok(mut guard) = ENGINE.try_lock() {
        *guard = None;
        ENGINE_LOADED.store(false, Ordering::Relaxed);
    }
}

/// 识别一段音频，返回字幕条目。
///
/// `progress` 在每处理完一段时回调，参数是「已处理的音频位置（秒）」——
/// 用秒而非段数，前端才能结合总时长算出百分比。
pub fn recognize(
    audio: &Audio,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64, &str),
) -> Result<Vec<Cue>, RecognizeError> {
    get_engine().map_err(RecognizeError::Failed)?;

    let mut guard = ENGINE
        .lock()
        .map_err(|_| RecognizeError::Failed("引擎锁已中毒".into()))?;
    let engine = guard
        .as_mut()
        .ok_or_else(|| RecognizeError::Failed("识别引擎未就绪".into()))?;
    let sample_rate = audio.sample_rate as i32;
    let mut cues: Vec<Cue> = Vec::new();
    // 已处理的音频位置（秒），用来算进度百分比。取单调最大值：VAD 扫描位置
    // 与已解码语音段的结束位置可能交错，回退会让进度条倒着走。
    let mut processed = 0.0f64;

    // VAD 是全局单例、跨文件复用。`flush()` 只把尾部语音推出，不清零内部
    // 累计样本计数 —— 不 reset 的话，第二个视频的 seg.start() 会从第一个
    // 视频的累计位置继续（实测：16 秒视频之后的字幕时间戳从 16.3s 起），
    // 批量识别时偏移会一路累加到几分钟。每次识别开头必须清零。
    engine.vad.reset();
    progress(0.0, "recognize");

    // 每喂入约 1 秒音频就报一次进度。旧实现只在 VAD 切出语音段并解码完成后
    // 才回调，长视频开头若有一段静音、或音轨解码/模型加载很慢，前端就一直
    // 停在 0% 看不出是在工作还是卡死了。
    let report_every_chunks = (audio.sample_rate as usize / VAD_WINDOW).max(1);
    for (i, chunk) in audio.samples.chunks(VAD_WINDOW).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(RecognizeError::Cancelled);
        }
        engine.vad.accept_waveform(chunk);
        drain_segments(
            engine,
            sample_rate,
            &mut cues,
            &mut processed,
            &mut progress,
            cancel,
        )?;
        if i % report_every_chunks == 0 {
            let scanned = (i * VAD_WINDOW) as f64 / sample_rate as f64;
            if scanned > processed {
                processed = scanned;
                progress(processed, "recognize");
            }
        }
    }

    // 末尾必须 flush，否则最后一段不会出来。
    engine.vad.flush();
    drain_segments(
        engine,
        sample_rate,
        &mut cues,
        &mut processed,
        &mut progress,
        cancel,
    )?;

    Ok(cues)
}

/// 把 VAD 已完成的语音段取出、识别、转成字幕条目。
fn drain_segments(
    engine: &mut Engine,
    sample_rate: i32,
    cues: &mut Vec<Cue>,
    processed: &mut f64,
    progress: &mut impl FnMut(f64, &str),
    cancel: &AtomicBool,
) -> Result<(), RecognizeError> {
    while let Some(seg) = engine.vad.front() {
        if cancel.load(Ordering::Relaxed) {
            return Err(RecognizeError::Cancelled);
        }

        let start = seg.start() as f64 / sample_rate as f64;
        let duration = seg.samples().len() as f64 / sample_rate as f64;
        let samples = seg.samples();

        let stream = engine.recognizer.create_stream();
        stream.accept_waveform(sample_rate, samples);
        engine.recognizer.decode(&stream);

        let text = stream
            .get_result()
            .map(|r| r.text.trim().to_string())
            .unwrap_or_default();

        engine.vad.pop();

        // 空文本的段是静音或纯噪声，不生成字幕条目。
        if !text.is_empty() {
            cues.push(Cue {
                start,
                end: start + duration,
                text,
            });
        }

        *processed = (*processed).max(start + duration);
        progress(*processed, "recognize");
    }
    Ok(())
}
/// 把字幕条目组装成 SRT 文本。
pub fn format_srt(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (i, cue) in cues.iter().enumerate() {
        out.push_str(&format!("{}\n", i + 1));
        out.push_str(&format!(
            "{} --> {}\n",
            format_srt_time(cue.start),
            format_srt_time(cue.end)
        ));
        out.push_str(&cue.text);
        out.push_str("\n\n");
    }
    out
}

/// 秒 → `HH:MM:SS,mmm`。
pub fn format_srt_time(sec: f64) -> String {
    let ms = (sec.max(0.0) * 1000.0).round() as u64;
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1000;
    let msec = ms % 1000;
    format!("{h:02}:{m:02}:{s:02},{msec:03}")
}

/// 视频对应的字幕文件路径：与视频同目录、同名、`.srt` 后缀。
///
/// 同名同目录是刻意的 —— 现有的字幕探测（`subtitleGate.js` 的
/// `subtitleCandidates`）按「词干相同或词干 + `.` 开头」匹配，命中这个命名
/// 即可，无需改动前端任何逻辑。
pub fn srt_path_for(video: &Path) -> std::path::PathBuf {
    let stem = video
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "video".to_string());
    video.with_file_name(format!("{stem}.srt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 引擎是全局单例、跨文件复用。`flush()` 不清零 VAD 内部累计样本，
    /// 不 reset 的话第二个视频的字幕时间戳会从第一个的时长附近开始
    /// （实测 16 秒视频之后的字幕从 16.3s 起，批量识别累加到几分钟）。
    /// 钉住 `recognize()` 开头必须 reset。
    #[test]
    fn recognize_resets_vad_before_feeding() {
        let src = include_str!("recognize.rs");
        let fn_at = src.find("pub fn recognize(").expect("recognize 函数");
        let body = &src[fn_at..];
        let next_fn = body.find("\nfn ").unwrap_or(body.len());
        let body = &body[..next_fn];
        let engine_lock_at = body.find("engine = guard").expect("取到 engine");
        let reset_at = body.find("engine.vad.reset()").expect("必须 reset VAD");
        assert!(
            reset_at > engine_lock_at,
            "reset 必须在拿到 engine 之后、喂入音频之前"
        );
        let feed_at = body.find("accept_waveform").expect("喂入音频");
        assert!(reset_at < feed_at, "reset 必须在喂入音频之前");
    }

    #[test]
    fn srt_time_formats_correctly() {
        assert_eq!(format_srt_time(0.0), "00:00:00,000");
        assert_eq!(format_srt_time(1.5), "00:00:01,500");
        assert_eq!(format_srt_time(61.25), "00:01:01,250");
        assert_eq!(format_srt_time(3661.789), "01:01:01,789");
        // 负数被夹到 0，不产生 "-00:00:00,000" 这种非法时间戳。
        assert_eq!(format_srt_time(-1.0), "00:00:00,000");
    }

    #[test]
    fn srt_body_has_numbering_and_blank_line() {
        let cues = vec![
            Cue {
                start: 0.0,
                end: 1.0,
                text: "第一句".into(),
            },
            Cue {
                start: 2.0,
                end: 3.5,
                text: "第二句".into(),
            },
        ];
        let srt = format_srt(&cues);
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:01,000\n第一句\n\n"));
        assert!(srt.contains("2\n00:00:02,000 --> 00:00:03,500\n第二句\n\n"));
        // 字幕条之间必须有空行，否则部分播放器解析不出来。
        assert!(srt.ends_with("\n\n"));
    }

    #[test]
    fn empty_cue_list_yields_empty_srt() {
        assert_eq!(format_srt(&[]), "");
    }

    #[test]
    fn srt_path_is_sibling_with_srt_extension() {
        // 断言用 file_name 比较而不是整条路径 —— `with_file_name` 会保留
        // 调用方传入的分隔符风格（Windows 下是 `\`），那是正确行为，
        // 但写死整条路径字符串会让测试在不同平台上表现不一。
        let p = srt_path_for(Path::new("C:/videos/我的视频.mp4"));
        assert_eq!(p.file_name().unwrap(), "我的视频.srt");
        assert_eq!(p.parent().unwrap(), Path::new("C:/videos"));
    }

    #[test]
    fn srt_path_handles_name_without_extension() {
        let p = srt_path_for(Path::new("C:/videos/noext"));
        assert_eq!(p.file_name().unwrap(), "noext.srt");
    }

    #[test]
    fn srt_path_replaces_only_the_last_extension() {
        // `a.b.mp4` → `a.b.srt`：语言后缀 `a.b` 属于词干的一部分，
        // 现有的字幕探测按「词干相同或词干 + `.`」匹配，所以后缀要保留。
        let p = srt_path_for(Path::new("C:/videos/movie.zh.mp4"));
        assert_eq!(p.file_name().unwrap(), "movie.zh.srt");
    }
}
