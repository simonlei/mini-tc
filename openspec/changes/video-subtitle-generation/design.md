# Design: 视频语音自动识别生成中文字幕

配套 `proposal.md`。本文给出实现决策与依据。

## 目录

- [总体架构](#总体架构)
- [后端：ASR 模块](#后端asr-模块)
- [后端：模型下载器](#后端模型下载器)
- [平台条件编译](#平台条件编译)
- [前端：插件设置面板](#前端插件设置面板)
- [前端：自动生成触发](#前端自动生成触发)
- [关键实现约束](#关键实现约束)
- [踩过的坑](#踩过的坑)

## 总体架构

```
┌─ 前端 ────────────────────────────────────────────┐
│ 配置 → 插件设置                                    │
│   [x] 启用语音识别  → 触发下载                    │
│   [ ] 自动生成字幕  → 预览视频时自动识别           │
│   模型状态: 未下载 / 下载中 45% / 已就绪           │
│                                                    │
│ VideoPreview.vue                                   │
│   预览视频 → 若开启自动生成且模型就绪             │
│            → invoke('generate_subtitle')          │
│            → 监听进度事件 → 显示进度条            │
│            → 完成 → 重载字幕轨道（现有逻辑）       │
└────────────────────────┬───────────────────────────┘
                         │ Tauri IPC
┌─ 后端 (Rust) ─────────▼───────────────────────────┐
│ asr/mod.rs        引擎封装 + 平台 gate              │
│ asr/recognize.rs  VAD → 识别 → SRT                 │
│ asr/download.rs   多镜像回退下载 + SHA-256 校验     │
│ asr/audio.rs      symphonia 抽音轨 → 16k 单声道 f32 │
└────────────────────────────────────────────────────┘
        │                    │
        ↓                    ↓
~/.minitc/models/       视频同目录
  model.int8.onnx        <视频名>.srt
  tokens.txt               ↓
  silero_vad.onnx      现有 subtitleCandidates() 探测
                            ↓
                       预览字幕轨道直接显示
```

**关键设计点**：产出物落在视频同目录且与视频同名，命中 `subtitleCandidates()` 已有的同名匹配规则（`stem === base || stem.startsWith(base + ".")`），因此**前端字幕渲染部分零改动**。

## 后端：ASR 模块

新增 `src-tauri/src/asr/`，四个文件：

| 文件 | 职责 |
|------|------|
| `mod.rs` | 平台 gate、引擎持有者（`Mutex<Option<Recognizer>>`）、公共 API |
| `audio.rs` | symphonia 解码音轨 → 16 kHz 单声道 f32 |
| `recognize.rs` | VAD 分段 → 逐段识别 → 生成 SRT 文本 |
| `download.rs` | 多镜像回退下载、进度回传、SHA-256 校验 |

### 依赖选型

```toml
sherpa-onnx = "2.0.4"                                    # 静态链接，build.rs 自动下预编译库
symphonia = { version = "0.5", features = ["isomp4", "aac", "mkv", "mp3", "pcm", "wav"] }
sha2 = "0.10"                                             # 模型校验
```

**symphonia 的 feature 必须显式开**。其默认 feature 只含 wav/mkv/ogg/mp3，**不含 `isomp4` 与 `aac`** —— 而 mp4 是最常见的视频容器，mp4 里的音频几乎都是 AAC。不开这两个 feature，mp4 会直接探测失败。

`symphonia` 是 MPL-2.0，与本项目 MIT 兼容（MPL 是文件级 copyleft，作为依赖使用无冲突）。

`sha2` 与 `reqwest` 在 `Cargo.lock` 中已作为传递依赖存在（来自 tauri-plugin-updater），显式声明后不增加编译量。

### 引擎持有与并发

`OfflineRecognizer` 创建一次即持有（实测 0.95s），避免每个文件重复加载 228 MB 模型。用 `Mutex<Option<Recognizer>>` 保护：

- 识别任务本身在独立线程跑，串行消费识别器（ONNX Runtime session 非线程安全）。
- 同一时刻只允许一个识别任务；重复触发时复用已在跑的（同文件）或拒绝（不同文件）。

### 音频抽取（audio.rs）

`symphonia` 探测容器 → 取第一条音轨 → 解码为 f32 → 立体声下混为单声道 → 重采样到 16 kHz。

重采样用 `rubato` crate（纯 Rust FFT 重采样器）。注意顺序：**先下混再重采样**（立体声平均比先重采样再下混省一半算力，且视觉/听觉上更接近原始单声道语音）。

**不必严格对齐 16 kHz**：`accept_waveform()` 接受任意采样率并内部重采样。但自己重采样能避免把 48 kHz 数据全量喂进 FBM 前端（内存与带宽浪费），且 VAD 要求 16 kHz 输入，所以音频抽取阶段就转好。

### 识别流程（recognize.rs）

```
读音轨 → 16k mono f32
  ↓ 按 512 样本分块喂入 VAD
  ↓ 每块后 drain 已完成的语音段
  ↓ 每段: OfflineRecognizer::decode → text
  ↓ 段起止时间 = seg.start() / 16000, seg.samples().len() / 16000
  ↓ 组装 SRT
```

**VAD 参数**（对齐官方 `generate-subtitles.py`）：

| 参数 | 值 |
|------|-----|
| threshold | 0.2 |
| min_silence_duration | 0.25s |
| min_speech_duration | 0.25s |
| max_speech_duration | 5.0s |
| window_size | 512 |

### SRT 生成

```srt
1
00:00:00,710 --> 00:00:05,158
开饭时间早上9点至下午5点。

2
00:00:06,300 --> 00:00:09,400
下一句。
```

时间戳格式 `HH:MM:SS,mmm --> HH:MM:SS,mmm`。写出时用 `atomic_file.rs` 的原子写（同目录临时文件 + rename），避免中断产生半成品。

**同名冲突处理**：若目标 `.srt` 已存在，视为「已有字幕」直接跳过（对应验收标准「已存在同名字幕时跳过识别」），不覆盖用户文件。

## 后端：模型下载器

### 模型清单

| 文件 | 大小 | SHA-256 |
|------|------|---------|
| `model.int8.onnx` | 239,233,841 | `c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51` |
| `tokens.txt` | 315,894 | `f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc` |
| `silero_vad.onnx` | 643,854 | `9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6` |

三个哈希均已本机实测，与上游官方公布值逐字节一致。

### 目录结构

```
~/.minitc/models/
  sense-voice/
    model.int8.onnx
    tokens.txt
  vad/
    silero_vad.onnx
```

分两个子目录，便于将来加别的模型族。

### 镜像源与回退

每个文件配置多个候选 URL，按顺序尝试，失败（网络错误 / HTTP 非 2xx / 校验不通过）自动换下一个。

**`model.int8.onnx` 与 `tokens.txt`**（ModelScope 仓库 `pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue`）：

| 顺序 | 源 | 实测 |
|------|-----|------|
| 1 | ModelScope `api/v1/models/{repo}/repo?Revision=master&FilePath={file}` | **24 MB/s**，9.8s 下完 228 MB |
| 2 | HF 镜像 `hf-mirror.com/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main/{file}` | 3.9 MB/s |
| 3 | GitHub Release `csukuangfj/...` via HF 镜像同上 | 兜底 |

**`silero_vad.onnx`**（ModelScope 仓库 `xnnehang/k2-fsa-silero-vad`）：

| 顺序 | 源 | 实测 |
|------|-----|------|
| 1 | ModelScope `xnnehang/k2-fsa-silero-vad` | 1.45 MB/s，字节与官方完全一致 |
| 2 | GitHub Release `k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx` | 兜底 |

> **注意**：ModelScope 上 `iic/SenseVoiceSmall` 是 PyTorch 格式（`model.pt` 936 MB），**不可用**。必须用 `pengzhendong/...` 那个已转 ONNX 的仓库。下载源列表要写死具体仓库路径，不能泛指 `iic/SenseVoiceSmall`。

> **注意**：sherpa-onnx 的 `silero_vad.onnx` 与社区 `silero-vad-onnx` 仓库**不是同一个文件**（后者 2.3 MB，是 v4/v5 版本）。必须用 `k2-fsa` 的 643,854 字节版本。

### 下载实现

- `reqwest` 流式下载，边下边写临时文件 + 计算 SHA-256。
- 进度按已下载字节数回传，通过 Tauri event 推给前端。
- 校验通过才 rename 到最终路径；失败则删除临时文件并换下一个源。
- 目标文件已存在且哈希正确 → 跳过下载（支持断点续用，重复点击「下载」不会重下）。

### 总开关的下载时机

「启用语音识别」总开关打开时**立即开始下载**（用户已明确要求，不弹二次确认）。开关关闭时保留已下载的模型文件，不删除 —— 重新打开时若模型已就绪则直接可用。

## 平台条件编译

本期只做 Windows。macOS / Linux 走 stub：命令照常注册，但直接返回「当前平台暂不支持」，前端用 `asr_supported()` 决定是否显示入口。这样即使前端逻辑有漏洞调到了命令，也只是拿到一个明确错误，不会 panic。

**依赖必须用 target 限定**：

```toml
[target.'cfg(windows)'.dependencies]
sherpa-onnx = "2.0.4"
symphonia = { version = "0.5", features = ["isomp4", "aac", "mkv", "mp3", "pcm", "wav"] }
rubato = "0.16"
```

这一点已被实测验证（`cargo metadata --filter-platform x86_64-apple-darwin`）：`sherpa-onnx` / `sherpa-onnx-sys` / `symphonia` 全部不在 macOS 的依赖树里，因此：

- macOS / Linux **不会**触发 `sherpa-onnx-sys` 的 build.rs，**不会**下载 130 MB 的预编译归档。
- onnxruntime 不参与链接，那两个平台的二进制体积与现在完全一致。
- Cargo.lock 是所有平台共享一份（会包含 sherpa-onnx 条目），但构建时只有当前平台的依赖参与编译 —— 这是 Cargo 的正常行为，CI 也没有用 `--locked`，不会因此出问题。

代码结构：

```
asr/mod.rs
├── #[cfg(windows)]
│   mod real;          // 真正的实现，调用 sherpa-onnx
│   pub use real::*;
└── #[cfg(not(windows))]
    mod platform;      // 返回"暂不支持"
    pub use platform::*;
```

外部只调用 `asr::generate_subtitle()` / `asr::model_status()`，调用点无需 `#[cfg]`。

> `sha2` / `reqwest` / `futures-util` 放在通用 `[dependencies]` 段 —— 下载器不碰 sherpa-onnx，各平台都需要它们。

## 前端：插件设置面板

### 位置

「配置」菜单下新增「插件设置」，与「通用设置」「文件预览设置」「快捷键设置」并列。

### 与现有设置体系的关系

现有 `GeneralSettingsDialog.vue` 用声明式 schema（`GROUPS` 数组，每项含 `key`/`type`/`default`），前端渲染 + 持久化。

本功能的设置项比通用设置复杂（模型状态、下载进度、删除按钮），不适合塞进同一套 schema。因此**独立成一个 `PluginSettingsDialog.vue`**，但**复用** `GeneralSettingsDialog.vue` 的 schema 模式来管理「启用语音识别」「自动生成字幕」两个布尔项。

### 面板内容

```
插件设置
─────────────────────────────────
字幕生成                        [未下载]
  启用语音识别                  [开]
  自动生成字幕                  [开]

  模型下载
  [████████░░░░░░░░] 45%
  正在下载 model.int8.onnx (102 / 228 MB)

  已就绪时显示:
  SenseVoice int8 · 228 MB · 中文/粤语/英语
  [重新下载]  [删除模型]
─────────────────────────────────
```

### 持久化

存 `~/.minitc/app-config.json`，复用现有 `loadConfig("app-config")` / `saveConfig` 通道。键名：

| 键 | 类型 | 默认 | 含义 |
|----|------|------|------|
| `asrEnabled` | bool | false | 启用语音识别（打开即触发下载） |
| `asrAutoGenerate` | bool | true | 预览视频时自动生成 |

沿用 `GeneralSettingsDialog.vue` 的 `VIEW_PREFIX` 机制（`view.` 前缀走 viewState.js，其余走 app-config.json）。这两个键没有 `view.` 前缀，自然落到 app-config.json。

### 下载触发

前端在 `asrEnabled` 由 false 变 true 时调 `invoke('download_asr_model')`。后端内部检查模型是否已就绪，已就绪则直接返回。

进度通过 Tauri event `asr://download-progress` 回传，前端订阅。

## 前端：自动生成触发

### 触发点

`VideoPreview.vue` 的 `loadVideo()` 里，字幕探测完成后判断：

```
if (asrEnabled && asrAutoGenerate && 模型就绪 && 该视频无同名字幕) {
    invoke('generate_subtitle', { path })
}
```

### 复用现有字幕 gate

`src/subtitleGate.js` 的 `createSubtitleGate()` 已经在管「字幕探测的并发归属」。识别任务**必须用同一套 gate 语义**：换视频时，旧的识别任务结果不能落到新视频的轨道列表里。

实现上新增一个 `asrGate`（或复用同一个 gate 的 token 机制），规则一致：

- `begin()` 每次 `loadVideo()` 领新 token。
- 识别完成后 `lands(token)` 复核，不匹配则丢弃结果（不写文件？不 —— 识别任务是对**具体文件**跑的，与当前预览无关，写文件是安全的；但**不能**把结果加进当前预览的轨道列表）。

这里要分清两件事：

| 动作 | 是否受 gate 约束 | 理由 |
|------|----------------|------|
| 写 `.srt` 文件 | 否 | 任务绑定的是具体文件路径，与当前预览无关 |
| 把字幕加入轨道列表 | 是 | 只能加入当前预览对应文件的轨道 |

识别完成时若当前预览仍是同一文件，触发一次字幕重新探测（把新写好的 `.srt` 纳入轨道）。这可以复用 `detectSubtitles()` 的逻辑 —— 它本来就是「扫目录找同名字幕」，重跑一次即可发现新文件。

### 进度显示

识别进度通过 `asr://recognition-progress` 事件回传，在预览面板顶部显示一条细进度条（不打断播放）。

### 手动触发

右键菜单加「识别字幕（生成 SRT）」项。放在右键菜单而非预览工具条，因为识别是长任务（1 小时视频 CPU 上约 2 分钟），属于「对这个文件做一件事」而非「控制播放」。

## 关键实现约束

以下每一条都来自实测或官方文档，不是推测：

| 约束 | 来源 |
|------|------|
| VAD **必须按 512 样本分块喂入**，整块喂会漏掉绝大部分语音 | 本机实测：整块喂 5.59s 只切出最后 0.34s；改分块后正确切出完整语音 |
| `symphonia` 必须开 `isomp4` + `aac` feature | 默认 feature 不含这两项，mp4 会探测失败 |
| `Wave::read()` 收 `&str` 而非 `String` | 本机编译验证 |
| `wave.samples()` 返回 `&[f32]`，不是 `Option<Vec<f32>>` | 本机编译验证 |
| `OfflineRecognizer::create()` 返回 `Option`，不是 `Result` | 本机编译验证 |
| `result.timestamps` 是 `Option<Vec<f32>>` | 本机编译验证（sherpa-onnx 2.0.4 源码） |
| sherpa-onnx 静态链接后二进制 +19 MB | 本机实测 |
| `SenseVoice` 无增量结果，不能做实时流式 | 本机实测 + 移动端实测表 |
| 模型 SHA-256 必须校验后才使用 | 供应链安全 |

## 踩过的坑

### 1. sherpa-onnx-sys 的 build.rs 在代理环境下下载失败

本机实测报错：

```
Failed to download sherpa-onnx archive from
https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-win-x64-static-MT-Release-lib.tar.bz2:
Proxy failed to connect
```

build.rs 用 `ureq` 下载，不走系统代理配置。**CI 直连 GitHub 没问题**，但国内开发者本地构建会失败。

应对：

- 文档中说明可用 `SHERPA_ONNX_ARCHIVE_DIR` 指向本地归档目录（文件名须与自动下载时一致）。
- 归档 URL 已在归档的 README 里列出，开发者可自行下载后设置环境变量。
- 归档本身 130 MB（Windows），可用 `gh-proxy.com` 等镜像加速 —— 实测可达但速度仅 20-180 KB/s。

### 2. VAD 整块喂入漏语音

见「关键实现约束」第一条。症状具有迷惑性：识别本身完全正常（整段直喂识别器结果正确），只有 VAD 分段结果不对，容易误判为 VAD 模型问题。

### 3. 链接器裁剪导致体积测量失真

第一次测静态链接体积时，探针只引用了纯 Rust 结构体（`OfflineRecognizerConfig::default()`），链接器把全部原生符号裁掉了，测出 130 KB。必须真正调用到 `OfflineRecognizer::create()`（会拉入 onnxruntime 符号）才测得准值 19 MB。

### 4. ModelScope 仓库选错

`iic/SenseVoiceSmall` 是 PyTorch 格式（`model.pt` 936 MB），不可用于 onnxruntime。需用 `pengzhendong/sherpa-onnx-sense-voice-zh-en-ja-ko-yue`。

### 5. 平台支持的两个易混点

- sherpa-onnx **不提供** x86_64 macOS 的 CoreML EP。官方预编译归档不含 CoreML。
- 静态链接在 macOS 上会把 onnxruntime 的 C++ 代码编进可执行文件，其运行时 libc++ 符号需求（如 `std::to_chars(double)` 需 macOS 13.3+）成为应用自身的最低系统要求。

### 6. 畸形文件会让解码器死循环（已修复）

**症状**：一个 stsz 语义写错的 mp4 让 symphonia 的解复用器陷入 `next_packet()` 不断返回 `DecodeError` 的死循环。识别线程永远占着引擎锁，用户连「取消」都做不到 —— 实测挂死 15 分钟。

**根因**：原来的解码循环把 `DecodeError` 当成「跳过这一帧，继续」，但解复用器卡住时会**无限**返回这个错误，循环永远不结束。

**修复**（`asr/audio.rs`）：

1. **连续失败计数**：连续 `DecodeError` 超过 1000 次就放弃，返回「该文件的音轨已损坏，解码反复失败」。
2. **采样总数上限**：解码出的采样数超过「文件大小 × 16」就中止，返回明确错误。正常文件远在这个上限之内。

**修复后的实测**：同一个畸形 mp4 从「挂死 15 分钟」变成「1 秒内返回明确错误」。

这条不是假想 —— 用户手里有截断的下载、损坏的相机文件是很常见的。识别虽是后台任务，但它持有全局引擎锁，一个挂死的任务会让后续所有识别都排队等不到。

### 7. mp4 + AAC 的声道数拿不到

**症状**：真实 mp4 探测出来 `channels=None`，若按 1 声道兜底，立体声 AAC 会被当成单声道处理 —— 交错数据错位，解出来全是噪声。

**根因**：symphonia 0.5 的 `esds.fill_codec_params()` 只填 `codec` 与 `extra_data`，**不填 `channels`**。这是上游的已知限制，不是用法问题。

**修复**：声道数改从**解码出来的音频**取 —— `decoded.spec().channels.count()`。解码后的 spec 一定有真实声道数。

> mp4 用 PCM 采样条目（`sowt` / `twos`）时不受此限（`AudioCodecSpecific::Pcm` 会调 `with_channels`），但真实世界的 mp4 基本都是 AAC，所以必须按解码后的 spec 取。

### 8. symphonia 0.5 与 0.6+ 的 API 差异不小

按 0.6+ 的记忆写会编译不过。实际差异：

| 概念 | 0.5（本项目使用） | 0.6+ |
|------|-------------------|-------|
| `CodecParameters` | **结构体**（`params.codec` 是 `CodecType`） | 枚举（`CodecParameters::Audio(p)`） |
| 找音轨 | 遍历 `tracks()` 找 `codec != CODEC_TYPE_NULL` | `default_track(TrackType::Audio)` |
| 建解码器 | `get_codecs().make(&params, &DecoderOptions::default())` | `make_audio_decoder(&params, &AudioDecoderOptions::default())` |
| `SampleBuffer` | 在 `core::audio`，`new(duration, spec)` 收**帧数** | 在 `core::codecs::audio` |
| `Packet` 的 track_id | 私有字段，用 `packet.track_id()` 方法 | 公开字段 |
| `Hint` | 在 `core::probe` | 在 `core::formats::probe` |

### 9. rubato 0.16 的两个约束

- `FftFixedIn::new` 收 **5 个参数**：`(输入采样率, 输出采样率, 块大小, 子块数, 声道数)`。少传子块数会编译报错。
- `process()` 要求**每个声道都喂满块大小**的样本。某个声道给空切片会报 `Insufficient buffer size 0 for input channel 1, expected 1024` —— 静音声道也要给等长的零数组。

### 10. 进度回调的进度单位

一开始用「已完成的语音段数」，但前端不知道总共多少段，算不出百分比。改成「已处理的音频位置（秒）」+「音频总时长」，前端直接相除即可 —— `Audio::duration_secs` 因此有了用处，不是死字段。
