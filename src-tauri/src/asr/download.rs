//! 模型下载器：多镜像回退 + SHA-256 校验。
//!
//! 模型不进安装包，运行时下载到 `~/.minitc/models/`。国内网络下 GitHub
//! Release 常不可达或极慢，因此每个文件配多个候选源，逐个尝试直到成功。
//!
//! 校验规则：只有 SHA-256 与预期值相符的文件才会被移到最终路径。校验不过
//! 就删掉临时文件换下一个源 —— 这样「镜像给了个改过的文件」不会静默进入
//! 推理路径。
//!
//! 幂等：目标文件已存在且哈希正确时直接跳过，重复点击「下载」不会重下。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use super::{models_root, sense_voice_dir, vad_dir};
/// 一个待下载的文件：名字、落盘目录、大小、哈希、候选源。
pub struct ModelSpec {
    pub name: &'static str,
    pub dir: fn() -> PathBuf,
    pub size: u64,
    pub sha256: &'static str,
    pub sources: &'static [&'static str],
}

/// SenseVoice int8（离线识别引擎）。
///
/// 注意：不要用 ModelScope 上的 `iic/SenseVoiceSmall` —— 那是 PyTorch 格式
/// （`model.pt` 936 MB），onnxruntime 读不了。这里用的是已转 ONNX 的镜像仓库。
pub const SENSE_VOICE_MODEL: ModelSpec = ModelSpec {
    name: "model.int8.onnx",
    dir: sense_voice_dir,
    size: 239_233_841,
    sha256: "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
    sources: &[
        // ModelScope 实测 24 MB/s，是最快的源。
        "https://www.modelscope.cn/api/v1/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue/repo?Revision=master&FilePath=model.int8.onnx",
        "https://hf-mirror.com/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/model.int8.onnx",
        "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/model.int8.onnx",
    ],
};

/// SenseVoice 的词表。
pub const SENSE_VOICE_TOKENS: ModelSpec = ModelSpec {
    name: "tokens.txt",
    dir: sense_voice_dir,
    size: 315_894,
    sha256: "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
    sources: &[
        "https://www.modelscope.cn/api/v1/models/pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue/repo?Revision=master&FilePath=tokens.txt",
        "https://hf-mirror.com/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/tokens.txt",
        "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/tokens.txt",
    ],
};

/// Silero VAD（语音活动检测，用于切句并给出每段的起止时间）。
///
/// 注意：必须用 k2-fsa 的 643,854 字节版本。社区的 `silero-vad-onnx` 仓库是
/// v4/v5，文件大小不同（2.3 MB），与 sherpa-onnx 的接口不匹配。
pub const SILERO_VAD: ModelSpec = ModelSpec {
    name: "silero_vad.onnx",
    dir: vad_dir,
    size: 643_854,
    sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    sources: &[
        "https://www.modelscope.cn/api/v1/models/xnnehang/k2-fsa-silero-vad/repo?Revision=master&FilePath=silero_vad.onnx",
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
    ],
};

/// 全部模型文件。
pub const ALL_MODELS: &[&ModelSpec] = &[&SENSE_VOICE_MODEL, &SENSE_VOICE_TOKENS, &SILERO_VAD];

/// 某个模型文件的最终路径。
pub fn model_path(spec: &ModelSpec) -> PathBuf {
    (spec.dir)().join(spec.name)
}

/// 计算文件的 SHA-256（十六进制小写）。
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 该文件是否已就绪（存在且哈希正确）。
///
/// 哈希校验很贵：SenseVoice 模型 239 MB，算一次 SHA-256 在 debug 构建下要
/// 3.3 秒。而状态查询会被频繁调用（打开插件面板、每次预览视频、每次切
/// 开关……），每次都重算一遍既慢又会把界面卡住。
///
/// 所以先看校验记录：文件的大小与修改时间都没变，说明内容没变，记录里的
/// 结论仍然成立，直接复用。只有记录对不上（文件被换过、被删过、或者根本
/// 没有记录）才真的去算哈希。
pub fn is_ready(spec: &ModelSpec) -> bool {
    let path = model_path(spec);
    let Some((size, mtime)) = file_stamp(&path) else {
        return false;
    };

    // 记录命中 → 不必重新哈希。
    let cached = with_verified(|map| {
        map.get(spec.name)
            .is_some_and(|v| v.matches(size, mtime, spec.sha256))
    });
    if cached {
        return true;
    }

    // 记录对不上 → 重新算哈希，并更新记录。
    let Ok(actual) = sha256_file(&path) else {
        return false;
    };
    if actual != spec.sha256 {
        return false;
    }
    record_verified(spec, &path);
    true
}

/// 全部模型是否就绪。
pub fn all_ready() -> bool {
    ALL_MODELS.iter().all(|s| is_ready(s))
}

/// 一次校验的记录：文件大小、修改时间、当时的哈希值。
///
/// 大小 + 修改时间都不变时内容必然没变（构建系统的标准做法），所以比对
/// 记录就足以判断「这个文件还是校验过的那个」，不必重新哈希。
#[derive(Clone)]
struct Verified {
    size: u64,
    /// 修改时间的纳秒精度。取不到时为 `None`（此时永远重新哈希）。
    mtime: Option<u128>,
    sha256: String,
}

impl Verified {
    /// 记录是否与当前文件状态吻合。
    ///
    /// 拿不到修改时间时**一律不信任记录** —— 没有 mtime 就无法察觉文件
    /// 被换成了同样大小的另一个文件，这时只能重新算哈希。
    fn matches(&self, size: u64, mtime: Option<u128>, expected_sha: &str) -> bool {
        self.mtime.is_some()
            && self.mtime == mtime
            && self.size == size
            && self.sha256 == expected_sha
    }
}

/// 校验记录：`文件名 -> Verified`。
///
/// 进程内缓存一份（避免每次查询都读盘），同时落盘到模型目录下，重启后
/// 依然免去重新哈希。
static VERIFIED: Mutex<Option<HashMap<String, Verified>>> = Mutex::new(None);

/// 校验记录文件（放在模型根目录下，随模型一起被 `delete_all` 清掉）。
fn verified_path() -> PathBuf {
    models_root().join("verified.txt")
}

/// 读出落盘的校验记录。
fn load_verified() -> HashMap<String, Verified> {
    let mut map = HashMap::new();
    let Ok(text) = fs::read_to_string(verified_path()) else {
        return map;
    };
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(name), Some(size), Some(mtime), Some(sha)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(size), Ok(mtime)) = (size.parse::<u64>(), mtime.parse::<u128>()) else {
            continue;
        };
        map.insert(
            name.to_string(),
            Verified {
                size,
                mtime: Some(mtime),
                sha256: sha.to_string(),
            },
        );
    }
    map
}

/// 把校验记录写回磁盘。
///
/// 写失败不影响功能 —— 只是下次要重新哈希一遍。
fn persist_verified(map: &HashMap<String, Verified>) {
    let mut text = String::new();
    for (name, v) in map {
        let mtime = v.mtime.unwrap_or(0);
        text.push_str(&format!("{name}\t{}\t{mtime}\t{}\n", v.size, v.sha256));
    }
    let _ = crate::atomic_file::write_atomic(&verified_path(), text.as_bytes());
}

/// 取出校验记录表（首次访问时从磁盘载入）。
fn with_verified<R>(f: impl FnOnce(&mut HashMap<String, Verified>) -> R) -> R {
    let mut guard = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(load_verified());
    }
    f(guard.as_mut().expect("刚初始化过"))
}

/// 文件的大小与修改时间。文件不存在时返回 `None`。
fn file_stamp(path: &Path) -> Option<(u64, Option<u128>)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Some((meta.len(), mtime))
}

/// 把一个已校验通过的文件记进记录表。
fn record_verified(spec: &ModelSpec, path: &Path) {
    let Some((size, mtime)) = file_stamp(path) else {
        return;
    };
    with_verified(|map| {
        map.insert(
            spec.name.to_string(),
            Verified {
                size,
                mtime,
                sha256: spec.sha256.to_string(),
            },
        );
        persist_verified(map);
    });
}

/// 下载进度回调。`(文件名, 已下载字节, 总字节)`。
///
/// 带 `+ Send` 约束是必需的：下载跑在异步任务里，回调要跨 await 存活，
/// 而裸 `dyn FnMut` 不是 `Send`。
pub type ProgressFn<'a> = &'a mut (dyn FnMut(&str, u64, u64) + Send);

/// 下载一个模型文件，逐个尝试候选源。
///
/// 成功返回 `Ok(())`；所有源都失败返回 `Err`，错误信息里带上每个源的失败原因。
///
/// 这是异步函数：reqwest 的流式下载要在异步运行时里跑，调用方用
/// `tauri::async_runtime::spawn` 驱动。
pub async fn download_one(spec: &ModelSpec, progress: ProgressFn<'_>) -> Result<(), String> {
    let dest = model_path(spec);

    if is_ready(spec) {
        // 已经就绪（含上次下载完成但没来得及清理的情况），不重复下载。
        progress(spec.name, spec.size, spec.size);
        return Ok(());
    }

    let dir = (spec.dir)();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建模型目录 {}: {e}", dir.display()))?;

    // 目标存在但哈希不对 —— 可能是上次下载中断的残留。删掉重来。
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }

    let tmp = dest.with_extension("part");
    let _ = fs::remove_file(&tmp);

    let client = reqwest::Client::builder()
        .user_agent("MiniTC/1.0 (subtitle model downloader)")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败: {e}"))?;

    let mut errors: Vec<String> = Vec::new();

    for source in spec.sources {
        match download_from(&client, source, spec, &tmp, progress).await {
            Ok(()) => {
                // 校验通过才落到最终路径。
                match sha256_file(&tmp) {
                    Ok(actual) if actual == spec.sha256 => {
                        fs::rename(&tmp, &dest).map_err(|e| {
                            let _ = fs::remove_file(&tmp);
                            format!("无法写入 {}: {e}", dest.display())
                        })?;
                        // 刚算过哈希 —— 记下来，省掉后续状态查询重算一遍。
                        record_verified(spec, &dest);
                        progress(spec.name, spec.size, spec.size);
                        return Ok(());
                    }
                    Ok(actual) => {
                        let _ = fs::remove_file(&tmp);
                        errors.push(format!(
                            "{}: 校验不符（期望 {}，实得 {}）",
                            short_source(source),
                            &spec.sha256[..12],
                            &actual[..12.min(actual.len())]
                        ));
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&tmp);
                        errors.push(format!("{}: {e}", short_source(source)));
                    }
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                errors.push(format!("{}: {e}", short_source(source)));
            }
        }
    }

    Err(format!(
        "所有下载源均失败（{}）：\n  {}",
        spec.name,
        errors.join("\n  ")
    ))
}

/// 从一个源下载到临时文件，边下边回传进度。
async fn download_from(
    client: &reqwest::Client,
    url: &str,
    spec: &ModelSpec,
    tmp: &Path,
    progress: ProgressFn<'_>,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    // Content-Length 缺失时用 spec 里的预期大小兜底，进度条仍能显示百分比。
    let total = resp.content_length().unwrap_or(spec.size);

    let mut file = fs::File::create(tmp).map_err(|e| format!("无法创建临时文件: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut stream = resp.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("读取数据失败: {e}"))?;
        file.write_all(&chunk)
            .map_err(|e| format!("写入失败: {e}"))?;
        downloaded += chunk.len() as u64;
        progress(spec.name, downloaded, total);
    }

    file.flush().map_err(|e| format!("刷新失败: {e}"))?;
    Ok(())
}

/// 把源 URL 缩成便于阅读的短名。
fn short_source(url: &str) -> String {
    if url.contains("modelscope.cn") {
        "ModelScope".into()
    } else if url.contains("hf-mirror.com") {
        "HF 镜像".into()
    } else if url.contains("huggingface.co") {
        "HuggingFace".into()
    } else if url.contains("github.com") {
        "GitHub".into()
    } else {
        url.chars().take(40).collect()
    }
}

/// 删除整个模型目录。
pub fn delete_all() -> Result<(), String> {
    let root = models_root();
    if root.exists() {
        fs::remove_dir_all(&root).map_err(|e| format!("删除模型目录失败: {e}"))?;
    }
    // 校验记录随模型目录一起没了，但内存里的那份还在 —— 清掉，否则下次
    // 状态查询会拿旧记录比对「不存在的新文件」，结论可能对不上。
    with_verified(|map| map.clear());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lowercase_padded() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(hex(&[]), "");
    }

    #[test]
    fn short_source_labels_known_hosts() {
        assert_eq!(
            short_source("https://www.modelscope.cn/api/v1/models/x/repo"),
            "ModelScope"
        );
        assert_eq!(
            short_source("https://hf-mirror.com/a/b/resolve/main/c"),
            "HF 镜像"
        );
        assert_eq!(short_source("https://github.com/a/b"), "GitHub");
    }

    #[test]
    fn model_paths_live_under_minitc_models() {
        let p = model_path(&SENSE_VOICE_MODEL);
        assert!(p.to_string_lossy().contains(".minitc"));
        assert!(p.to_string_lossy().contains("models"));
        assert!(p.ends_with("model.int8.onnx"));
    }

    #[test]
    fn all_models_have_distinct_destinations() {
        let mut paths: Vec<String> = ALL_MODELS
            .iter()
            .map(|s| model_path(s).to_string_lossy().to_string())
            .collect();
        paths.sort();
        let before = paths.len();
        paths.dedup();
        assert_eq!(before, paths.len(), "模型落盘路径必须互不相同");
    }

    // ── 校验记录的缓存 ──
    //
    // 背景：状态查询会被频繁调用（打开插件面板、每次预览视频、每次切开关）。
    // 每次都重算 239 MB 的 SHA-256，debug 构建实测要 3.3 秒 —— 面板在查完
    // 之前一直显示「未下载」，用户于是反复点「立即下载」。

    /// 造一个临时文件，返回 (路径, 内容)。
    fn temp_file(name: &str, body: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("minitc-asr-dl-{name}"));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("model.bin");
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn verified_matches_only_when_size_and_mtime_agree() {
        let v = Verified {
            size: 10,
            mtime: Some(123),
            sha256: "abc".to_string(),
        };
        assert!(v.matches(10, Some(123), "abc"));
        // 大小变了 → 记录失效
        assert!(!v.matches(11, Some(123), "abc"));
        // 修改时间变了 → 记录失效
        assert!(!v.matches(10, Some(124), "abc"));
        // 期望哈希变了（模型升级）→ 记录失效
        assert!(!v.matches(10, Some(123), "def"));
    }

    #[test]
    fn verified_treats_missing_mtime_as_never_matching() {
        let v = Verified {
            size: 10,
            mtime: None,
            sha256: "abc".to_string(),
        };
        // 取不到修改时间 → 每次都得重算哈希，不能靠记录下结论。
        assert!(!v.matches(10, None, "abc"));
    }

    #[test]
    fn verified_records_round_trip_through_the_table() {
        let path = temp_file("roundtrip", b"hello");
        let (size, mtime) = file_stamp(&path).unwrap();

        let mut map = HashMap::new();
        map.insert(
            "model.bin".to_string(),
            Verified {
                size,
                mtime,
                sha256: "abc".to_string(),
            },
        );
        let got = map.get("model.bin").unwrap();
        assert!(got.matches(size, mtime, "abc"));
        assert_eq!(got.size, 5);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn file_stamp_reports_none_for_missing_file() {
        assert!(file_stamp(Path::new("definitely-not-here-xyz.bin")).is_none());
    }
}
