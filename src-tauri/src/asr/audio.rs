//! 从视频里抽音轨，转成 ASR 模型要的 16 kHz 单声道 f32。
//!
//! 用 symphonia（纯 Rust）解封装 + 解码，不引 ffmpeg 之类的外部二进制 ——
//! 与项目既有的「自研容器解析、不依赖外部工具」取向一致（见
//! `src-tauri/src/videometa.rs`）。
//!
//! 处理顺序是**先下混再重采样**：立体声取平均比先重采样再下混省一半算力，
//! 且更接近原始单声道语音。
//!
//! feature 必须开 `isomp4` 与 `aac` —— 默认 feature 不含这两项，而 mp4 是
//! 最常见的视频容器、其音轨几乎都是 AAC，不开则 mp4 直接探测失败。
//!
//! # symphonia 0.5 的 API 形状
//!
//! 0.5 与 0.6+ 差别不小，这里用的是 0.5：
//! - `CodecParameters` 是**结构体**（0.6+ 是枚举），取音频轨靠
//!   `track.codec_params.codec != CODEC_TYPE_NULL` 判断。
//! - 没有 `TrackType`；`FormatReader::default_track()` 返回**第一条**轨道，
//!   视频文件里第一条通常就是音轨，但保险起见还是遍历找。
//! - 解码器走 `get_codecs().make(&params, &DecoderOptions::default())`，
//!   没有 `make_audio_decoder()`。
//! - `SampleBuffer` 在 `symphonia::core::audio`，不在 `core::codecs::audio`。

use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::codecs::CODEC_TYPE_NULL;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// ASR 模型的输入采样率。SenseVoice 与 Silero VAD 都按 16 kHz 训练。
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// 抽出的音频：16 kHz 单声道 f32 采样。
#[derive(Debug)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    /// 原始音频的时长（秒）。重采样前后不变。
    pub duration_secs: f64,
}

/// 从视频文件抽取音轨并重采样到 16 kHz 单声道。
pub fn extract(path: &Path) -> Result<Audio, String> {
    let (raw, source_rate) = decode_to_mono(path)?;
    if raw.is_empty() {
        return Err("该文件没有可用的音频".into());
    }
    let duration_secs = raw.len() as f64 / source_rate as f64;
    let samples = resample_to_16k(&raw, source_rate)?;
    Ok(Audio {
        samples,
        sample_rate: TARGET_SAMPLE_RATE,
        duration_secs,
    })
}

/// 解封装 + 解码，得到原始采样率的单声道 f32。
fn decode_to_mono(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("无法打开文件: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("无法识别该文件的音轨格式: {e}"))?
        .format;

    // 0.5 没有 TrackType，遍历找第一条真正的音频轨。
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "该文件没有音轨".to_string())?;

    let params: CodecParameters = track.codec_params.clone();
    let source_rate = params
        .sample_rate
        .ok_or_else(|| "无法确定该音轨的采样率".to_string())?;
    let track_id = track.id;

    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("不支持该音轨的编码: {e}"))?;

    let mut mono: Vec<f32> = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    // 声道数从**解码出来的音频**取，而不是从 codec_params 取。
    //
    // mp4 + AAC 的 esds 只填 codec 与 extra_data，不填 channels（symphonia
    // 0.5 的已知限制），所以 params.channels 是 None。若按 1 声道兜底，
    // 立体声 AAC 会被当成单声道处理 —— 交错数据错位，解出来是噪声。
    // 解码后的 spec 一定有真实的声道数。
    let mut channels: usize = 0;

    // 解码的总时长上限。畸形文件（截断的下载、损坏的相机文件）可能让解复用
    // 器陷入死循环 —— `next_packet()` 不断返回 DecodeError 而永不结束。没有
    // 上限的话，识别线程会永远占着引擎锁，用户连取消都做不到。
    //
    // 上限取「文件大小 × 若干」：解码出的采样数不可能超过压缩比允许的量级，
    // 正常文件远在这个上限之内。
    let file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let max_samples = (file_bytes as usize).saturating_mul(16).max(1 << 20);
    // 连续解码失败的上限：超过就认为文件损坏，放弃而不是死循环。
    let mut consecutive_errors: u32 = 0;
    const MAX_CONSECUTIVE_ERRORS: u32 = 1000;

    loop {
        if mono.len() > max_samples {
            return Err("该文件的音轨异常（数据长度超出合理范围），已中止解码".into());
        }

        let packet = match format.next_packet() {
            Ok(p) => {
                consecutive_errors = 0;
                p
            }
            // 部分解复用 UnexpectedEof 表示流结束而非错误（FLAC 尤其如此）。
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::DecodeError(_)) => {
                consecutive_errors += 1;
                if consecutive_errors > MAX_CONSECUTIVE_ERRORS {
                    return Err("该文件的音轨已损坏，解码反复失败".into());
                }
                continue;
            }
            Err(SymphoniaError::ResetRequired) => {
                // 中途格式变了，重建解码器。
                decoder = symphonia::default::get_codecs()
                    .make(&params, &DecoderOptions::default())
                    .map_err(|e| format!("无法重建解码器: {e}"))?;
                consecutive_errors = 0;
                continue;
            }
            Err(e) => return Err(format!("读取音频数据失败: {e}")),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // 单帧损坏可跳过，不必丢弃整条音轨。
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => return Err(format!("解码音频失败: {e}")),
        };

        let spec = *decoded.spec();
        // 首次解码时确定声道数（params 里可能是 None，见上面的说明）。
        if channels == 0 {
            channels = spec.channels.count().max(1);
        }
        ensure_sample_buf_capacity(&mut sample_buf, spec, decoded.capacity());
        let buf = sample_buf.as_mut().expect("刚设置过");
        buf.copy_interleaved_ref(decoded);

        // buf.samples() 是交错的 f32，按声道数取平均即下混为单声道。
        mono.extend_from_slice(&downmix_to_mono(buf.samples(), channels));
    }

    Ok((mono, source_rate))
}

/// 确保 `SampleBuffer` 的样本容量足够装下这一帧解码结果。
///
/// symphonia 0.5 的单位容易搞混，这里写清楚（踩过坑）：
/// - `decoded.capacity()` / `decoded.frames()` 的单位是**帧**；
/// - `SampleBuffer::new(duration, spec)` 的参数也是**帧**，内部乘声道数得到样本数；
/// - `copy_interleaved_ref` 会断言 `capacity() >= frames * channels`。
///
/// 所以缓冲区必须按「帧数 × 声道数」的样本容量来建。旧实现把 capacity
/// 当成样本数又除了一次 channels，立体声下容量只有实际需要的一半，第一帧
/// 就 panic（`assertion failed: self.capacity() >= n_samples`）。单声道碰巧
/// 除以 1 没影响，所以只有立体声音轨的视频会中招。
///
/// 另外每帧都得检查：AAC 后续帧的样本数可能比首帧大，只在首帧分配一次同样
/// 会溢出。容量不够就重建，够用就复用，避免每帧分配。
fn ensure_sample_buf_capacity(
    sample_buf: &mut Option<SampleBuffer<f32>>,
    spec: symphonia::core::audio::SignalSpec,
    frames: usize,
) {
    // 保证 capacity >= frames * channels。
    let needed = frames.saturating_mul(spec.channels.count().max(1));
    let rebuild = sample_buf.as_ref().map_or(true, |b| b.capacity() < needed);
    if rebuild {
        *sample_buf = Some(SampleBuffer::new(frames as u64, spec));
    }
}

/// 交错多声道 → 单声道：逐帧取各声道平均，输出帧数保持不变。
///
/// 这里踩过一个致命坑：旧实现把所有帧的样本累加到 `acc`，循环结束后只
/// 输出一次平均值 —— 整个解码结果被压缩成 1 个样本（立体声 2 个）。
/// 表现是「容器声明 19 秒、解码 819 包全部成功，但只解出 0.04 秒音频」，
/// VAD 只切出 60ms 一段，识别出「。」。必须逐帧下混，每帧输出一个样本。
fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().sum();
        mono.push(sum / channels as f32);
    }
    mono
}

/// 重采样到 16 kHz。
fn resample_to_16k(input: &[f32], source_rate: u32) -> Result<Vec<f32>, String> {
    if source_rate == TARGET_SAMPLE_RATE {
        return Ok(input.to_vec());
    }
    use rubato::{FftFixedIn, Resampler};

    let chunk_size = 1024;
    // FftFixedIn::new 的参数是 (输入采样率, 输出采样率, 输入块大小,
    // 子块数, 声道数)。子块数取 2 是 rubato 的常规配置。
    let mut resampler = FftFixedIn::<f32>::new(
        source_rate as usize,
        TARGET_SAMPLE_RATE as usize,
        chunk_size,
        2,
        2,
    )
    .map_err(|e| format!("初始化重采样器失败: {e}"))?;

    // rubato 按「每声道一个数组」处理。输入已是单声道，给它两个声道位
    // （第二个填静音）以匹配 nbr_channels = 2 的构造参数。
    //
    // 注意：每个声道都必须给满 chunk_size 的样本 —— rubato 会校验缓冲区
    // 大小，某个声道给空切片会报 "Insufficient buffer size"。最后一块不满
    // 时补零。
    let mut out: Vec<f32> = Vec::with_capacity(
        input.len() * TARGET_SAMPLE_RATE as usize / source_rate as usize + chunk_size,
    );
    let mut pos = 0usize;

    while pos < input.len() {
        let end = (pos + chunk_size).min(input.len());
        let mut block: Vec<f32> = input[pos..end].to_vec();
        if block.len() < chunk_size {
            block.resize(chunk_size, 0.0);
        }
        let silence = vec![0f32; chunk_size];
        let channels_in: [&[f32]; 2] = [&block, &silence];
        let result = resampler
            .process(&channels_in, None)
            .map_err(|e| format!("重采样失败: {e}"))?;
        // 取第一个声道（输入是单声道，第二个是静音）。
        if let Some(first) = result.first() {
            out.extend_from_slice(first);
        }
        pos = end;
    }

    // 冲刷重采样器内部的滤波器尾部：喂一块静音进去，把残留的样本推出来。
    let silence = vec![0f32; chunk_size];
    let flush_in: [&[f32]; 2] = [&silence, &silence];
    let result = resampler
        .process(&flush_in, None)
        .map_err(|e| format!("重采样收尾失败: {e}"))?;
    if let Some(first) = result.first() {
        out.extend_from_slice(first);
    }

    Ok(out)
}

/// 诊断用：列出文件里的轨道信息。仅供 examples/ 里的探针使用。
#[cfg(windows)]
pub fn debug_probe(path: &str) -> Result<String, String> {
    let p = Path::new(path);
    let file = std::fs::File::open(p).map_err(|e| format!("无法打开文件: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("探测失败: {e}"))?
        .format;

    let mut out = String::new();
    for t in format.tracks() {
        out.push_str(&format!(
            "track#{} codec={:?} rate={:?} channels={:?}; ",
            t.id,
            t.codec_params.codec,
            t.codec_params.sample_rate,
            t.codec_params.channels.as_ref().map(|c| c.count())
        ));
    }
    if out.is_empty() {
        out = "(无轨道)".to_string();
    }

    // 再跑一遍解码，看看真正解出来的音频是什么样（时长 + 能量）。
    match decode_to_mono(p) {
        Ok((samples, rate)) => {
            let secs = samples.len() as f64 / rate as f64;
            let rms = if samples.is_empty() {
                0.0
            } else {
                let sum: f32 = samples.iter().map(|s| s * s).sum();
                (sum / samples.len() as f32).sqrt() as f64
            };
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs())) as f64;
            out.push_str(&format!(
                " | 解码: {:.2}s @{}Hz rms={:.5} peak={:.5}",
                secs, rate, rms, peak
            ));
        }
        Err(e) => out.push_str(&format!(" | 解码失败: {e}")),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::audio::{AsAudioBufferRef, AudioBuffer, Channels, Signal, SignalSpec};

    /// 造一个指定帧数、指定声道数的解码缓冲区。
    fn stereo_buffer(frames: usize, channels: Channels) -> AudioBuffer<f32> {
        let spec = SignalSpec::new(48_000, channels);
        let mut buf = AudioBuffer::<f32>::new(frames as u64, spec);
        // 用 render 把 n_frames 填到 frames（new 出来时 n_frames=0）。
        buf.render(None, |_, _| Ok(())).unwrap();
        buf
    }

    #[test]
    fn target_rate_is_16k() {
        assert_eq!(TARGET_SAMPLE_RATE, 16_000);
    }

    /// 立体声首帧必须能拷进 SampleBuffer 而不触发容量断言。
    ///
    /// 这就是用户实际遇到的 panic：旧实现按「帧数/声道数」建缓冲区，
    /// 双声道下容量只有 `frames * channels` 的一半，第一帧就
    /// `assertion failed: self.capacity() >= n_samples`。单声道除以 1 碰巧
    /// 没影响，所以只有立体声视频会中招。
    #[test]
    fn stereo_frame_copy_does_not_panic() {
        let decoded = stereo_buffer(1024, Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let spec = *decoded.spec();
        let mut sample_buf: Option<SampleBuffer<f32>> = None;
        ensure_sample_buf_capacity(&mut sample_buf, spec, decoded.capacity());

        // 容量必须 >= frames * channels，否则下面这行会 panic。
        assert!(sample_buf.as_ref().unwrap().capacity() >= decoded.frames() * 2);
        sample_buf
            .as_mut()
            .unwrap()
            .copy_interleaved_ref(decoded.as_audio_buffer_ref());
        assert_eq!(sample_buf.as_ref().unwrap().len(), 1024 * 2);
    }

    /// 后续帧比首帧大时必须重建缓冲区（AAC 每帧样本数可能变化）。
    #[test]
    fn sample_buffer_grows_for_larger_later_frame() {
        let spec = SignalSpec::new(48_000, Channels::FRONT_LEFT | Channels::FRONT_RIGHT);
        let mut sample_buf: Option<SampleBuffer<f32>> = None;

        ensure_sample_buf_capacity(&mut sample_buf, spec, 512);
        let first_capacity = sample_buf.as_ref().unwrap().capacity();
        assert_eq!(first_capacity, 512 * 2);

        // 帧数翻倍，容量必须跟着涨 —— 只在首帧分配一次的实现会在这里溢出。
        ensure_sample_buf_capacity(&mut sample_buf, spec, 1024);
        assert_eq!(sample_buf.as_ref().unwrap().capacity(), 1024 * 2);

        // 帧数变小则复用，不反复分配。
        ensure_sample_buf_capacity(&mut sample_buf, spec, 256);
        assert_eq!(sample_buf.as_ref().unwrap().capacity(), 1024 * 2);
    }

    /// 单声道不能回归（旧实现除 1 恰好正确）。
    /// 立体声下混必须逐帧输出 —— 旧实现整段只输出 1 个样本，把
    /// 19 秒音频压成 0.04 秒，是「字幕只识别出句号」的根因。
    #[test]
    fn stereo_downmix_keeps_every_frame() {
        // 4 帧交错立体声，每帧左=2i 右=2i+1，平均应为 i。
        let interleaved: Vec<f32> = (0..8).map(|i| i as f32).collect();
        let mono = downmix_to_mono(&interleaved, 2);
        assert_eq!(mono.len(), 4, "帧数不能塌缩");
        assert_eq!(mono, vec![0.5, 2.5, 4.5, 6.5]);
    }

    /// 单声道下混必须是恒等映射，不能丢样本。
    #[test]
    fn mono_downmix_is_identity() {
        let samples = vec![0.1f32, -0.2, 0.3, -0.4];
        assert_eq!(downmix_to_mono(&samples, 1), samples);
    }

    #[test]
    fn mono_frame_copy_still_works() {
        let decoded = stereo_buffer(512, Channels::FRONT_LEFT);
        let spec = *decoded.spec();
        let mut sample_buf: Option<SampleBuffer<f32>> = None;
        ensure_sample_buf_capacity(&mut sample_buf, spec, decoded.capacity());
        assert!(sample_buf.as_ref().unwrap().capacity() >= decoded.frames());
        sample_buf
            .as_mut()
            .unwrap()
            .copy_interleaved_ref(decoded.as_audio_buffer_ref());
        assert_eq!(sample_buf.as_ref().unwrap().len(), 512);
    }

    #[test]
    fn resample_identity_when_already_target() {
        let input = vec![0.0f32, 0.5, -0.5, 1.0];
        let out = resample_to_16k(&input, TARGET_SAMPLE_RATE).unwrap();
        assert_eq!(out, input);
    }

    #[test]
    fn resample_halves_rate_and_keeps_length_roughly() {
        // 1 秒的 32 kHz 正弦，重采样到 16 kHz 应得到约 1 秒的音频。
        let n = 32_000;
        let input: Vec<f32> = (0..n).map(|i| (i as f32 * 0.01).sin()).collect();
        let out = resample_to_16k(&input, 32_000).unwrap();
        let expected = n / 2;
        let diff = (out.len() as i64 - expected as i64).abs();
        assert!(diff < 4096, "长度偏差过大: {} vs {}", out.len(), expected);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn extract_reports_missing_file_cleanly() {
        let err = extract(Path::new("definitely-not-here.mp4")).unwrap_err();
        assert!(err.contains("无法打开文件"), "实际错误: {err}");
    }

    /// 畸形文件不能把解码器拖进死循环。
    ///
    /// 这不是假想：手工构造的一个 stsz 语义错误的 mp4 让 symphonia 的解复用
    /// 器陷入了 `next_packet()` 不断返回 DecodeError 的死循环 —— 识别线程
    /// 会永远占着引擎锁，用户连取消都做不到（实测挂死 15 分钟）。
    ///
    /// 这里用一个「有合法容器头但音轨是垃圾」的 mp4 触发同一条路径，断言
    /// 它**快速失败**而不是挂住。
    #[test]
    fn malformed_audio_does_not_hang_the_decoder() {
        let dir = std::env::temp_dir().join("minitc-asr-malformed");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("broken.mp4");

        // 一个 ftyp 头 + 一堆垃圾字节：容器能被识别，但音轨解不开。
        let mut data = Vec::new();
        data.extend_from_slice(&16u32.to_be_bytes());
        data.extend_from_slice(b"ftyp");
        data.extend_from_slice(b"isom");
        data.extend_from_slice(&[0u8; 8]);
        data.extend_from_slice(&[0xAB; 4096]);
        std::fs::write(&path, &data).expect("应能写临时文件");

        let started = std::time::Instant::now();
        let result = extract(&path);
        let elapsed = started.elapsed();

        // 无论成功还是失败，都必须在有限时间内返回。
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "解码耗时过长（{}s），说明守卫没生效",
            elapsed.as_secs()
        );
        let _ = std::fs::remove_file(&path);
    }
}
