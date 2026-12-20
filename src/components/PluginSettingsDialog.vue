<template>
  <div class="plug-overlay" @click.self="$emit('close')">
    <div class="plug-dialog">
      <div class="plug-header">
        <span>插件设置</span>
        <button class="close-btn" @click="$emit('close')" title="关闭">✕</button>
      </div>

      <div class="plug-body">
        <!-- 字幕生成 -->
        <section class="plug-section">
          <div class="section-title">
            <span>字幕生成</span>
            <span class="section-hint">本地离线语音识别</span>
          </div>
          <p class="section-desc">
            用本地语音识别引擎把视频里的语音转成中文字幕，生成的
            <code>.srt</code> 保存在视频同目录，播放时自动加载。识别全程离线，
            不会上传任何内容。首次启用需要下载约 228 MB 的识别模型。
          </p>

          <div class="plug-row">
            <span class="row-label" title="启用后立即开始下载识别模型">启用语音识别</span>
            <label class="switch-row">
              <input
                type="checkbox"
                class="switch-input"
                :checked="local.asrEnabled"
                :disabled="!supported"
                @change="onToggleEnabled($event.target.checked)"
              />
              <span class="switch-box" aria-hidden="true"></span>
              <span class="switch-text">{{ local.asrEnabled ? "已开启" : "已关闭" }}</span>
            </label>
          </div>

          <div class="plug-row">
            <span
              class="row-label"
              title="开启后，预览视频时自动识别生成字幕，无需手动触发"
            >自动生成字幕</span>
            <label class="switch-row">
              <input
                type="checkbox"
                class="switch-input"
                :checked="local.asrAutoGenerate"
                :disabled="!local.asrEnabled"
                @change="setValue('asrAutoGenerate', $event.target.checked)"
              />
              <span class="switch-box" aria-hidden="true"></span>
              <span class="switch-text">{{ local.asrAutoGenerate ? "已开启" : "已关闭" }}</span>
            </label>
          </div>

          <!-- 模型状态 -->
          <div class="model-box">
            <div class="model-head">
              <span class="model-title">识别模型</span>
              <span class="model-state" :class="stateClass">{{ stateText }}</span>
            </div>

            <!-- 下载中 -->
            <div v-if="downloading" class="model-progress">
              <div class="bar">
                <div class="bar-fill" :style="{ width: percent + '%' }"></div>
              </div>
              <div class="model-note">
                正在下载 {{ progress.file }}（{{ fmtSize(progress.downloaded) }} /
                {{ fmtSize(progress.total) }}）
              </div>
            </div>

            <!-- 下载失败 -->
            <div v-else-if="downloadError" class="model-note error">
              {{ downloadError }}
              <button class="link-btn" @click="startDownload">重试</button>
            </div>

            <!-- 状态未知（还在查） -->
            <div v-else-if="!statusLoaded" class="model-note">
              正在检查模型状态…
            </div>

            <!-- 已就绪 -->
            <div v-else-if="installed" class="model-note">
              SenseVoice int8 · 中文 / 粤语 / 英语 · 模型目录 {{ modelRoot }}
            </div>

            <!-- 未下载 -->
            <div v-else class="model-note">
              模型尚未下载（约 228 MB，下载后保存在本机）。
              <button v-if="supported" class="link-btn" @click="startDownload">立即下载</button>
            </div>

            <div v-if="installed && !downloading" class="model-actions">
              <button class="mini-btn" @click="startDownload">重新下载</button>
              <button class="mini-btn danger" @click="removeModel">删除模型</button>
            </div>
          </div>

          <p v-if="!supported" class="section-desc warn">
            当前平台暂不支持语音识别（目前仅 Windows 可用）。
          </p>
        </section>
      </div>

      <div class="plug-footer">
        <button class="btn-secondary" @click="$emit('close')">取消</button>
        <button class="btn-primary" @click="save">确定</button>
      </div>
    </div>
  </div>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { listen } from "@tauri-apps/api/event";
import {
  asrModelStatus,
  asrSupported,
  deleteAsrModel,
  downloadAsrModel,
} from "../asrApi.js";
import { shouldStartDownload } from "../asrModelState.js";

// ── 配置项 ──
//
// 两个开关都存在 ~/.minitc/app-config.json。`asrEnabled` 是总开关（打开即
// 开始下载模型），`asrAutoGenerate` 控制预览视频时是否自动识别。
//
// 这里的 schema 模式与 GeneralSettingsDialog.vue 一致：扁平的 key、默认值
// 由 schema 派生，便于统一持久化。
const DEFAULTS = {
  asrEnabled: false,
  asrAutoGenerate: true,
};

const props = defineProps({
  values: { type: Object, default: () => ({}) },
});

const emit = defineEmits(["close", "save"]);

const local = reactive({ ...DEFAULTS });
const supported = ref(true);
const installed = ref(false);
// 是否已经拿到过一次状态查询的结果。
//
// 在拿到结果之前，界面不能显示「未下载」—— 那会让用户以为模型不见了，
// 于是每次打开面板都点一次「立即下载」。查状态要读 239 MB 的模型文件
// （即使有缓存也要走一趟磁盘），这期间显示「正在检查」才是真的。
const statusLoaded = ref(false);
const modelRoot = ref("");
const downloading = ref(false);
const downloadError = ref("");
const progress = ref({ file: "", downloaded: 0, total: 0 });

const percent = computed(() => {
  if (!progress.value.total) return 0;
  return Math.min(100, (progress.value.downloaded / progress.value.total) * 100);
});

const stateText = computed(() => {
  if (downloading.value) return `下载中 ${percent.value.toFixed(0)}%`;
  if (downloadError.value) return "下载失败";
  if (!statusLoaded.value) return "检查中";
  if (installed.value) return "已就绪";
  return "未下载";
});

const stateClass = computed(() => {
  if (downloading.value) return "busy";
  if (downloadError.value) return "bad";
  if (installed.value) return "good";
  return "idle";
});

function setValue(key, val) {
  local[key] = val;
}

function fmtSize(bytes) {
  if (!bytes) return "0 B";
  const mb = bytes / 1048576;
  if (mb < 1) return `${(bytes / 1024).toFixed(0)} KB`;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

// 取消即丢弃未保存的改动，所以打开时要从 props 重新读一遍。
function loadValues() {
  for (const key of Object.keys(DEFAULTS)) {
    const raw = props.values?.[key];
    local[key] = typeof raw === "boolean" ? raw : DEFAULTS[key];
  }
}

async function refreshStatus() {
  try {
    const st = await asrModelStatus();
    supported.value = st.supported;
    installed.value = st.installed;
    modelRoot.value = st.root;
  } catch (e) {
    console.error("failed to read asr model status:", e);
  } finally {
    // 无论成功还是失败，状态查询都有结果了 —— 不该再显示「正在检查」。
    statusLoaded.value = true;
  }
}

// 开启总开关即开始下载 —— 不弹二次确认（用户已明确要求）。
function onToggleEnabled(checked) {
  local.asrEnabled = checked;
  if (checked) startDownload();
}

async function startDownload() {
  downloadError.value = "";

  // 模型已经就绪就别再走下载流程。
  //
  // 后端在「已就绪」时确实会秒回并发 `download-done`，但那个事件与
  // `downloadAsrModel()` 的 Promise 谁先到是不确定的：事件先到就把
  // `downloading` 置回 false，随后这里若再无条件设 true，界面就会永远
  // 卡在「下载中 0%」—— 因为已就绪时后端根本不会发进度事件。
  //
  // 所以在调后端之前自己先问一次状态：已就绪就只刷新显示，不下载。
  try {
    const st = await asrModelStatus();
    supported.value = st.supported;
    installed.value = st.installed;
    modelRoot.value = st.root;
    if (!shouldStartDownload(st.installed)) {
      downloading.value = false;
      return;
    }
  } catch (e) {
    console.error("failed to read asr model status:", e);
    // 状态查不到就照常尝试下载 —— 让后端去报真实的错误。
  }

  downloading.value = true;
  progress.value = { file: "", downloaded: 0, total: 0 };
  try {
    await downloadAsrModel();
    // 命令只是「启动」下载就返回，真正的结束由 `download-done` 事件通知。
    // 但事件与这个 Promise 的先后顺序不保证，所以这里再查一次状态 ——
    // 若模型已经就绪（后端秒回的情形），立刻把「下载中」收掉。
    const st = await asrModelStatus();
    installed.value = st.installed;
    if (!shouldStartDownload(st.installed)) downloading.value = false;
  } catch (e) {
    downloading.value = false;
    downloadError.value = String(e);
  }
}

async function removeModel() {
  try {
    await deleteAsrModel();
    await refreshStatus();
  } catch (e) {
    downloadError.value = String(e);
  }
}

// 事件监听要在组件卸载时解除，否则重复打开面板会叠加多个监听器。
let unlistenProgress = null;
let unlistenDone = null;

onMounted(async () => {
  loadValues();
  try {
    supported.value = await asrSupported();
  } catch (e) {
    console.error("failed to query asr support:", e);
  }
  await refreshStatus();

  unlistenProgress = await listen("asr://download-progress", (evt) => {
    downloading.value = true;
    downloadError.value = "";
    progress.value = evt.payload;
  });

  unlistenDone = await listen("asr://download-done", async (evt) => {
    downloading.value = false;
    const ok = evt.payload?.ok;
    if (!ok) {
      downloadError.value = evt.payload?.error || "下载失败";
    } else {
      downloadError.value = "";
    }
    await refreshStatus();
  });
});

onBeforeUnmount(() => {
  if (unlistenProgress) unlistenProgress();
  if (unlistenDone) unlistenDone();
});

function save() {
  emit("save", { ...local });
}
</script>

<style scoped>
.plug-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.5);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 200;
}

.plug-dialog {
  background: var(--panel-bg);
  border: 1px solid var(--border);
  border-radius: 8px;
  width: 520px;
  max-width: 92vw;
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  box-shadow: 0 8px 32px rgba(0, 0, 0, 0.45);
}

.plug-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 12px 16px;
  border-bottom: 1px solid var(--border);
  font-size: 15px;
  font-weight: 600;
  color: var(--text);
}

.close-btn {
  border: none;
  background: transparent;
  color: var(--text-dim);
  font-size: 14px;
  cursor: pointer;
  padding: 2px 6px;
  border-radius: 3px;
  line-height: 1;
}

.close-btn:hover {
  background: var(--danger);
  color: #fff;
}

.plug-body {
  padding: 16px;
  overflow-y: auto;
}

.plug-section {
  margin-bottom: 8px;
}

.section-title {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 14px;
  font-weight: 600;
  color: var(--text);
}

.section-hint {
  font-size: 11px;
  font-weight: 400;
  color: var(--text-dim);
}

.section-desc {
  margin: 6px 0 12px;
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-dim);
}

.section-desc.warn {
  color: var(--warn, #d9a441);
}

.section-desc code {
  font-family: var(--font-mono, monospace);
  font-size: 11px;
  padding: 1px 4px;
  border-radius: 3px;
  background: var(--hover-bg);
}

.plug-row {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-bottom: 10px;
}

.row-label {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: var(--text);
}

.switch-row {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  user-select: none;
}

.switch-input {
  position: absolute;
  opacity: 0;
  width: 0;
  height: 0;
}

.switch-input:disabled + .switch-box {
  opacity: 0.5;
  cursor: not-allowed;
}

.switch-box {
  position: relative;
  width: 38px;
  height: 21px;
  border-radius: 11px;
  background: var(--hover-bg);
  border: 1px solid var(--border);
  transition: background 0.15s, border-color 0.15s;
  flex: none;
}

.switch-box::after {
  content: "";
  position: absolute;
  left: 2px;
  top: 50%;
  transform: translateY(-50%);
  width: 15px;
  height: 15px;
  border-radius: 50%;
  background: var(--text-dim);
  transition: transform 0.15s, background 0.15s;
}

.switch-input:checked + .switch-box {
  background: var(--accent);
  border-color: var(--accent);
}

.switch-input:checked + .switch-box::after {
  transform: translateX(17px);
  background: #fff;
}

.switch-input:focus-visible + .switch-box {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}

.switch-text {
  font-size: 12px;
  color: var(--text-dim);
  min-width: 40px;
}

.model-box {
  margin-top: 12px;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
}

.model-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  margin-bottom: 6px;
}

.model-title {
  font-size: 13px;
  color: var(--text);
}

.model-state {
  font-size: 12px;
  color: var(--text-dim);
}

.model-state.good {
  color: var(--ok, #4caf7d);
}

.model-state.bad {
  color: var(--danger);
}

.model-state.busy {
  color: var(--accent);
}

.model-note {
  font-size: 12px;
  line-height: 1.6;
  color: var(--text-dim);
  word-break: break-all;
}

.model-note.error {
  color: var(--danger);
}

.model-progress {
  margin-top: 4px;
}

.bar {
  height: 6px;
  border-radius: 3px;
  background: var(--hover-bg);
  overflow: hidden;
}

.bar-fill {
  height: 100%;
  background: var(--accent);
  transition: width 0.2s;
}

.model-actions {
  display: flex;
  gap: 8px;
  margin-top: 8px;
}

.mini-btn {
  padding: 3px 10px;
  font-size: 12px;
  color: var(--text);
  background: transparent;
  border: 1px solid var(--border);
  border-radius: 4px;
  cursor: pointer;
}

.mini-btn:hover {
  background: var(--hover-bg);
}

.mini-btn.danger {
  color: var(--danger);
}

.link-btn {
  border: none;
  background: none;
  padding: 0;
  font-size: 12px;
  color: var(--accent);
  cursor: pointer;
  text-decoration: underline;
}

.plug-footer {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  padding: 12px 16px;
  border-top: 1px solid var(--border);
}

.btn-primary {
  padding: 6px 16px;
  border: none;
  border-radius: 4px;
  background: var(--accent);
  color: #fff;
  font-size: 13px;
  cursor: pointer;
}

.btn-primary:hover {
  opacity: 0.9;
}

.btn-secondary {
  padding: 6px 16px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: transparent;
  color: var(--text);
  font-size: 13px;
  cursor: pointer;
}

.btn-secondary:hover {
  background: var(--hover-bg);
}
</style>
