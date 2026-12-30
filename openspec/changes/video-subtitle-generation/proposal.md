# Proposal: 视频语音自动识别生成中文字幕

## 背景

mini-tc 的视频预览已有一套完整的字幕管道：`src/components/VideoPreview.vue` 能解析 srt/vtt/ass 三种格式，`src/subtitleGate.js` 的 `subtitleCandidates()` 会自动扫描视频同目录、挑出与视频同名的字幕文件并在「字幕轨道」下拉里列出。用户手动放一个 `movie.srt` 到 `movie.mp4` 旁边，预览立刻就能显示。

缺的是「字幕从哪来」。目前只能由用户自己准备字幕文件。需求是：对视频里的语音做本地离线识别，自动生成中文字幕文件。

### 已有的前置条件

- 字幕渲染与轨道选择**已存在且可复用**，无需改动。产出物只要落在视频同目录、且与视频同名，现有探测逻辑零改动即可识别。
- 后端 `src-tauri/src/videometa.rs` 已自研解析 MP4/MKV/AVI/FLV 的容器结构，能读出音轨编码、采样率、声道数，但**不解码音频**。
- `~/.minitc/` 已是配置根目录，`src-tauri/src/atomic_file.rs` 提供了原子写盘工具。

### 引擎选型（已实测）

中文场景下 Whisper 系明显吃亏。同一批 184 段中文测试集、同机 CPU 微平均字错率（CER）：

| 方案 | 中文 CER | 体积 | CPU 速度 | 备注 |
|------|---------|------|---------|------|
| **SenseVoice int8** | **8.0%** | 228 MB | ~27× 实时 | 非自回归，自带标点与数字规整 |
| Paraformer | 9.9% | 237 MB | ~27× 实时 | 工业级中文 |
| whisper.cpp small | 22.1% | 244 MB | 较慢 | 中文是弱项 |
| whisper.cpp large-v3-turbo | 23.2% | 809 MB+ | 更慢 | 仍不敌 SenseVoice |

选定 **sherpa-onnx crate 2.0.4**（Apache-2.0，crates.io 月下载 117 万）承载 SenseVoice + Silero VAD。选它而非 whisper-rs 的理由：

- whisper-rs 需要编译 C++（cmake + bindgen），本机与 CI 均未安装 cmake；sherpa-onnx 默认**静态链接**并由 build.rs 自动下载预编译归档，CI 零额外工具链配置。
- sherpa-onnx 官方自带 `generate-subtitles.py` 参考实现，「VAD 切段 → 逐段识别 → 出 SRT」是官方盖章的流程。
- SenseVoice 在 sherpa-onnx 下会给出 token 级起点时间戳，配合 VAD 段起始位置可拼出全局时间轴。

### 本机实测结果（独立探针工程，已验证）

在临时目录建独立 Rust 工程实测，非纸面推演：

| 指标 | 实测值 |
|------|-------|
| 静态链接后二进制体积 | 19.0 MB（含 onnxruntime，模型不含） |
| 识别速度 | RTF 0.037，约 27× 实时（5.59s 音频耗时 0.21s） |
| 模型加载耗时 | 0.95s |
| 228 MB 模型下载 | ModelScope 实测 9.8s（24 MB/s） |
| 模型 SHA-256 | 与上游官方公布值逐字节一致 |
| 实际识别输出 | `开饭时间早上9点至下午5点。` + token 时间戳 `0.72/0.96/1.26…` |
| VAD 分段输出 | `00:00:00,710 --> 00:00:05,158` |

## 目标

1. 用户在「配置 → 插件设置」中启用语音识别后，模型自动下载到 `~/.minitc/models/`，**不进入安装包**。
2. 下载具备国内镜像自动择优与失败回退能力，模型文件经 SHA-256 校验。
3. 提供「自动生成」开关：开启后预览视频即自动触发识别，用户无需额外点击；关闭时退回右键菜单手动触发。
4. 识别结果以 `.srt` 写入视频同目录、文件名与视频同名，**现有字幕探测逻辑零改动即可显示**。
5. 已存在同名字幕时跳过识别，不重复消耗算力。
6. 识别在后台线程执行，带进度回传，可取消。

## 非目标

- **不做实时/流式字幕**。技术上可行（`OnlineRecognizer` 只要求持续喂 PCM，可跟随播放进度），但 SenseVoice 无增量结果，实测确认只能整段出字；改用流式 zipformer 会让中文 CER 从 3.63% 退化到 7.76%，且需额外下载 200 MB+ 的 encoder/decoder/joiner 三件套。离线识别 27× 实时的速度意味着用户点开视频时后台已在算、播到 30 秒时字幕早已就绪，实时流式在本地文件场景是伪需求。
- 不做说话人分离。
- 不做字幕编辑器。生成物是标准 `.srt`，用户可用任何外部工具编辑。
- 不做字幕嵌入（烧录进视频）。
- 不做云端 ASR，不引入 API key 与联网依赖。
- **macOS 暂不支持**（详见「平台支持」）。
- 不做多语言识别界面（引擎支持 zh/en/ja/ko/yue，但界面只暴露中文/自动）。

## 平台支持

本期**只做 Windows**。macOS 与 Linux 留待后续单独处理。

| 平台 | 状态 | 原因 |
|------|------|------|
| **Windows x64** | 本期实现 | 已实测链接通过、识别正确 |
| macOS | 暂不支持 | 见下方四条依据；代码结构已预留（依赖用 `[target.'cfg(windows)'.dependencies]` 限定，stub 分支已就位），后续补链接逻辑即可 |
| Linux | 暂不支持 | 项目当前发布矩阵不含 Linux；sherpa-onnx 虽有 linux 静态归档，但本期不验证 |

### macOS 暂不支持的依据

不是「可能有风险」，而是已确认的硬伤：

1. **release 构建链接失败**。Rust 链接时传 `-nodefaultlibs`，clang 的 `libclang_rt.osx.a` 不会自动加入；而 onnxruntime 的 CoreML 代码含 `@available` 检查，会降级为对 `___isPlatformVersionAtLeast` 的调用。Rust std 自 Rust 1.91 起提供该符号的弱定义，但 release profile 的 LTO 会丢弃未被 Rust 代码引用的弱定义 —— 于是 **dev 构建能过、release 构建报 undefined symbol**。多个 ORT + Rust 项目（docling-onnx、ort-sys、aidaemon、omnimem）都踩到过这个坑并各自写了 build.rs 绕过。
2. **sherpa-onnx-sys 自身不补这些链接项**。其 build.rs 在 macOS 上只加 `c++` 与 `Foundation`，不加 `CoreML` 框架、不加 `clang_rt.osx`。绕过第 1 条需要我们自己写 build.rs 补链接逻辑，并处理 `rustc-link-arg` 不传递给依赖包的问题。
3. **运行时 libc++ 符号缺失**。静态链接会把 onnxruntime 的 C++ 代码编进可执行文件，其中可能调用只有较新 macOS 的 libc++ 才有的符号（如 `std::to_chars(double)` 需 macOS 13.3+）。表现为旧系统上启动即崩（`Namespace DYLD, Code 4 Symbol missing`）。
4. **官方预编译归档不含 CoreML EP**，即使修好链接也只能跑 CPU，且 arm64 slice 继承 universal2 构建的 ORT，实测比 arm64-only 慢约 3 倍。

### 平台隔离的做法

依赖声明下沉到 `[target.'cfg(windows)'.dependencies]`：

```toml
[target.'cfg(windows)'.dependencies]
sherpa-onnx = "2.0.4"
symphonia = { version = "0.5", features = ["isomp4", "aac", "mkv", "mp3", "pcm", "wav"] }
rubato = "0.16"
```

**这一点已被实测验证**：用 `cargo metadata --filter-platform x86_64-apple-darwin` 解析同一份 `Cargo.toml`，`sherpa-onnx` / `sherpa-onnx-sys` / `symphonia` 全部不在 macOS 的依赖树里。因此：

- macOS / Linux 构建**不会**触发 `sherpa-onnx-sys` 的 build.rs，**不会**下载 130 MB 的预编译归档，CI 不会因此变慢或失败。
- onnxruntime 不参与链接，那两个平台的二进制体积与现在完全一致。
- 现有功能（文件管理、预览、字幕渲染等）完全不受影响。

代码层面，`asr/mod.rs` 用 `#[cfg(windows)]` / `#[cfg(not(windows))]` 分成两支：Windows 走 `real.rs`，其它平台走 `platform::stub`，命令照常注册但返回「当前平台暂不支持」。这样即便前端逻辑有漏洞调到了命令，也只是拿到一个明确错误，不会 panic。前端再用 `asr_supported()` 决定是否显示入口。

> **注**：`sha2` / `reqwest` / `futures-util` 放在通用 `[dependencies]` 段 —— 下载器不碰 sherpa-onnx，各平台都需要它们。

## 验收标准

- [ ] 「配置」菜单下新增「插件设置」入口，独立于通用设置 / 文件预览设置 / 快捷键设置。
- [ ] 插件设置含「启用语音识别」总开关。开启后**立即开始下载**模型，不弹二次确认。
- [ ] 模型下载到 `~/.minitc/models/`，安装包内不含任何模型文件。
- [ ] 下载源按 ModelScope → HF 镜像 → GitHub Release 顺序自动回退；任一源失败自动换下一个并记录原因。
- [ ] 下载的 `model.int8.onnx` 与 `tokens.txt` 经 SHA-256 校验通过后才被使用；校验失败则删除并换源重试。
- [ ] 插件设置显示模型状态（未下载 / 下载中 xx% / 已就绪 / 下载失败）与「删除模型」入口。
- [ ] 「自动生成」开关开启时，预览视频自动触发识别，用户无需点击；关闭时不自动触发。
- [ ] 视频同目录已存在同名字幕时跳过识别。
- [ ] 识别在后台线程运行，不阻塞 UI；预览面板显示识别进度。
- [ ] 识别完成后生成 `<视频名>.srt` 于视频同目录，预览的字幕轨道下拉里出现该轨道并可正常显示。
- [ ] 识别过程可取消，取消后不写半成品文件。
- [ ] Windows 下从源码构建链接通过、识别结果正确；macOS 下构建通过但功能不可见（不显示入口，不影响其他功能）。
- [ ] 不新增 npm 依赖。

## 范围之外但已预留

- 插件设置面板按「插件」概念组织，后续可加入其它插件（如图片 OCR），本期只放字幕生成一项。
- 模型目录固定为 `~/.minitc/models/`，后续若需让用户自选目录，在设置里加一行路径配置即可，不影响模型管理逻辑。
