<template>
  <div class="vp-panel">
    <!-- Header -->
    <div class="vp-header">
      <span class="vp-icon">🎬</span>
      <span class="vp-title" :title="fileName">{{ fileName }}</span>
      <span class="vp-meta" v-if="!isExternalOnly && !externalFallback">
        <template v-if="resW && resH">{{ resW }}×{{ resH }} · </template>{{ fmtTime(duration) }}<template v-if="fileBytes"> · {{ fmtSize(fileBytes, "") }}</template>
      </span>
      <button class="vp-btn icon" @click="toggleFullscreen" title="全屏 (F)">⛶</button>
      <button class="vp-btn icon" @click="$emit('close')" title="关闭 (Esc)">✕</button>
    </div>

      <!-- Unsupported-format / load-error fallback -->
      <div class="vp-fallback" v-if="isExternalOnly || externalFallback">
        <div class="vp-fallback-icon">🎞️</div>
        <div class="vp-fallback-msg">{{ isExternalOnly ? "该视频格式 WebView 无法直接解码" : (loadError || "无法播放此视频") }}</div>
        <div class="vp-fallback-hint">可用系统默认播放器打开，或转换为 MP4 / WebM 后预览。</div>
        <button class="vp-btn primary" @click="openExternal">用系统播放器打开</button>
      </div>

      <!-- Player -->
      <div
        class="vp-stage"
        v-else
        @mousemove="showControlsTmp"
        @mouseleave="onStageLeave"
        @wheel.prevent="onWheel"
      >
        <video
          ref="videoEl"
          class="vp-video"
          :src="videoSrc"
          preload="metadata"
          playsinline
          @loadedmetadata="onLoadedMetadata"
          @timeupdate="onTimeUpdate"
          @play="onPlay"
          @pause="onPause"
          @ended="onEnded"
          @error="onError"
          @enterpictureinpicture="onEnterPip"
          @leavepictureinpicture="onLeavePip"
          @click="togglePlay"
        ></video>

        <!-- Center play button -->
        <div class="vp-center" v-if="!playing" @click="togglePlay">
          <div class="vp-bigplay">▶</div>
        </div>

        <!-- Subtitle overlay -->
        <div class="vp-subtitle" v-if="subtitleText">{{ subtitleText }}</div>

        <!-- Subtitle auto-generation progress. Sits above the controls so it
             never covers the seek bar; the video keeps playing meanwhile. -->
        <div class="vp-asr" v-if="asrProgress >= 0">
          <div class="vp-asr-label">
            {{ asrStageLabel }}<span v-if="asrPercent">{{ asrPercent }}</span>
          </div>
          <div class="vp-asr-bar" :class="{ 'vp-asr-bar-pending': asrProgress <= 0 }">
            <div class="vp-asr-fill" :style="{ width: asrProgress + '%' }"></div>
          </div>
        </div>
        <div class="vp-asr-error" v-else-if="asrError">{{ asrError }}</div>

        <!-- Controls: the progress row is ALWAYS visible (so you can always see
             where you are and seek); only the button row auto-hides. -->
        <div
          class="vp-controls"
          @click.stop
          @mouseenter="onControlsEnter"
          @mouseleave="onControlsLeave"
        >
          <div class="vp-progress">
            <span class="vp-time">{{ fmtTime(videoTime) }}</span>
            <input
              class="vp-seek"
              type="range"
              min="0"
              :max="duration || 0"
              step="0.1"
              :value="videoTime"
              @input="seekTo(+$event.target.value)"
            />
            <span class="vp-time">{{ fmtTime(duration) }}</span>
          </div>

          <div class="vp-buttons" :class="{ collapsed: !showCtrls && playing }">
            <button class="vp-btn" @click="togglePlay" :title="playing ? '暂停 (Space)' : '播放 (Space)'">{{ playing ? "⏸" : "▶" }}</button>
            <button class="vp-btn" @click="skip(-10)" title="快退 10s (←)">⏪</button>
            <button class="vp-btn" @click="skip(10)" title="快进 10s (→)">⏩</button>
            <button class="vp-btn" @click="skip(-30)" title="快退 30s (Shift+←)">«30</button>
            <button class="vp-btn" @click="skip(30)" title="快进 30s (Shift+→)">30»</button>

            <!-- Same action as the native right-click "画中画" item, but one click away. -->
            <button
              class="vp-btn"
              :class="{ active: inPip || pipWaiting }"
              :disabled="!pipSupported"
              :title="pipTitle"
              @click="togglePip"
            >{{ pipWaiting ? "等待加载…" : "画中画" }}</button>

            <div class="vp-vol">
              <button class="vp-btn" @click="toggleMute" :title="(muted || volume === 0) ? '取消静音 (M)' : '静音 (M)'">{{ (muted || volume === 0) ? "🔇" : "🔊" }}</button>
              <input
                class="vp-vol-range"
                type="range"
                min="0"
                max="1"
                step="0.05"
                :value="muted ? 0 : volume"
                @input="setVolume(+$event.target.value)"
              />
            </div>

            <select class="vp-select" :value="rate" @change="setRate(+$event.target.value)" title="播放速度 (快进/慢放)">
              <option :value="0.25">0.25x</option>
              <option :value="0.5">0.5x</option>
              <option :value="0.75">0.75x</option>
              <option :value="1">1x</option>
              <option :value="1.25">1.25x</option>
              <option :value="1.5">1.5x</option>
              <option :value="2">2x</option>
            </select>

            <div class="vp-sub">
              <select
                class="vp-select"
                :value="selectedTrackId === null ? '' : selectedTrackId"
                @change="selectTrack($event.target.value === '' ? null : +$event.target.value)"
                title="字幕轨道"
              >
                <option value="">无字幕</option>
                <option v-for="t in subtitleTracks" :key="t.id" :value="t.id">{{ t.label }}</option>
              </select>
              <button class="vp-btn" @click="adjustOffset(-0.5)" title="字幕延后 0.5s">-0.5s</button>
              <button class="vp-btn" @click="adjustOffset(0.5)" title="字幕提前 0.5s">+0.5s</button>
              <button class="vp-btn" @click="triggerFilePick" title="选择本地字幕文件">📄字幕</button>
              <input ref="fileInput" type="file" accept=".srt,.vtt,.ass,.ssa" style="display:none" @change="onFilePicked" />
            </div>

            <span class="vp-offset" v-if="subtitleOffset !== 0">偏移 {{ subtitleOffset > 0 ? "+" : "" }}{{ subtitleOffset }}s</span>
          </div>
        </div>
      </div>
  </div>
</template>

<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from "vue";
import { convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { loadConfig, saveConfig } from "../api.js";
import { listDirectory, getParentDir, joinPath, openFile, readFilePreview } from "../api.js";
import { matches, markHandled } from "../shortcuts.js";
import { autoplayGate } from "../autoplayGate.js";
import { createSubtitleGate, subtitleCandidates, autoSelectTrackId } from "../subtitleGate.js";
import { createAsrGate, hasMatchingTrack } from "../asrGate.js";
import { generateSubtitle, asrModelStatus } from "../asrApi.js";
import { asrStageLabelOf, formatAsrPercent, asrProgressBelongs } from "../asrProgress.js";
import { formatBytes as fmtSize, formatDuration as fmtTime } from "../format.js";
import { videoReadyForPip, pipIntentLands, waitForVideoReady } from "../pipReady.js";

const props = defineProps({
  filePath: { type: String, required: true },
  fileName: { type: String, required: true },
  fileBytes: { type: Number, default: 0 },
});
const emit = defineEmits(["close", "open-video", "navigate-list", "open-next", "subtitle-generated"]);

// ── Persisted player configuration ──
// Speed / volume / mute are remembered across ALL video previews. The config is
// stored in ~/.minitc/video-config.json (user home dir) via backend commands, so
// it is shared regardless of where the binary runs (dev vs bundled) or cwd.
async function loadPlayerConfig() {
  try {
    const raw = await loadConfig("video-config");
    if (typeof raw !== "string" || !raw) return null;
    const c = JSON.parse(raw);
    return {
      rate: typeof c.rate === "number" ? c.rate : 1,
      volume: typeof c.volume === "number" ? Math.max(0, Math.min(1, c.volume)) : 1,
      muted: !!c.muted,
    };
  } catch {
    return null;
  }
}
async function savePlayerConfig() {
  try {
    await saveConfig(
      "video-config",
      JSON.stringify({ rate: rate.value, volume: volume.value, muted: muted.value })
    );
  } catch {
    /* ignore persistence errors */
  }
}

// ── Format classification ──
// Containers the webview (WebView2 / Chromium) can demux & decode natively.
const NATIVE_OK = ["mp4", "webm", "ogv", "ogg", "mov", "m4v", "3gp"];
// Containers Chromium cannot decode in-browser → require external player.
const EXTERNAL_ONLY = ["mkv", "avi", "flv", "wmv", "rm", "rmvb", "asf", "vob", "ts", "m2ts", "m3u8", "mpg", "mpeg", "divx", "f4v"];
const SUB_EXTS = ["srt", "vtt", "ass", "ssa"];

const ext = computed(() => props.fileName.split(".").pop()?.toLowerCase() || "");
const isExternalOnly = computed(() => EXTERNAL_ONLY.includes(ext.value));
const canPlayNative = computed(() => NATIVE_OK.includes(ext.value));

const videoSrc = ref("");
const externalFallback = ref(false);
const loadError = ref("");

const videoEl = ref(null);
const fileInput = ref(null);

const videoTime = ref(0);
const duration = ref(0);
const playing = ref(false);
const volume = ref(1);
const muted = ref(false);
const rate = ref(1);
const resW = ref(0);
const resH = ref(0);
const CTRLS_HIDE_DELAY = 3000;
const showCtrls = ref(true);
// True while the pointer rests on the control bar — never auto-hide then.
const hoveringCtrls = ref(false);
let ctrlsTimer = null;

// Autoplay-after-ended is authorised by the PARENT (App.playNextVideo), not by
// our own `ended` handler: whether there IS a next clip is the parent's call —
// it bails out for five different reasons (preview closed / not a video / no
// current name / last clip / no dir). Arming it here meant every one of those
// bail-outs left the flag stuck, and the next clip the USER picked started
// playing on its own. We only consume: `claim()` runs at the top of every
// loadVideo(), so an authorisation can never outlive a single load.
const autoplayNext = ref(false);

// Detect "audio plays but no video frame is ever painted" — the classic
// HEVC/H.265-in-WebView2 symptom: the browser can't decode the video track but
// decodes audio, so you get sound on a black screen and NO `error` event. We
// watch for the first presented video frame; if none appears shortly after
// playback starts we fall back to the system player.
let frameWatchTimer = null;
let frameWatchRaf = 0;
let frameReceived = false;

// ── Up / Down navigation is delegated to the file list (App handles it) ──

// ── Subtitles ──
const subtitleTracks = ref([]); // { id, label, cues: [{start, end, text}] }
const selectedTrackId = ref(null);
const subtitleOffset = ref(0);
let trackCounter = 0;
// Tracks which subtitle-detection chain, if any, is allowed to write into
// subtitleTracks. `begin()` is called by EVERY loadVideo() — including the
// external-only branch, which detects nothing but still changes the target and
// therefore must invalidate whatever is still in flight.
const subtitleGate = createSubtitleGate();

// ── Subtitle auto-generation (local offline ASR) ──
//
// When enabled, previewing a video starts recognising its speech and writes a
// same-named .srt next to it. The existing subtitle pipeline picks that file
// up — `subtitleCandidates` matches the same stem — so no rendering code
// changes.
//
// The recognition itself runs in the backend (it's CPU-bound and long), and
// the result lands asynchronously. `asrGate` decides whether a finished
// recognition may add its subtitle to THIS preview's track list.
const asrGate = createAsrGate();
// Whether the user turned auto-generation on (read from app-config.json).
const asrAutoGenerate = ref(false);
// Whether the model is downloaded and ready.
const asrModelReady = ref(false);
// Progress of the recognition for the file CURRENTLY on screen, 0..100.
// -1 means no progress strip. Progress events are global and keep flowing for
// a previous file's recognition after switching, so they must be filtered by
// file ownership before writing here.
const asrProgress = ref(-1);
// Stage reported by the backend: extract / model / recognize.
const asrStage = ref("");
const asrStageLabel = computed(() => asrStageLabelOf(asrStage.value));
const asrPercent = computed(() => formatAsrPercent(asrProgress.value));
// Unsubscribe handle for the progress event.
let unlistenAsrProgress = null;
// Message shown when recognition fails.
const asrError = ref("");
// Full path of the file the backend is currently recognizing. Deliberately NOT
// cleared on loadVideo(): the backend runs one job at a time, so after switch-
// ing away the previous job still owns it until recognition-done. This is the
// single source of truth for "backend is busy", decoupled from the on-screen
// progress strip, which belongs only to the current file.
const asrRunningFor = ref("");
// Recognition deferred because the backend was still busy with a previous
// file; re-launched automatically when that job finishes, if still on screen.
let pendingAsr = null;

const asrBusy = computed(() => !!asrRunningFor.value);

// Read the two plugin settings. `asrAutoGenerate` decides whether to start
// automatically; the model status decides whether we can.
async function refreshAsrSettings() {
  try {
    const raw = await loadConfig("app-config");
    if (typeof raw === "string" && raw) {
      const c = JSON.parse(raw);
      asrAutoGenerate.value = c?.asrAutoGenerate === true;
    }
  } catch {
    /* keep the current value on failure */
  }
  try {
    const st = await asrModelStatus();
    asrModelReady.value = !!st?.installed;
  } catch {
    asrModelReady.value = false;
  }
}

const selectedTrack = computed(() => subtitleTracks.value.find((t) => t.id === selectedTrackId.value) || null);
const subtitleText = computed(() => {
  const tr = selectedTrack.value;
  if (!tr) return "";
  const t = videoTime.value + subtitleOffset.value;
  const cue = tr.cues.find((c) => t >= c.start && t <= c.end);
  return cue ? cue.text : "";
});

function getExt(name) {
  const p = name.split(".");
  return p.length > 1 ? p.pop().toLowerCase() : "";
}

// ── Formatting helpers ──
// `fmtTime` now lives in src/format.js (as `formatDuration`) — the properties
// window shows video durations too, and two copies of this would drift.

// ── Playback controls ──
function togglePlay() {
  const v = videoEl.value;
  if (!v) return;
  if (v.paused) v.play().catch(() => {});
  else v.pause();
}
function onPlay() {
  playing.value = true;
  startVideoFrameWatch();
  showControlsTmp(); // start the auto-hide countdown even if the mouse is idle
}
function onPause() {
  playing.value = false;
  // Paused → always show the full control bar again.
  clearTimeout(ctrlsTimer);
  showCtrls.value = true;
}
function seekTo(val) {
  const v = videoEl.value;
  if (!v) return;
  const max = duration.value || v.duration || 0;
  v.currentTime = Math.max(0, Math.min(val, max));
}
function skip(delta) {
  const v = videoEl.value;
  if (!v) return;
  seekTo((v.currentTime || 0) + delta);
}
function setRate(r) {
  rate.value = r;
  if (videoEl.value) videoEl.value.playbackRate = r;
}
function setVolume(v) {
  v = Math.max(0, Math.min(1, v));
  volume.value = v;
  if (videoEl.value) {
    videoEl.value.volume = v;
    videoEl.value.muted = v === 0;
  }
  muted.value = v === 0;
}
function toggleMute() {
  muted.value = !muted.value;
  if (videoEl.value) videoEl.value.muted = muted.value;
}
function onLoadedMetadata() {
  const v = videoEl.value;
  if (!v) return;
  duration.value = v.duration || 0;
  resW.value = v.videoWidth;
  resH.value = v.videoHeight;
  v.volume = volume.value;
  v.muted = muted.value;
  v.playbackRate = rate.value;
  // Some containers expose a video track in metadata but the browser can't
  // decode it (e.g. HEVC/H.265 in WebView2). If there are no video dimensions
  // at all, the video track is unusable → go straight to the system player.
  if ((v.videoWidth || 0) === 0 || (v.videoHeight || 0) === 0) {
    triggerVideoFallback("无法获取视频画面（视频轨可能未解码，常见于 H.265/HEVC），请用系统播放器打开。");
    return;
  }
  // Autoplay the next clip if the parent authorised it (i.e. we are advancing
  // from a finished one). The new source has just loaded, so playback is safe
  // to start now.
  if (autoplayNext.value) {
    autoplayNext.value = false;
    v.play().catch(() => {});
  }
}

// Persist player config (speed / volume / mute) whenever any of them changes.
watch([volume, muted, rate], savePlayerConfig);
function onTimeUpdate() { if (videoEl.value) videoTime.value = videoEl.value.currentTime; }
// All video containers the player can hand off to (native webview OR external
// player). Used to find "the next video" in the same directory on autoplay.
const VIDEO_OK = [...NATIVE_OK, ...EXTERNAL_ONLY];

// When the current clip ends, ask the parent to advance to the next video. We
// do NOT re-list / re-sort the directory here — instead we hand the parent the
// name of the clip that just finished, and App resolves the next entry from the
// source panel's file list (getNextVideoEntry). That makes the autoplay order
// follow the list's current sort (natural numeric name order, size, modified…),
// so it always matches what the user sees. If there is no later video, the
// parent simply stops (no loop).
function onEnded() {
  playing.value = false;
  // Defensive: onEnded only fires for a real <video>, but guard anyway.
  if (!VIDEO_OK.includes(ext.value)) return;
  // We do NOT arm autoplay here — the parent decides whether a next clip
  // exists (see autoplayGate). We only report which clip just finished.
  emit("open-next", { name: props.fileName });
}
function onError() {
  // Native-capable container but actual codec/stream failed to decode.
  cancelPipWait(); // 加载失败别让用户等满超时
  autoplayNext.value = false;
  externalFallback.value = true;
  if (canPlayNative.value) loadError.value = "当前编码格式 WebView 无法直接解码，请用系统播放器打开。";
}

// Cancel any in-flight frame-paint watch.
function cancelFrameWatch() {
  if (frameWatchTimer) { clearTimeout(frameWatchTimer); frameWatchTimer = null; }
  if (frameWatchRaf && videoEl.value && typeof videoEl.value.cancelVideoFrameCallback === "function") {
    try { videoEl.value.cancelVideoFrameCallback(frameWatchRaf); } catch { /* ignore */ }
  }
  frameWatchRaf = 0;
  frameReceived = false;
}

// Switch to the system-player fallback because the video track can't be shown.
function triggerVideoFallback(msg) {
  cancelFrameWatch();
  autoplayNext.value = false;
  externalFallback.value = true;
  loadError.value = msg;
}

// After playback starts, confirm a real video frame is actually presented.
// requestVideoFrameCallback fires once per painted frame; if the browser can't
// decode the video track (audio still advances) it never fires. As a backstop
// for environments without that API, sample the video onto a canvas after a
// short delay and check whether any opaque frame was painted (an undecoded
// video leaves the canvas fully transparent, whereas a real frame is opaque).
function startVideoFrameWatch() {
  cancelFrameWatch();
  const v = videoEl.value;
  if (!v) return;
  if (typeof v.requestVideoFrameCallback === "function") {
    frameReceived = false;
    frameWatchRaf = v.requestVideoFrameCallback(() => { frameReceived = true; });
  }
  frameWatchTimer = setTimeout(() => {
    const el = videoEl.value;
    if (!el || externalFallback.value) return;
    if (frameReceived) return;
    let painted = false;
    try {
      const c = document.createElement("canvas");
      c.width = Math.max(1, el.videoWidth || 1);
      c.height = Math.max(1, el.videoHeight || 1);
      const ctx = c.getContext("2d");
      ctx.drawImage(el, 0, 0, c.width, c.height);
      const data = ctx.getImageData(0, 0, c.width, c.height).data;
      for (let i = 3; i < data.length; i += 4) {
        if (data[i] !== 0) { painted = true; break; }
      }
    } catch { /* ignore */ }
    // Only flag when playback is actually progressing (audio advanced) yet no
    // frame was painted — that's the "sound but no picture" failure mode.
    if (!painted && el.currentTime > 0.05) {
      triggerVideoFallback("视频轨无法解码（常见为 H.265/HEVC），画面无法显示，请用系统播放器打开。");
    }
  }, 2000);
}
function onWheel(e) {
  const step = e.deltaY < 0 ? 0.05 : -0.05;
  setVolume(volume.value + step);
}

// ── Subtitle parsers ──
function toSec(t, isAss) {
  if (isAss) {
    const m = t.match(/(\d+):(\d+):(\d+)\.(\d+)/);
    if (!m) return 0;
    return +m[1] * 3600 + +m[2] * 60 + +m[3] + +m[4] / 100;
  }
  const m = t.match(/(\d+):(\d+):(\d+)[.,](\d+)/);
  if (!m) return 0;
  return +m[1] * 3600 + +m[2] * 60 + +m[3] + +m[4] / 1000;
}
function splitBlocks(text) {
  return text.replace(/\r+/g, "").replace(/^﻿/, "").trim().split(/\n\s*\n/);
}
function findTiming(lines) {
  for (let i = 0; i < lines.length; i++) if (/-->/.test(lines[i])) return i;
  return -1;
}
function parseSRT(text) {
  const cues = [];
  for (const b of splitBlocks(text)) {
    const lines = b.split("\n");
    const ti = findTiming(lines);
    if (ti < 0) continue;
    const parts = lines[ti].split("-->");
    if (parts.length < 2) continue;
    const start = toSec(parts[0].trim(), false);
    const end = toSec(parts[1].trim().split(/\s+/)[0], false);
    const txt = lines.slice(ti + 1).join("\n").trim();
    if (txt) cues.push({ start, end, text: txt });
  }
  return cues;
}
function parseVTT(text) {
  const cues = [];
  const cleaned = text.replace(/\r+/g, "").replace(/^﻿/, "");
  const body = cleaned.replace(/^WEBVTT.*?(\n\n|$)/s, "");
  for (const b of splitBlocks(body)) {
    const lines = b.split("\n");
    const ti = findTiming(lines);
    if (ti < 0) continue;
    const parts = lines[ti].split("-->");
    if (parts.length < 2) continue;
    const start = toSec(parts[0].trim(), false);
    const end = toSec(parts[1].trim().split(/\s+/)[0], false);
    const txt = lines.slice(ti + 1).join("\n").trim();
    if (txt) cues.push({ start, end, text: txt });
  }
  return cues;
}
function parseASS(text) {
  const cues = [];
  const lines = text.replace(/\r+/g, "").replace(/^﻿/, "").split("\n");
  let inEvents = false;
  let fmt = null;
  for (const raw of lines) {
    const line = raw.trim();
    if (line.startsWith("[")) {
      inEvents = /^\[Events\]/i.test(line);
      continue;
    }
    if (!inEvents) continue;
    if (/^Format:/i.test(line)) {
      fmt = line.slice(7).split(",").map((s) => s.trim());
      continue;
    }
    if (/^Dialogue:/i.test(line) && fmt) {
      const parts = line.slice(9).split(",");
      const si = fmt.indexOf("Start");
      const ei = fmt.indexOf("End");
      const ti = fmt.indexOf("Text");
      if (si < 0 || ei < 0 || ti < 0) continue;
      const start = toSec(parts[si].trim(), true);
      const end = toSec(parts[ei].trim(), true);
      let txt = parts.slice(ti).join(",").trim();
      txt = txt.replace(/\{[^}]*\}/g, ""); // strip style overrides
      if (txt) cues.push({ start, end, text: txt });
    }
  }
  return cues;
}
function parseSubtitle(text, e) {
  if (e === "srt") return parseSRT(text);
  if (e === "vtt") return parseVTT(text);
  if (e === "ass" || e === "ssa") return parseASS(text);
  return parseSRT(text);
}

// ── Subtitle detection (concurrency-guarded; see ../subtitleGate.js) ──
//
// `loadVideo()` awaits the whole chain: getParentDir → listDirectory → one fetch
// per subtitle file. props.filePath can change several times in that window (the
// watcher fires another loadVideo, which CLEARS subtitleTracks), so the results
// of a superseded chain must not land in the new file's track list. Every await
// below is followed by a `subtitleGate.lands(token)` re-check, and the tracks
// are committed in ONE assignment after the last await — pushing per file would
// expose a half-updated mix of the two videos' tracks.
async function detectSubtitles(token, filePath, base) {
  try {
    const dir = await getParentDir(filePath);
    if (!dir || !subtitleGate.lands(token)) return;
    const list = (await listDirectory(dir)).entries;
    if (!subtitleGate.lands(token)) return;
    const candidates = subtitleCandidates(list, base, SUB_EXTS);
    const loaded = [];
    for (const c of candidates) {
      const p = c.path || (await joinPath(dir, c.name));
      const track = await readSubtitle(p, c);
      // Check BEFORE touching `loaded` as well as after: a stale chain that keeps
      // accumulating is pure waste, and `loaded` is read again below.
      if (!subtitleGate.lands(token)) return;
      if (track) loaded.push(track);
    }
    if (!subtitleGate.lands(token)) return;
    // Single commit. Ids are assigned here, in the sorted candidate order, so
    // the list the <select> renders matches `loaded` exactly.
    const tracks = [];
    for (const t of loaded) {
      const id = ++trackCounter;
      tracks.push({ id, label: t.label, cues: t.cues, matched: t.matched });
    }
    // Unmatched .srt files in the same folder belong to OTHER videos: keep
    // them in the dropdown for manual picking, but never auto-display them
    // (see ../subtitleGate.js `autoSelectTrackId`).
    const keepId = selectedTrackId.value;
    subtitleTracks.value = tracks;
    selectedTrackId.value = autoSelectTrackId(tracks, keepId);
  } catch (err) {
    console.error(err);
  }
}

// Read + parse one subtitle file. Returns null when it is absent or unparseable
// (a .srt that yields no cues is not worth a track in the dropdown).
async function readSubtitle(path, candidate) {
  try {
    // Read via the text-preview IPC, NOT fetch(convertFileSrc(path)). The asset
    // protocol hands fetch a percent-encoded URL; on Windows a path containing
    // spaces / CJK / '@' (e.g. "bei88@sis001@并不是用嘴...") comes back with a
    // mangled name and fetch 404s — silently, so the track never appears. The
    // IPC takes the raw path string and reads it as UTF-8 text on the Rust side,
    // which is the same reliable path FilePreview.vue already uses for text.
    const result = await readFilePreview(path, true);
    const text = typeof result?.content === "string" ? result.content : "";
    const cues = parseSubtitle(text, candidate.ext);
    if (!cues.length) return null;
    return { label: candidate.name, cues, matched: candidate.matched };
  } catch (err) {
    console.error("load subtitle failed:", err);
    return null;
  }
}

// ── Subtitle auto-generation ──
//
// Start a recognition for the current video. The heavy lifting happens in the
// backend; this function only kicks it off and reports the outcome.
//
// Two rules govern what happens when the result arrives:
//   1. The .srt is written by the BACKEND, next to the video it belongs to.
//      That happens regardless of whether the user still looks at that video —
//      the file is that video's artefact and must not be thrown away.
//   2. Adding the new subtitle to the TRACK LIST is gated: only the
//      recognition that belongs to the file currently on screen may do it.
//      Otherwise switching videos mid-recognition would leave video B showing
//      video A's subtitles.
// `asrToken` owns recognition ownership (asrGate); `subtitleToken` owns the
// post-recognition re-detection (subtitleGate). They are DIFFERENT identities —
// passing one for the other makes detectSubtitles fail its first `lands()` check
// and silently drop the freshly written .srt.
async function startAsr(asrToken, subtitleToken, filePath, base) {
  if (!asrAutoGenerate.value || !asrModelReady.value) return;
  // A subtitle for this video already exists → nothing to generate.
  if (hasMatchingTrack(subtitleTracks.value, base)) return;
  // A recognition for this exact file is already running.
  if (asrRunningFor.value === filePath) return;
  // The backend runs one recognition at a time; a second invoke would fail with
  // "已有识别任务在进行中". Queue this file instead and re-launch it as soon
  // as the previous job finishes — switching away must not strand the new file.
  if (asrBusy.value) {
    pendingAsr = { asrToken, subtitleToken, filePath, base };
    return;
  }

  asrRunningFor.value = filePath;
  asrError.value = "";
  // Show the progress strip the moment the task is launched, even at 0%.
  // The backend reports stages, but there is still a gap before the first
  // event arrives. The frontend knows the job just started, so own that fact
  // here instead of waiting for the backend to say so.
  asrStage.value = "extract";
  asrProgress.value = 0;

  let srtPath;
  try {
    srtPath = await generateSubtitle(filePath);
  } catch (err) {
    console.error("subtitle generation failed:", err);
    // A finished recognition (success OR failure) must always clear the
    // progress strip and the backend lock. Leaving them set silently blocks
    // auto-generation for every later video in this session.
    asrProgress.value = -1;
    asrStage.value = "";
    // Only surface the error if the user is still looking at this video —
    // a failure for a video they already navigated away from is noise.
    if (asrGate.lands(asrToken)) {
      asrError.value = String(err?.message || err);
    }
    asrRunningFor.value = "";
    runPendingAsr();
    return;
  }

  asrRunningFor.value = "";
  asrProgress.value = -1;
  asrStage.value = "";

  // The .srt is now on disk (a null path means the recognition was cancelled,
  // so nothing was written). The file list on the source panel is a cached
  // listing that won't pick up a new file on its own — ask the parent to
  // refresh it. Deliberately NOT gated by asrGate.lands(): the file was written
  // next to THIS video regardless of whether the user has since navigated
  // away, so the list must reflect it even if the track dropdown no longer will.
  if (srtPath) emit("subtitle-generated", { path: filePath });

  // The backend lock is free now. If the user switched to another video while
  // this recognition was running, launch its deferred recognition here. This
  // runs before the gate check below so we don't have to alter that guard.
  runPendingAsr();

  // The subtitle file now exists. Re-run detection so it shows up in the
  // track dropdown — but only if this is still the file on screen.
  if (!asrGate.lands(asrToken)) return;
  await detectSubtitles(subtitleToken, filePath, base);
}
// Launch a recognition deferred while the backend was still finishing a
// previous file. Object-identity gate guarantees A→B→A cannot revive a stale
// job: only the token of the file still on screen passes lands().
function runPendingAsr() {
  const p = pendingAsr;
  pendingAsr = null;
  if (p && asrGate.lands(p.asrToken)) {
    startAsr(p.asrToken, p.subtitleToken, p.filePath, p.base);
  }
}
function triggerFilePick() { fileInput.value?.click(); }
function onFilePicked(e) {
  const f = e.target.files?.[0];
  if (!f) return;
  const reader = new FileReader();
  reader.onload = () => {
    const text = String(reader.result || "");
    // A hand-picked file is a deliberate act on the CURRENTLY open video, so it
    // appends straight away instead of going through the detection chain. It
    // still commits as one assignment (push on the ref array would mutate the
    // very array the select is rendering from).
    const cues = parseSubtitle(text, getExt(f.name));
    if (!cues.length) return;
    const id = ++trackCounter;
    subtitleTracks.value = [...subtitleTracks.value, { id, label: f.name, cues }];
    selectedTrackId.value = id;
  };
  reader.readAsText(f, "utf-8");
  e.target.value = "";
}
function selectTrack(id) { selectedTrackId.value = id; }
function adjustOffset(d) { subtitleOffset.value = +(subtitleOffset.value + d).toFixed(2); }

// ── Keyboard ──
// Every binding is user-configurable (配置 → 快捷键设置, "视频播放" scope;
// 关闭预览 lives in the 全局 scope so it also covers image/text previews).
// This handler runs on the capture phase, i.e. before the file list and the
// app's global handler, so markHandled() keeps a keystroke from firing twice.
function onKey(e) {
  // Esc closes the preview even when focus sits on one of the controls
  // (volume slider / speed select), which swallow other keys.
  if (matches("preview.close", e)) {
    e.preventDefault();
    e.stopPropagation();
    markHandled(e);
    emit("close");
    return;
  }

  const tag = (e.target.tagName || "").toUpperCase();
  if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;

  if (matches("video.playPause", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); togglePlay(); return;
  }
  if (matches("video.back5", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); skip(-5); return;
  }
  if (matches("video.forward5", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); skip(5); return;
  }
  if (matches("video.back30", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); skip(-30); return;
  }
  if (matches("video.forward30", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); skip(30); return;
  }
  if (matches("video.prevFile", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); emit("navigate-list", -1); return;
  }
  if (matches("video.nextFile", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); emit("navigate-list", 1); return;
  }
  if (matches("video.fullscreen", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); toggleFullscreen(); return;
  }
  if (matches("video.subtitle", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e);
    selectTrack(subtitleText.value ? null : (subtitleTracks.value[0]?.id ?? null));
    return;
  }
  if (matches("video.mute", e)) {
    e.preventDefault(); e.stopPropagation(); markHandled(e); toggleMute(); return;
  }
}
// ── Picture-in-Picture ──
// 右键菜单里的原生画中画与按钮行上的按钮走同一个 API；状态由
// enter/leavepictureinpicture 事件驱动，两条入口始终一致。
const inPip = ref(false);
const pipError = ref("");
const pipWaiting = ref(false);
let pipWaitCtx = null;
// 只把「API 在不在」当硬门槛：某些 WebView 的 pictureInPictureEnabled 取值
// 不准，直接灰掉按钮会让人连试都没法试，点一下至少能拿到失败原因。
const pipSupported = computed(() =>
  typeof videoEl.value?.requestPictureInPicture === "function" &&
  typeof document.exitPictureInPicture === "function"
);
const pipTitle = computed(() => {
  if (pipWaiting.value) return "等待视频加载后自动进入画中画（再点一次取消）";
  if (pipError.value) return pipError.value;
  if (!pipSupported.value) return "当前 WebView 不支持画中画";
  if (inPip.value) return "退出画中画（返回预览窗口）";
  return document.pictureInPictureEnabled === false
    ? "画中画（当前环境可能不支持，可点击尝试）"
    : "画中画（独立小窗播放）";
});
function onEnterPip() { inPip.value = true; }
function onLeavePip() { inPip.value = false; }
function cancelPipWait() {
  if (pipWaitCtx) pipWaitCtx.cancelled = true;
  pipWaitCtx = null;
  pipWaiting.value = false;
}
// 真正发起请求。调用点必须还落在用户手势的时间窗口内。
async function requestPip(v) {
  try {
    // 别的 video 占着小窗时先腾位置，再请求我们自己的。
    if (document.pictureInPictureElement) await document.exitPictureInPicture();
    await v.requestPictureInPicture();
    pipError.value = "";
  } catch (err) {
    pipError.value = "画中画启动失败：" + String(err?.message || err);
    console.error("picture-in-picture failed:", err);
  }
}
async function togglePip() {
  const v = videoEl.value;
  if (!v || !pipSupported.value || typeof document.exitPictureInPicture !== "function") return;
  // 已在小窗 → 退出（同时取消任何等待）。
  if (document.pictureInPictureElement === v) {
    cancelPipWait();
    try {
      await document.exitPictureInPicture();
      pipError.value = "";
    } catch (err) {
      console.error("exit picture-in-picture failed:", err);
    }
    return;
  }
  // 等待加载中再点一次 → 取消，别让用户干等。
  if (pipWaiting.value) {
    cancelPipWait();
    pipError.value = "";
    return;
  }
  const ctx = { path: props.filePath, cancelled: false };
  pipWaitCtx = ctx;
  if (!videoReadyForPip(v.readyState, v.videoWidth)) {
    // 在同一次点击的 await 链里等就绪：transient activation 只有约 5 秒，
    // 丢给之后的 loadedmetadata 回调会拿 NotAllowedError。
    pipWaiting.value = true;
    pipError.value = "";
    const wait = await waitForVideoReady(v, ctx);
    pipWaiting.value = false;
    if (ctx.cancelled) return;
    // await 前的快照在 await 后不可信 —— 等待期间可能已换片。
    if (!pipIntentLands(ctx.path, props.filePath)) return;
    if (!wait.ok) {
      pipError.value = wait.reason === "timeout"
        ? "视频加载超时，加载完成后再点一次画中画"
        : "已取消画中画";
      return;
    }
  }
  pipWaitCtx = null;
  await requestPip(v);
}
// 只在组件卸载（关闭预览 / 切到非视频预览）时调用。
// 注意：不要在换片时调它 —— PiP 绑定的是 <video> 元素本身，不是某个 src；
// 只换 src，小窗会自动接着播新片，这正是画中画连播要的行为。
function closePip() {
  const v = videoEl.value;
  if (v && document.pictureInPictureElement === v && typeof document.exitPictureInPicture === "function") {
    document.exitPictureInPicture().catch(() => {});
  }
  cancelPipWait();
  inPip.value = false;
  pipError.value = "";
}
function toggleFullscreen() {
  const v = videoEl.value;
  if (!v) return;
  if (document.fullscreenElement) {
    document.exitFullscreen?.();
  } else {
    v.requestFullscreen?.();
  }
}
function openExternal() { openFile(props.filePath).catch((e) => { loadError.value = String(e); }); }
// (Re)start the auto-hide countdown. Called on playback start, on pointer
// movement and when the pointer leaves the stage — NOT only on mousemove, so
// that starting playback with the keyboard (Space) also hides the buttons.
function scheduleHide() {
  clearTimeout(ctrlsTimer);
  ctrlsTimer = setTimeout(() => {
    if (playing.value && !hoveringCtrls.value) showCtrls.value = false;
  }, CTRLS_HIDE_DELAY);
}
function showControlsTmp() {
  showCtrls.value = true;
  scheduleHide();
}
// Keep the button row alive while the pointer rests on the control bar (e.g.
// dragging the seek slider or reaching for the volume control).
function onControlsEnter() {
  hoveringCtrls.value = true;
  clearTimeout(ctrlsTimer);
  showCtrls.value = true;
}
function onControlsLeave() {
  hoveringCtrls.value = false;
  showControlsTmp();
}
// Pointer left the video area entirely → hide the buttons (progress stays).
function onStageLeave() {
  hoveringCtrls.value = false;
  scheduleHide();
}

// Reload the video source (also re-detects subtitles). Up / Down navigation is
// handled by the parent via the file list, not here.
async function loadVideo() {
  cancelFrameWatch();
  // 换片即作废等待中的画中画意图（见 pipReady.js 的 pipIntentLands）。
  cancelPipWait();
  // 这里刻意不退出画中画：换片只改 <video> 的 src，元素本身还在 DOM 里，
  // PiP 小窗会跟着播下一个视频。以前在此调 closePip() 导致连播时小窗消失。
  // Snapshot BEFORE any await. Reading props.filePath / props.fileName after an
  // await is the other half of the original bug: `detectSubtitles` used to look
  // up the parent dir with one file's path and compute the name prefix with
  // another file's name.
  const filePath = props.filePath;
  const base = props.fileName.replace(/\.[^.]+$/, "");
  // Claim a subtitle-detection identity unconditionally — even for external-only
  // containers, which detect nothing: they still change the target, so a chain
  // still in flight for the PREVIOUS file must be invalidated.
  const token = subtitleGate.begin();
  // Same reasoning for the recognition chain: a load for a new video must
  // invalidate whatever recognition is still in flight for the previous one.
  const asrToken = asrGate.begin();
  // Consume the autoplay authorisation FIRST — before the isExternalOnly
  // early-return below. This is the common entry of every load, so an
  // authorisation can never survive into a later, user-initiated selection.
  autoplayNext.value = autoplayGate.claim(filePath);
  videoSrc.value = "";
  externalFallback.value = false;
  loadError.value = "";
  subtitleTracks.value = [];
  selectedTrackId.value = null;
  subtitleOffset.value = 0;
  videoTime.value = 0;
  duration.value = 0;
  playing.value = false;
  // Clear the on-screen progress/stage/error for the previous file. Do NOT
  // clear asrRunningFor: the backend may still be recognizing the previous
  // file, and that occupancy must survive the switch (see asrBusy).
  asrProgress.value = -1;
  asrStage.value = "";
  asrError.value = "";
  pendingAsr = null;
  if (!isExternalOnly.value) {
    videoSrc.value = convertFileSrc(filePath);
    await detectSubtitles(token, filePath, base);
    // Auto-generation runs AFTER detection so it can see whether a subtitle
    // already exists (if one does, there's nothing to generate).
    await startAsr(asrToken, token, filePath, base);
  }
}

// The file this component instance mounted on. Captured synchronously at
// setup time so `onMounted`'s post-await check can tell "still the same file"
// from "the watcher already took over".
const mountedPath = props.filePath;

onMounted(async () => {
  window.addEventListener("keydown", onKey, true);
  // Subscribe to recognition progress before anything can start, so the
  // progress bar doesn't miss the first event.
  try {
    unlistenAsrProgress = await listen("asr://recognition-progress", (evt) => {
      // Progress events are global: recognition of the previous video keeps
      // running after switching, and its events must not drive the strip for
      // the file now on screen.
      if (!asrProgressBelongs(evt.payload, props.filePath, props.fileName, asrRunningFor.value)) return;
      asrStage.value = String(evt.payload?.stage || "");
      asrProgress.value = Math.max(0, Math.min(100, evt.payload?.percent ?? 0));
    });
  } catch (e) {
    console.error("failed to subscribe to asr progress:", e);
  }
  // The auto-generation switch lives in app-config.json; read it together
  // with the model status so `startAsr` knows whether it may run.
  await refreshAsrSettings();
  if (props.filePath) {
    // Load persisted config BEFORE loading the video, so that onLoadedMetadata
    // applies the saved speed/volume/mute to the first frames.
    const cfg = await loadPlayerConfig();
    if (cfg) {
      rate.value = cfg.rate;
      volume.value = cfg.volume;
      muted.value = cfg.muted;
    }
    // `filePath` may have changed during the await above — in which case the
    // watcher has already started a load for the NEW file, and calling
    // loadVideo() here would race it (two chains detecting subtitles for two
    // different videos, one of them stale). Only load when we're still looking
    // at the file we mounted for.
    if (props.filePath === mountedPath) await loadVideo();
  }
});

// Reload when the preview target changes (e.g. switching active panel or selection)
watch(
  () => props.filePath,
  () => {
    if (props.filePath) {
      loadVideo();
    }
  }
);

onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKey, true);
  cancelFrameWatch();
  if (unlistenAsrProgress) {
    unlistenAsrProgress();
    unlistenAsrProgress = null;
  }
  // Nothing still in flight may write into subtitleTracks after this point.
  subtitleGate.reset();
  // Same for a recognition still in flight: it must not add its subtitle to
  // a component that no longer exists.
  asrGate.reset();
  pendingAsr = null;
  // 元素即将从 DOM 移除，收回小窗；换片不会走到这里。
  closePip();
  if (videoEl.value) videoEl.value.pause();
  clearTimeout(ctrlsTimer);
});
</script>

<style scoped>
.vp-panel {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-width: 0;
  min-height: 0;
  background: var(--panel-bg);
  border: 1px solid var(--accent);
  overflow: hidden;
}

/* Header */
.vp-header {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  background: var(--header-bg);
  border-bottom: 1px solid var(--border);
  font-size: 13px;
  user-select: none;
}

.vp-icon { font-size: 15px; }
.vp-title {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text);
  font-weight: 600;
}
.vp-meta {
  font-size: 11px;
  color: var(--text-dim);
  white-space: nowrap;
}

/* Buttons */
.vp-btn {
  border: 1px solid var(--border);
  background: var(--panel-bg);
  color: var(--text);
  padding: 3px 8px;
  border-radius: 3px;
  font-size: 13px;
  line-height: 1.2;
  cursor: pointer;
  transition: background 0.15s;
}
.vp-btn:hover { background: var(--hover); }
.vp-btn.icon { padding: 3px 7px; font-size: 14px; }
.vp-btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
  padding: 7px 18px;
  font-size: 13px;
}
.vp-btn.primary:hover { opacity: 0.9; }
.vp-btn.active,
.vp-btn.active:hover {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.vp-btn:disabled { opacity: 0.45; cursor: not-allowed; }
.vp-btn:disabled:hover { background: var(--panel-bg); }

/* Stage */
.vp-stage {
  position: relative;
  flex: 1;
  min-height: 0;
  background: #000;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
}

.vp-video {
  max-width: 100%;
  max-height: 100%;
  width: 100%;
  height: 100%;
  object-fit: contain;
  background: #000;
}

.vp-center {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}
.vp-bigplay {
  width: 72px;
  height: 72px;
  border-radius: 50%;
  background: rgba(0, 0, 0, 0.55);
  border: 2px solid rgba(255, 255, 255, 0.8);
  color: #fff;
  font-size: 30px;
  display: flex;
  align-items: center;
  justify-content: center;
  padding-left: 4px;
}

.vp-subtitle {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 72px;
  text-align: center;
  padding: 0 8%;
  pointer-events: none;
  color: #fff;
  font-size: 18px;
  line-height: 1.45;
  white-space: pre-wrap;
  text-shadow: 0 1px 3px #000, 0 0 4px #000;
}

/* Subtitle auto-generation progress — a thin strip above the controls. */
.vp-asr {
  position: absolute;
  left: 12px;
  right: 12px;
  bottom: 96px;
  pointer-events: none;
  background: rgba(0, 0, 0, 0.55);
  border-radius: 4px;
  padding: 5px 8px;
}

.vp-asr-label {
  color: #fff;
  font-size: 11px;
  line-height: 1.4;
  margin-bottom: 3px;
}

.vp-asr-label span {
  margin-left: 6px;
}

.vp-asr-bar {
  height: 3px;
  border-radius: 2px;
  background: rgba(255, 255, 255, 0.25);
  overflow: hidden;
}

.vp-asr-fill {
  height: 100%;
  background: var(--accent, #4a9eff);
  transition: width 0.2s;
}

/* 阶段进度未到 1% 时给一条流动的亮带，避免 0% 看起来像卡死。 */
.vp-asr-bar-pending .vp-asr-fill {
  width: 28% !important;
  opacity: 0.85;
  animation: vp-asr-slide 1.2s ease-in-out infinite;
}

@keyframes vp-asr-slide {
  0%   { transform: translateX(-100%); }
  100% { transform: translateX(360%); }
}

.vp-asr-error {
  position: absolute;
  left: 12px;
  right: 12px;
  bottom: 96px;
  pointer-events: none;
  background: rgba(0, 0, 0, 0.6);
  border-radius: 4px;
  padding: 5px 8px;
  color: #ff9a9a;
  font-size: 11px;
  line-height: 1.4;
}

/* Controls */
.vp-controls {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  padding: 6px 10px 10px;
  background: linear-gradient(transparent, rgba(0, 0, 0, 0.82));
}

.vp-buttons {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
  flex-wrap: wrap;
  max-height: 90px;
  overflow: hidden;
  transition: opacity 0.2s, max-height 0.2s, margin-top 0.2s;
}
/* Only the buttons auto-hide; the progress bar above them stays put. */
.vp-buttons.collapsed {
  opacity: 0;
  max-height: 0;
  margin-top: 0;
  pointer-events: none;
}

.vp-progress {
  display: flex;
  align-items: center;
  gap: 8px;
}
.vp-time {
  color: #fff;
  font-size: 11px;
  min-width: 42px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}
.vp-seek {
  flex: 1;
  accent-color: var(--accent);
  cursor: pointer;
}

.vp-buttons {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
  flex-wrap: wrap;
}

.vp-vol {
  display: flex;
  align-items: center;
  gap: 4px;
}
.vp-vol-range {
  width: 84px;
  accent-color: var(--accent);
}

.vp-select {
  background: var(--panel-bg);
  color: var(--text);
  border: 1px solid var(--border);
  border-radius: 3px;
  padding: 3px 4px;
  font-size: 12px;
  max-width: 160px;
}

.vp-sub {
  display: flex;
  align-items: center;
  gap: 4px;
}

.vp-offset {
  font-size: 11px;
  color: #fff;
  margin-left: auto;
}

/* Fallback */
.vp-fallback {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 36px;
  text-align: center;
}
.vp-fallback-icon { font-size: 48px; }
.vp-fallback-msg { color: var(--text); font-size: 14px; }
.vp-fallback-hint { color: var(--text-dim); font-size: 12px; }
</style>
