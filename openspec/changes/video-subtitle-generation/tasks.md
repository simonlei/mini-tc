# Tasks: 视频语音自动识别生成中文字幕

> 拆分原则：每个任务可独立交付、可独立验证，预计单任务工作量控制在 2 小时内。共 8 个任务。
>
> **状态**：Task 1–7 已实现并验证；Task 8 的文档部分待做。

## Task 1：接入依赖，链接验证（地基）✅

**涉及文件**：`src-tauri/Cargo.toml`、`src-tauri/src/lib.rs`、`src-tauri/src/asr/`（新建）

**内容**：
- [x] `Cargo.toml` 新增依赖，**下沉到 target 段**把 macOS / Linux 排除：
  ```toml
  [target.'cfg(windows)'.dependencies]
  sherpa-onnx = "2.0.4"
  symphonia = { version = "0.5", features = ["isomp4", "aac", "mkv", "mp3", "pcm", "wav"] }
  rubato = "0.16"
  ```
  通用段加 `sha2` / `reqwest`（含 `stream` feature）/ `futures-util`。
- [x] 确认 `sha2`、`reqwest`、`futures-util` 已在 `Cargo.lock` 中（来自 tauri-plugin-updater），显式声明不增加编译量。
- [x] `src-tauri/src/lib.rs` 新增 `pub mod asr;` 并注册 6 个命令。
- [x] 用 `cargo metadata --filter-platform x86_64-apple-darwin` 验证：macOS 的依赖树里 **不含** `sherpa-onnx` / `sherpa-onnx-sys` / `symphonia` → 不会下载 130 MB 归档，onnxruntime 不进二进制。

**验证结果**：链接通过，二进制增加 19 MB（实测）。`cargo check` 零错误零警告。

---

## Task 2：音频抽取（视频 → 16k 单声道 PCM）✅

**涉及文件**：`src-tauri/src/asr/audio.rs`

**内容**：
- [x] symphonia 解封装 + 解码 → 原始采样率的单声道 f32。
- [x] 立体声下混为单声道（多通道取平均）。
- [x] rubato 重采样到 16 kHz。
- [x] 顺序：**先下混再重采样**。
- [x] 处理 `Error::IoError(UnexpectedEof)` —— 部分解复用它表示流结束。
- [x] 无音轨时返回明确错误。
- [x] **声道数从解码后的 `spec.channels.count()` 取**，不用 `params.channels` —— mp4+AAC 的 esds 不填 channels（见 design.md 踩坑 7）。
- [x] **解码守卫**：连续解码失败 1000 次 → 报错中止；采样总数超「文件大小 × 16」→ 报错中止（见 design.md 踩坑 6）。

**验证结果**：真实 mp4（AAC 44100Hz）探测到并解码出 11.52s 音频；wav 端到端识别成功。

---

## Task 3：识别管线（VAD → 识别 → SRT）✅

**涉及文件**：`src-tauri/src/asr/recognize.rs`

**内容**：
- [x] 持有 `OfflineRecognizer`（`Mutex<Option<...>>`），避免每文件重复加载 228 MB 模型。
- [x] `VoiceActivityDetector`，参数对齐官方 `generate-subtitles.py`。
- [x] **按 512 样本分块喂入 VAD**（整块喂会漏掉绝大部分语音）。
- [x] 每段识别 → 文本；段起止时间 = `seg.start()/16000` 与 `seg.samples().len()/16000`。
- [x] 末尾 `vad.flush()`。
- [x] `format_srt_time()` → `HH:MM:SS,mmm`。
- [x] 组装 SRT；空文本的段跳过。

**验证结果**：5.59s 音频 → 一条字幕 `00:00:00,710 --> 00:00:05,158`，文本 `开饭时间早上9点至下午5点。`，耗时 1.21s。

---

## Task 4：模型下载器 ✅

**涉及文件**：`src-tauri/src/asr/download.rs`

**内容**：
- [x] 三个文件的清单与 SHA-256 常量（已与上游官方值逐字节核对）。
- [x] 目录 `~/.minitc/models/{sense-voice,vad}/`。
- [x] 每个文件配多个候选源，逐个尝试。
- [x] reqwest 流式下载 + 增量 SHA-256。
- [x] 校验通过才 rename 到最终路径；不通过删临时文件换下一个源。
- [x] 已就绪则跳过（幂等）。
- [x] 进度回传 `asr://download-progress`。
- [x] 全部成功/失败发 `asr://download-done`。

**验证结果**：三个模型从 ModelScope 下载完成，SHA-256 与常量一致（SenseVoice 228MB 用 9.5s，24 MB/s）。

---

## Task 5：后端命令与事件 ✅

**涉及文件**：`src-tauri/src/asr/commands.rs`、`src-tauri/src/asr/mod.rs`

**内容**：
- [x] 平台 gate：非 Windows 走 stub，返回「当前平台暂不支持语音识别」。
- [x] `asr_supported()` / `asr_model_status()` / `download_asr_model()` / `delete_asr_model()` / `generate_subtitle()` / `cancel_subtitle_generation()`。
- [x] 下载跑在 `tauri::async_runtime::spawn`（reqwest 的流式下载要异步运行时）。
- [x] 识别跑在后台线程，`catch_unwind` 兜 panic（否则前端永远等不到 done 事件）。
- [x] 取消标志在识别循环里检查。
- [x] 写文件用 `atomic_file::write_atomic`。
- [x] 目标 `.srt` 已存在 → 返回该路径，不覆盖用户文件。
- [x] 同一时刻只跑一个识别任务。
- [x] 模型被删时 `reset_engine()` 丢弃缓存的引擎。

---

## Task 6：插件设置面板 ✅

**涉及文件**：`src/components/PluginSettingsDialog.vue`（新建）、`src/App.vue`、`src/asrApi.js`（新建）

**内容**：
- [x] 声明式 schema 模式（与 `GeneralSettingsDialog.vue` 一致）。
- [x] 「启用语音识别」toggle —— 打开时**立即**下载，不弹确认。
- [x] 「自动生成字幕」toggle —— 默认 true。
- [x] 模型状态区：未下载 / 下载中（进度条）/ 已就绪 / 下载失败（可重试）/ 删除模型。
- [x] 订阅 `asr://download-progress` 与 `asr://download-done`；卸载时解绑。
- [x] 「配置」菜单新增「插件设置」入口。
- [x] 持久化到 `app-config.json`：`asrEnabled`（默认 false）、`asrAutoGenerate`（默认 true）。
- [x] 打开面板时调 `asr_model_status()` 拉真实状态。

---

## Task 7：自动生成接入预览 ✅

**涉及文件**：`src/components/VideoPreview.vue`、`src/asrGate.js`（新建）

**内容**：
- [x] `loadVideo()` 里在字幕探测之后判断触发条件。
- [x] **并发守卫** `asrGate`（与 `subtitleGate` 同构：对象身份而非序号）。
- [x] 写文件不受 gate 约束；把字幕加进轨道列表受 gate 约束。
- [x] 识别完成后重跑 `detectSubtitles()`，新字幕自动进轨道。
- [x] 进度显示：订阅 `asr://recognition-progress`，预览顶部细进度条。
- [x] 识别失败在预览内提示。
- [x] 卸载时 `asrGate.reset()` + 解绑事件监听。

**判据脚本**：
- [x] `scripts/asr-gate-check.mjs` —— 55 项（纯逻辑 + 对照臂 + 静态断言）。
- [x] `scripts/asr-gate-mutation.mjs` —— 13 个变异全部被捕获，0 存活。
- [x] 已接入 `npm test`。

---

## Task 8：CI、打包与文档 ⏳

**涉及文件**：`.github/workflows/release.yml`、`README.md`、`INTERNALS.md`、`KNOWN-ISSUES.md`

**内容**：
- [x] `openspec/` 三件套（proposal / design / tasks），design.md 记录了 10 条踩坑。
- [ ] `README.md`：在「预览」章节补充字幕自动生成功能说明；在「下载与安装」提及模型为运行时下载。
- [ ] `INTERNALS.md`：新增「语音识别字幕」章节，记录 —— ① 引擎选型依据（中文 CER 对比表）；② 实测数据（RTF、体积、下载速度）；③ VAD 必须按 512 样本分块喂入；④ symphonia 0.5 的 API 差异；⑤ 畸形文件解码守卫；⑥ macOS 排除的四条依据；⑦ 本地构建需要 `SHERPA_ONNX_ARCHIVE_DIR` 的说明。
- [ ] `KNOWN-ISSUES.md`：记录 macOS 暂不支持（附上四条依据链接）。
- [ ] CI 验证 Windows 构建链接通过（需在 CI 环境跑，本地已验证）。
- [ ] 记录二进制体积变化（+19 MB），确认安装包体积可接受。

---

## 诊断工具（附加）

**涉及文件**：`src-tauri/examples/asr_probe.rs`、`src-tauri/examples/probe_audio.rs`

- [x] `asr_probe` —— 端到端跑「抽音轨 → VAD → 识别 → 写 SRT」，绕开前端定位问题。
- [x] `probe_audio` —— 只看音轨能否解出（轨道信息 + 时长 + rms/peak），区分「容器读不了」与「音频里没人说话」。

## 依赖关系

```
Task 1 ──→ Task 2 ──→ Task 3 ──→ Task 5 ──→ Task 7
   │                                    ↑
   └──────────→ Task 4 ─────────────────┘
                    │
                    ↓
                 Task 6
```

- Task 1 是所有任务的地基，必须先做。✅
- Task 2/3/4 相互独立，可并行。✅
- Task 5 需要 2/3/4 的产物。✅
- Task 6 依赖 Task 4/5 的命令。✅
- Task 7 依赖 Task 5 的命令与 Task 6 的设置项。✅
- Task 8 的文档部分待做。⏳
