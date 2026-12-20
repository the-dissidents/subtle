<script lang="ts">
import { onMount } from 'svelte';
import { _ } from 'svelte-i18n';
import * as z from 'zod/v4-mini';
import { ConfigRow, ConfigTable, NumberInput } from '@the_dissidents/svelte-ui';
import { CircleXIcon, RotateCcwIcon, ScanTextIcon } from '@lucide/svelte';

import DialogBase from '../DialogBase.svelte';
import TimestampInput from '../TimestampInput.svelte';
import { Basic } from '../Basic';
import {
  MAPI,
  type OcrAnchor,
  type OcrRect,
  type OcrLanguageInfo,
  type OcrPreviewFrame,
  type OcrRoi,
} from '../API';
import { Memorized } from '$lib/config/MemorizedValue.svelte';
import { Playback } from '$lib/frontend/Playback';
import type { Subtitles } from '$lib/core/Subtitles.svelte';
import {
  clampOcrRoi,
  DEFAULT_OCR_ROI,
  getBitmapSubtitleStreams,
  ocrCuesToSubtitles,
} from '$lib/core/OcrUtils';

export type OcrDialogMode = 'hardSub' | 'vobSub';

interface Props {
  args: [initialMode?: OcrDialogMode, initialStreamIndex?: number];
  close: (ret: Subtitles | null) => void;
}

const ZOcrMemorized = z.object({
  language: z.string(),
  sampleFps: z.number(),
  similarityPercent: z.number(),
  confidencePercent: z.optional(z.number()),
  highContrast: z.boolean(),
  autoDetectRoi: z.optional(z.boolean()),
  roi: z.object({
    x: z.number(),
    y: z.number(),
    width: z.number(),
    height: z.number(),
  }),
});

const savedSettings = Memorized.$('ocrDialogSettings', ZOcrMemorized, {
  language: 'auto',
  sampleFps: 3,
  similarityPercent: 85,
  confidencePercent: 90,
  highContrast: false,
  autoDetectRoi: true,
  roi: { ...DEFAULT_OCR_ROI },
});

const FALLBACK_LANGUAGES: OcrLanguageInfo[] = [
  { tag: 'auto', displayName: 'Auto / Multilingual (50+ Languages)', installed: true },
  { tag: 'multi', displayName: 'Multilingual Mixed (CJK + Latin)', installed: true },
  { tag: 'zh-Hans', displayName: '简体中文 (Simplified Chinese)', installed: true },
  { tag: 'zh-Hant', displayName: '繁體中文 (Traditional Chinese)', installed: true },
  { tag: 'ja', displayName: '日本語 (Japanese)', installed: true },
  { tag: 'en', displayName: 'English', installed: true },
  { tag: 'fr', displayName: 'Français (French)', installed: true },
  { tag: 'de', displayName: 'Deutsch (German)', installed: true },
  { tag: 'it', displayName: 'Italiano (Italian)', installed: true },
  { tag: 'es', displayName: 'Español (Spanish)', installed: true },
];

type DragHandle = 'move' | 'new' | 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';

let { args, close }: Props = $props();

let inner: DialogBase;
let previewCanvas: HTMLCanvasElement | undefined = $state();
let roiStage: HTMLDivElement | undefined = $state();

const player = Playback.player;
const videoPath = player?.source ?? '';
const mediaDuration = Math.max(0, Playback.duration);
const vobSubStreams = player ? getBitmapSubtitleStreams(player.streams) : [];
const hasVideoStream = !!player?.streams.some((s) => s.type === 'video');

// svelte-ignore state_referenced_locally
const requestedMode = args[0];
// svelte-ignore state_referenced_locally
const requestedStreamIdx = args[1];

let mode = $state<OcrDialogMode>(
  requestedMode === 'vobSub' && vobSubStreams.length > 0
    ? 'vobSub'
    : hasVideoStream
      ? 'hardSub'
      : vobSubStreams.length > 0
        ? 'vobSub'
        : 'hardSub'
);

let selectedVobSubStream = $state<number>(
  requestedStreamIdx !== undefined && vobSubStreams.some((s) => s.index === requestedStreamIdx)
    ? requestedStreamIdx
    : (vobSubStreams[0]?.index ?? -1)
);

let languages = $state<OcrLanguageInfo[]>(FALLBACK_LANGUAGES);
let language = $state<string>(savedSettings.get().language);
let sampleFps = $state<number>(savedSettings.get().sampleFps);
let similarityPercent = $state<number>(savedSettings.get().similarityPercent);
let confidencePercent = $state<number>(savedSettings.get().confidencePercent ?? 90);
let highContrast = $state<boolean>(savedSettings.get().highContrast);
let autoDetectRoi = $state<boolean>(savedSettings.get().autoDetectRoi ?? true);
let roi = $state<OcrRoi>(clampOcrRoi(savedSettings.get().roi));
let detectedAnchors = $state<OcrAnchor[]>([]);
let isProbingAnchors = $state<boolean>(false);
let isAutoProbingAnchors = $state<boolean>(false);

let previewTime = $state<number>(
  Playback.position > 0.05
    ? Playback.toMediaTime(Playback.position)
    : Math.min(mediaDuration * 0.1, Math.max(0, mediaDuration - 0.5))
);

// OCR timeline range (media time). Defaults to the editor's In/Out points when set, else the whole file.
const initialPlayArea = Playback.playArea.value;
let rangeStart = $state<number>(
  initialPlayArea.start !== undefined
    ? Math.max(0, Math.min(mediaDuration, Playback.toMediaTime(initialPlayArea.start)))
    : 0
);
let rangeEnd = $state<number>(
  initialPlayArea.end !== undefined
    ? Math.max(0, Math.min(mediaDuration, Playback.toMediaTime(initialPlayArea.end)))
    : mediaDuration
);
const rangeValid = $derived(
  mediaDuration <= 0
    ? (rangeStart === 0 && rangeEnd === 0) || rangeEnd > rangeStart + 0.2
    : rangeEnd > rangeStart + 0.2
);
const isFullRange = $derived(
  mediaDuration <= 0
    ? rangeStart <= 0.05 && rangeEnd <= 0.05
    : rangeStart <= 0.05 && rangeEnd >= mediaDuration - 0.05
);
let frameLoading = $state<boolean>(false);
let frameError = $state<string>('');
let displayResolution = $state<[number, number]>(
  player?.videoSize
    ? [player.videoSize[0] * (player.sampleAspectRatio ?? 1), player.videoSize[1]]
    : [1920, 1080]
);

let isRunning = $state<boolean>(false);
let isCancelling = $state<boolean>(false);
let activeTaskId: number | null = null;
let taskSeq = Math.floor(Math.random() * 1_000_000) + 1;

let progressRatio = $state<number>(0);
let progressTimestamp = $state<number>(0);
let recognizedCount = $state<number>(0);
let progressSpeedUp = $state<number>(0);
let noticeMessage = $state<string>('');
let errorMessage = $state<string>('');

let completedSubs: Subtitles | null = null;
let cancelWaiter: (() => void) | null = null;

// Coalesced single-flight preview loader so scrubbing slider never queues excess backend calls.
let previewFetchBusy = false;
let pendingPreviewTime: number | null = null;

// Live detection visualization during OCR work: refresh at a throttled interval to avoid
// disrupting the backend scan with frequent preview-frame grabs.
const LIVE_PREVIEW_INTERVAL_MS = 1000;
let livePreviewTimer: ReturnType<typeof setInterval> | undefined;
let livePreviewBusy = false;
let livePreviewSeq = 0;
let latestDetection: { time: number; boxes: OcrRect[] } | null = null;
let liveDetectedBoxes = $state<OcrRect[]>([]);

const selectedLangInfo = $derived(languages.find((l) => l.tag === language));
const roiPixelSummary = $derived.by(() => {
  const [dw, dh] = displayResolution;
  const px = Math.round(roi.x * dw);
  const py = Math.round(roi.y * dh);
  const pw = Math.round(roi.width * dw);
  const ph = Math.round(roi.height * dh);
  return `${px}, ${py} — ${pw} × ${ph} px`;
});
const previewStageStyle = $derived.by(() => {
  const [dw, dh] = displayResolution;
  const safeW = dw > 0 ? dw : 16;
  const safeH = dh > 0 ? dh : 9;
  const maxWidth = (300 * safeW) / safeH;
  return `width: min(100%, ${maxWidth.toFixed(2)}px); aspect-ratio: ${safeW} / ${safeH};`;
});

function persistSettings() {
  savedSettings.set({
    language,
    sampleFps: Math.min(8, Math.max(1, sampleFps)),
    similarityPercent: Math.min(98, Math.max(75, similarityPercent)),
    confidencePercent: Math.min(99, Math.max(0, confidencePercent)),
    highContrast,
    autoDetectRoi,
    roi: clampOcrRoi(roi),
  });
}

async function runAnchorProbePreview() {
  if (isRunning || isProbingAnchors || !videoPath || !hasVideoStream) return;
  if (!rangeValid) {
    errorMessage = $_('ocrdialog.time-range-invalid');
    return;
  }
  isProbingAnchors = true;
  errorMessage = '';
  noticeMessage = '';
  progressRatio = 0;
  progressTimestamp = 0;
  recognizedCount = 0;
  progressSpeedUp = 0;
  try {
    const [probeStart, probeEnd] = rangeArgs();
    const anchors = await MAPI.ocrDetectAnchors(
      videoPath,
      -1,
      language,
      probeStart,
      probeEnd,
      (ev) => {
        if (ev.event === 'progress') {
          progressRatio = ev.data.progress;
          progressTimestamp = ev.data.currentTime;
          recognizedCount = ev.data.recognizedCount;
          progressSpeedUp = ev.data.speedUp;
        } else if (ev.event === 'notice') {
          noticeMessage = ev.data.message;
        }
      }
    );
    detectedAnchors = anchors;
    progressRatio = 1;
    if (anchors.length > 0) {
      autoDetectRoi = true;
      persistSettings();
      noticeMessage = $_('ocrdialog.anchors-locked', { values: { n: anchors.length } });
    } else {
      noticeMessage = $_('ocrdialog.empty-result');
    }
  } catch (e) {
    errorMessage = String(e);
  } finally {
    isProbingAnchors = false;
  }
}

function renderPreviewFrame(frame: OcrPreviewFrame) {
  displayResolution = [frame.displayWidth, frame.displayHeight];
  if (previewCanvas) {
    previewCanvas.width = frame.width;
    previewCanvas.height = frame.height;
    const ctx = previewCanvas.getContext('2d');
    if (ctx) {
      const imgData = new ImageData(frame.rgba, frame.width, frame.height);
      ctx.putImageData(imgData, 0, 0);
    }
  }
}

async function refreshLivePreview() {
  if (!isRunning || livePreviewBusy || !videoPath || !hasVideoStream) return;
  const detection = latestDetection;
  if (!detection) return;

  livePreviewBusy = true;
  const seq = livePreviewSeq;
  try {
    const frame = await MAPI.ocrGrabPreviewFrame(videoPath, -1, detection.time, 960);
    if (seq !== livePreviewSeq || !isRunning) return;
    renderPreviewFrame(frame);
    previewTime = frame.time;
    liveDetectedBoxes = detection.boxes;
  } catch {
    // Live preview is best-effort; do not disturb OCR with preview errors.
  } finally {
    if (seq === livePreviewSeq) livePreviewBusy = false;
  }
}

function stopLivePreview() {
  if (livePreviewTimer !== undefined) {
    clearInterval(livePreviewTimer);
    livePreviewTimer = undefined;
  }
  livePreviewSeq += 1;
  livePreviewBusy = false;
  latestDetection = null;
  liveDetectedBoxes = [];
}

function startLivePreview() {
  stopLivePreview();
  livePreviewTimer = setInterval(() => void refreshLivePreview(), LIVE_PREVIEW_INTERVAL_MS);
}

async function requestPreviewFrame(targetTime: number) {
  if (!videoPath || !hasVideoStream) return;
  const clamped = Math.max(0, Math.min(mediaDuration > 0 ? mediaDuration : targetTime, targetTime));
  previewTime = clamped;

  if (previewFetchBusy) {
    pendingPreviewTime = clamped;
    return;
  }

  previewFetchBusy = true;
  frameLoading = true;
  frameError = '';

  let nextToLoad: number | null = clamped;
  while (nextToLoad !== null) {
    const t = nextToLoad;
    nextToLoad = null;
    try {
      const frame = await MAPI.ocrGrabPreviewFrame(videoPath, -1, t, 960);
      renderPreviewFrame(frame);
      frameError = '';
    } catch (e) {
      frameError = String(e);
    }
    if (pendingPreviewTime !== null) {
      nextToLoad = pendingPreviewTime;
      pendingPreviewTime = null;
    }
  }

  frameLoading = false;
  previewFetchBusy = false;
}

function stepPreviewTime(delta: number) {
  const next = Math.max(0, Math.min(mediaDuration, previewTime + delta));
  void requestPreviewFrame(next);
}

function jumpToPlayhead() {
  const t = Math.max(0, Playback.toMediaTime(Playback.position));
  void requestPreviewFrame(t);
}

function resetRoi() {
  roi = { ...DEFAULT_OCR_ROI };
  persistSettings();
}

function setRangeStartToPreview() {
  rangeStart = Math.max(0, mediaDuration > 0 ? Math.min(previewTime, mediaDuration) : previewTime);
  detectedAnchors = [];
}

function setRangeEndToPreview() {
  rangeEnd = Math.max(0, mediaDuration > 0 ? Math.min(previewTime, mediaDuration) : previewTime);
  detectedAnchors = [];
}

function resetRange() {
  rangeStart = 0;
  rangeEnd = mediaDuration;
  detectedAnchors = [];
}

/** Returns `[start, end]` for the backend, using `null` for open-ended (whole-file) bounds. */
function rangeArgs(): [number | null, number | null] {
  if (isFullRange) return [null, null];
  return [
    rangeStart > 0.05 ? rangeStart : null,
    mediaDuration > 0 && rangeEnd >= mediaDuration - 0.05 ? null : (rangeEnd > 0.05 ? rangeEnd : null),
  ];
}

function beginRoiDrag(ev: MouseEvent, handle: DragHandle) {
  if (isRunning || !roiStage) return;
  ev.preventDefault();
  ev.stopPropagation();

  const rect = roiStage.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return;

  const startMouseX = (ev.clientX - rect.left) / rect.width;
  const startMouseY = (ev.clientY - rect.top) / rect.height;
  const startRoi = { ...roi };

  const onMove = (moveEv: MouseEvent) => {
    const curX = Math.min(1, Math.max(0, (moveEv.clientX - rect.left) / rect.width));
    const curY = Math.min(1, Math.max(0, (moveEv.clientY - rect.top) / rect.height));
    const dx = curX - startMouseX;
    const dy = curY - startMouseY;

    const MIN_W = 0.05;
    const MIN_H = 0.04;

    if (handle === 'move') {
      roi = clampOcrRoi({
        x: Math.min(1 - startRoi.width, Math.max(0, startRoi.x + dx)),
        y: Math.min(1 - startRoi.height, Math.max(0, startRoi.y + dy)),
        width: startRoi.width,
        height: startRoi.height,
      });
      return;
    }

    if (handle === 'new') {
      const x0 = Math.min(startMouseX, curX);
      const y0 = Math.min(startMouseY, curY);
      const w = Math.max(MIN_W, Math.abs(curX - startMouseX));
      const h = Math.max(MIN_H, Math.abs(curY - startMouseY));
      roi = clampOcrRoi({ x: x0, y: y0, width: w, height: h });
      return;
    }

    let left = startRoi.x;
    let top = startRoi.y;
    let right = startRoi.x + startRoi.width;
    let bottom = startRoi.y + startRoi.height;

    if (handle.includes('w')) left = Math.min(right - MIN_W, Math.max(0, left + dx));
    if (handle.includes('e')) right = Math.max(left + MIN_W, Math.min(1, right + dx));
    if (handle.includes('n')) top = Math.min(bottom - MIN_H, Math.max(0, top + dy));
    if (handle.includes('s')) bottom = Math.max(top + MIN_H, Math.min(1, bottom + dy));

    roi = clampOcrRoi({
      x: left,
      y: top,
      width: right - left,
      height: bottom - top,
    });
  };

  const onUp = () => {
    document.removeEventListener('mousemove', onMove);
    document.removeEventListener('mouseup', onUp);
    persistSettings();
  };

  document.addEventListener('mousemove', onMove);
  document.addEventListener('mouseup', onUp);
}

async function startOcr() {
  if (isRunning || !videoPath) return;
  if (mode === 'vobSub' && selectedVobSubStream < 0) {
    errorMessage = $_('ocrdialog.no-vobsub-track');
    return;
  }
  if (mode === 'hardSub' && !hasVideoStream) {
    errorMessage = $_('ocrdialog.no-video-track');
    return;
  }
  if (!rangeValid) {
    errorMessage = $_('ocrdialog.time-range-invalid');
    return;
  }
  const [taskStart, taskEnd] = rangeArgs();
  const confidenceThreshold = Math.min(0.99, Math.max(0, confidencePercent / 100));

  persistSettings();
  errorMessage = '';
  noticeMessage = '';
  progressRatio = 0;
  progressTimestamp = 0;
  recognizedCount = 0;
  progressSpeedUp = 0;
  isCancelling = false;
  isRunning = true;
  isAutoProbingAnchors = mode === 'hardSub' && autoDetectRoi && detectedAnchors.length === 0;
  startLivePreview();

  taskSeq += 1;
  const taskId = taskSeq;
  activeTaskId = taskId;

  try {
    await MAPI.ocrStartTask(
      {
        taskId,
        path: videoPath,
        language,
        similarityThreshold: Math.min(0.98, Math.max(0.75, similarityPercent / 100)),
        confidenceThreshold,
        startTime: taskStart,
        endTime: taskEnd,
        source:
          mode === 'vobSub'
            ? {
                mode: 'vobSub',
                subtitleStreamIndex: selectedVobSubStream,
              }
            : {
                mode: 'hardSub',
                videoStreamIndex: -1,
                roi: clampOcrRoi(roi),
                sampleFps: Math.min(8, Math.max(1, sampleFps)),
                highContrast,
                autoDetectRoi,
                anchors: autoDetectRoi ? detectedAnchors : [],
              },
      },
      (ev) => {
        if (activeTaskId !== taskId) return;
        switch (ev.event) {
          case 'progress':
            progressRatio = ev.data.progress;
            progressTimestamp = ev.data.currentTime;
            recognizedCount = ev.data.recognizedCount;
            progressSpeedUp = ev.data.speedUp;
            break;
          case 'anchorsDetected':
            detectedAnchors = ev.data.anchors;
            isAutoProbingAnchors = false;
            break;
          case 'detectedBoxes':
            latestDetection = { time: ev.data.time, boxes: ev.data.boxes };
            break;
          case 'notice':
            noticeMessage = ev.data.message;
            break;
          case 'cancelled': {
            isRunning = false;
            isCancelling = false;
            isAutoProbingAnchors = false;
            activeTaskId = null;
            stopLivePreview();
            const parsed = ocrCuesToSubtitles(ev.data.cues, confidenceThreshold, detectedAnchors);
            if (parsed && parsed.entries.length > 0) {
              recognizedCount = parsed.entries.length;
              completedSubs = parsed;
              noticeMessage = $_('ocrdialog.cancelled-retained', {
                values: { n: parsed.entries.length },
              });
            } else {
              noticeMessage = $_('ocrdialog.cancelled');
            }
            const waiter = cancelWaiter;
            cancelWaiter = null;
            waiter?.();
            break;
          }
          case 'error':
            isRunning = false;
            isCancelling = false;
            isAutoProbingAnchors = false;
            activeTaskId = null;
            stopLivePreview();
            errorMessage = ev.data.message;
            {
              const waiter = cancelWaiter;
              cancelWaiter = null;
              waiter?.();
            }
            break;
          case 'completed': {
            progressRatio = 1;
            isRunning = false;
            isCancelling = false;
            isAutoProbingAnchors = false;
            activeTaskId = null;
            stopLivePreview();

            const parsed = ocrCuesToSubtitles(ev.data.cues, confidenceThreshold, detectedAnchors);
            if (!parsed || parsed.entries.length === 0) {
              recognizedCount = 0;
              errorMessage = $_('ocrdialog.empty-result');
              return;
            }
            recognizedCount = parsed.entries.length;
            completedSubs = parsed;
            inner.close('done');
            break;
          }
        }
      }
    );
  } catch (e) {
    isRunning = false;
    isCancelling = false;
    isAutoProbingAnchors = false;
    activeTaskId = null;
    stopLivePreview();
    errorMessage = String(e);
  }
}

async function cancelOcr() {
  if (!isRunning || activeTaskId === null || isCancelling) return;
  isCancelling = true;
  await MAPI.ocrCancelTask(activeTaskId);
}

function localizedLangLabel(item: OcrLanguageInfo): string {
  const statusTag = item.installed
    ? ''
    : ` [${$_('ocrdialog.lang-fallback-badge')}]`;
  if (item.tag === 'auto') return $_('ocrdialog.lang-auto');
  if (item.tag === 'multi') return $_('ocrdialog.lang-multi');
  return `${item.displayName}${statusTag}`;
}

onMount(async () => {
  void MAPI.ocrGetLanguages()
    .then((list) => {
      if (list.length > 0) {
        languages = list;
        if (!list.some((l) => l.tag === language)) {
          language = 'auto';
        }
      }
    })
    .catch(() => {
      // keep fallback language presets
    });

  if (hasVideoStream) {
    void requestPreviewFrame(previewTime);
  }

  await inner.showModal!();

  if (activeTaskId !== null) {
    const pendingTaskId = activeTaskId;
    const waitForCancelled = new Promise<void>((resolve) => {
      cancelWaiter = resolve;
    });
    try {
      await MAPI.ocrCancelTask(pendingTaskId);
      await Promise.race([
        waitForCancelled,
        new Promise<void>((resolve) => setTimeout(resolve, 5000)),
      ]);
    } catch {
      // ignore cancellation failure and close with whatever result is available
    }
    if (activeTaskId === pendingTaskId) activeTaskId = null;
    cancelWaiter = null;
  }
  stopLivePreview();
  close(completedSubs);
});
</script>

<DialogBase
  bind:this={inner}
  maxWidth="54em"
  buttons={[
    {
      name: 'close',
      localizedName: () => $_('comparedialog.close'),
      disabled: () => isCancelling,
    },
  ]}
>
  {#snippet header()}
    <div class="dialog-header-row">
      <h3>{$_('ocrdialog.header')}</h3>
      <button
        type="button"
        class="header-close-btn"
        title={$_('comparedialog.close')}
        aria-label={$_('comparedialog.close')}
        disabled={isCancelling}
        onclick={() => inner.close('close')}
      >
        <CircleXIcon />
      </button>
    </div>
  {/snippet}

  <!-- Mode Switcher -->
  <div class="mode-bar">
    <button
      type="button"
      class:selected={mode === 'hardSub'}
      disabled={isRunning || !hasVideoStream}
      onclick={() => {
        mode = 'hardSub';
        errorMessage = '';
      }}
    >
      {$_('ocrdialog.mode-hardsub')}
    </button>
    <button
      type="button"
      class:selected={mode === 'vobSub'}
      disabled={isRunning || vobSubStreams.length === 0}
      onclick={() => {
        mode = 'vobSub';
        errorMessage = '';
      }}
    >
      {$_('ocrdialog.mode-vobsub')}
      {#if vobSubStreams.length > 0}
        <span class="badge">{vobSubStreams.length}</span>
      {/if}
    </button>
    {#if vobSubStreams.length === 0}
      <span class="mode-hint">{$_('ocrdialog.no-vobsub-track')}</span>
    {/if}
  </div>

  <!-- OCR Configuration -->
  <ConfigTable>
    {#if mode === 'vobSub'}
      <ConfigRow name={$_('ocrdialog.vobsub-track')}>
        <select
          bind:value={selectedVobSubStream}
          disabled={isRunning || vobSubStreams.length === 0}
        >
          {#each vobSubStreams as s}
            <option value={s.index}>
              [{s.index}] {s.codecId ?? 'bitmap'} ({s.languageCode})
            </option>
          {/each}
        </select>
        <div class="hint">{$_('ocrdialog.vobsub-hint')}</div>
      </ConfigRow>
    {/if}

    <ConfigRow name={$_('ocrdialog.language')}>
      <select
        bind:value={language}
        disabled={isRunning}
        onchange={() => persistSettings()}
      >
        {#each languages as item}
          <option value={item.tag}>{localizedLangLabel(item)}</option>
        {/each}
      </select>
      {#if selectedLangInfo && !selectedLangInfo.installed}
        <div class="hint warning">{$_('ocrdialog.lang-not-installed-hint')}</div>
      {:else}
        <div class="hint">{$_('ocrdialog.lang-self-contained-hint')}</div>
      {/if}
    </ConfigRow>

    <ConfigRow name={$_('ocrdialog.similarity')}>
      <div class="inline-controls">
        <NumberInput
          min="75"
          max="98"
          step="1"
          disabled={isRunning}
          bind:value={similarityPercent}
          onchange={() => persistSettings()}
        />
        <span>%</span>
        <span class="hint-inline">{$_('ocrdialog.similarity-d')}</span>
      </div>
    </ConfigRow>

    <ConfigRow name={$_('ocrdialog.confidence-threshold')}>
      <div class="inline-controls">
        <NumberInput
          min="0"
          max="99"
          step="1"
          disabled={isRunning}
          bind:value={confidencePercent}
          onchange={() => persistSettings()}
        />
        <span>%</span>
        <span class="hint-inline">{$_('ocrdialog.confidence-threshold-d')}</span>
      </div>
    </ConfigRow>

    <ConfigRow name={$_('ocrdialog.time-range')}>
      <div class="inline-controls">
        <TimestampInput
          tight
          disabled={isRunning}
          bind:timestamp={rangeStart}
          oninput={() => { detectedAnchors = []; }}
        />
        <span>→</span>
        <TimestampInput
          tight
          disabled={isRunning}
          bind:timestamp={rangeEnd}
          oninput={() => { detectedAnchors = []; }}
        />
        {#if mode === 'hardSub'}
          <button type="button" class="range-btn" disabled={isRunning}
            onclick={() => setRangeStartToPreview()}>
            {$_('ocrdialog.range-set-start')}
          </button>
          <button type="button" class="range-btn" disabled={isRunning}
            onclick={() => setRangeEndToPreview()}>
            {$_('ocrdialog.range-set-end')}
          </button>
        {/if}
        <button type="button" class="range-btn" disabled={isRunning || isFullRange}
          onclick={() => resetRange()}>
          {$_('ocrdialog.range-reset')}
        </button>
      </div>
      {#if !rangeValid}
        <div class="hint warning">{$_('ocrdialog.time-range-invalid')}</div>
      {:else}
        <div class="hint">{$_('ocrdialog.time-range-d')}</div>
      {/if}
    </ConfigRow>

    {#if mode === 'hardSub'}
      <ConfigRow name={$_('ocrdialog.sampling')}>
        <div class="inline-controls">
          <NumberInput
            min="1"
            max="8"
            step="0.5"
            disabled={isRunning}
            bind:value={sampleFps}
            onchange={() => persistSettings()}
          />
          <span>FPS</span>
          <label class="checkbox-label">
            <input
              type="checkbox"
              disabled={isRunning}
              bind:checked={highContrast}
              onchange={() => persistSettings()}
            />
            {$_('ocrdialog.high-contrast')}
          </label>
        </div>
        <div class="hint">{$_('ocrdialog.sampling-d')}</div>
      </ConfigRow>
    {/if}
  </ConfigTable>

  <!-- Hard-Subtitle Single-Frame Preview & Auto/Manual ROI Box -->
  {#if mode === 'hardSub'}
    <div class="roi-section">
      <div class="roi-toolbar">
        <label class="auto-roi-toggle">
          <input
            type="checkbox"
            disabled={isRunning || isProbingAnchors}
            bind:checked={autoDetectRoi}
            onchange={() => persistSettings()}
          />
          <span class="section-title">{$_('ocrdialog.auto-roi')}</span>
        </label>

        {#if autoDetectRoi}
          {#if detectedAnchors.length > 0}
            <span class="roi-coords locked">
              {$_('ocrdialog.anchors-locked', { values: { n: detectedAnchors.length } })}
            </span>
          {/if}
          <button
            type="button"
            class="compact right-align"
            disabled={isRunning || isProbingAnchors}
            onclick={() => void runAnchorProbePreview()}
          >
            <ScanTextIcon />&nbsp;{isProbingAnchors
              ? $_('ocrdialog.probing-anchors')
              : $_('ocrdialog.probe-anchors')}
          </button>
        {:else}
          <span class="roi-coords">{roiPixelSummary}</span>
          <button
            type="button"
            class="compact"
            disabled={isRunning}
            onclick={() => resetRoi()}
          >
            <RotateCcwIcon />&nbsp;{$_('ocrdialog.roi-reset')}
          </button>
        {/if}
      </div>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="roi-stage"
        class:disabled={isRunning}
        class:auto-mode={autoDetectRoi}
        style={previewStageStyle}
        bind:this={roiStage}
        onmousedown={(ev) => {
          if (!autoDetectRoi) beginRoiDrag(ev, 'new');
        }}
      >
        <canvas bind:this={previewCanvas}></canvas>

        {#if autoDetectRoi}
          {#if detectedAnchors.length > 0}
            {#each detectedAnchors as anc, idx}
              <div
                class="anchor-band"
                class:secondary={idx > 0}
                style="left: {anc.x * 100}%; top: {anc.y * 100}%; width: {anc.width * 100}%; height: {anc.height * 100}%;"
              >
                <span class="anchor-tag">#{idx + 1}</span>
              </div>
            {/each}
          {:else}
            <div class="auto-stage-hint">{$_('ocrdialog.auto-roi-badge')}</div>
          {/if}
        {:else}
          <!-- Dimmed area outside ROI via 4 non-overlapping masks -->
          <div
            class="mask"
            style="top: 0; left: 0; width: 100%; height: {roi.y * 100}%;"
          ></div>
          <div
            class="mask"
            style="top: {(roi.y + roi.height) * 100}%; left: 0; width: 100%; height: {(1 - roi.y - roi.height) * 100}%;"
          ></div>
          <div
            class="mask"
            style="top: {roi.y * 100}%; left: 0; width: {roi.x * 100}%; height: {roi.height * 100}%;"
          ></div>
          <div
            class="mask"
            style="top: {roi.y * 100}%; left: {(roi.x + roi.width) * 100}%; width: {(1 - roi.x - roi.width) * 100}%; height: {roi.height * 100}%;"
          ></div>

          <!-- Draggable & 8-handle Resizable ROI Rectangle -->
          <div
            class="roi-box"
            style="left: {roi.x * 100}%; top: {roi.y * 100}%; width: {roi.width * 100}%; height: {roi.height * 100}%;"
            onmousedown={(ev) => beginRoiDrag(ev, 'move')}
          >
            <span class="handle nw" onmousedown={(ev) => beginRoiDrag(ev, 'nw')}></span>
            <span class="handle n" onmousedown={(ev) => beginRoiDrag(ev, 'n')}></span>
            <span class="handle ne" onmousedown={(ev) => beginRoiDrag(ev, 'ne')}></span>
            <span class="handle e" onmousedown={(ev) => beginRoiDrag(ev, 'e')}></span>
            <span class="handle se" onmousedown={(ev) => beginRoiDrag(ev, 'se')}></span>
            <span class="handle s" onmousedown={(ev) => beginRoiDrag(ev, 's')}></span>
            <span class="handle sw" onmousedown={(ev) => beginRoiDrag(ev, 'sw')}></span>
            <span class="handle w" onmousedown={(ev) => beginRoiDrag(ev, 'w')}></span>
          </div>
        {/if}

        {#each liveDetectedBoxes as box}
          <div
            class="detected-box"
            style="left: {box.x * 100}%; top: {box.y * 100}%; width: {box.width * 100}%; height: {box.height * 100}%;"
            title={`${box.text} (${box.confidence.toFixed(3)})`}
          ></div>
        {/each}

        {#if frameLoading}
          <div class="stage-badge">{$_('ocrdialog.loading-frame')}</div>
        {/if}
        {#if frameError}
          <div class="stage-badge error">{frameError}</div>
        {/if}
      </div>

      <!-- Preview Timestamp Scrubber -->
      <div class="time-scrubber">
        <span class="scrubber-label">{$_('ocrdialog.preview-time')}</span>
        <input
          type="range"
          class="flexgrow"
          min="0"
          max={Math.max(0.1, mediaDuration)}
          step="0.1"
          disabled={isRunning || mediaDuration <= 0}
          value={previewTime}
          oninput={(ev) => void requestPreviewFrame(Number(ev.currentTarget.value))}
        />
        <TimestampInput
          tight
          disabled={isRunning}
          bind:timestamp={previewTime}
          oninput={(t) => void requestPreviewFrame(t)}
          onchange={(t) => void requestPreviewFrame(t)}
        />
        <div class="step-buttons">
          <button type="button" disabled={isRunning} onclick={() => stepPreviewTime(-5)}>-5s</button>
          <button type="button" disabled={isRunning} onclick={() => stepPreviewTime(-1)}>-1s</button>
          <button type="button" disabled={isRunning} onclick={() => stepPreviewTime(1)}>+1s</button>
          <button type="button" disabled={isRunning} onclick={() => stepPreviewTime(5)}>+5s</button>
          <button type="button" disabled={isRunning} onclick={() => jumpToPlayhead()}>
            {$_('ocrdialog.use-playhead')}
          </button>
        </div>
      </div>
    </div>
  {/if}

  <!-- Progress, Status & Action Control -->
  <div class="progress-panel">
    <div class="progress-stats">
      <span>
        {$_('ocrdialog.progress')}：<strong>{(progressRatio * 100).toFixed(1)}%</strong>
      </span>
      <span>
        {$_('ocrdialog.current-timestamp')}：<code>{Basic.formatTimestamp(progressTimestamp)}</code>
      </span>
      <span>
        {#if isProbingAnchors || isAutoProbingAnchors}
          {$_('ocrdialog.probed-frames')}：<strong>{recognizedCount}</strong>
        {:else}
          {$_('ocrdialog.recognized-count')}：<strong>{recognizedCount}</strong>
        {/if}
      </span>
      {#if progressSpeedUp > 0.05}
        <span>
          {$_('ocrdialog.speedup')}：<strong>{progressSpeedUp.toFixed(1)}x</strong>
        </span>
      {/if}
    </div>
    <progress class="wide" max="1" value={progressRatio}></progress>

    {#if noticeMessage}
      <div class="status-msg notice">{noticeMessage}</div>
    {/if}
    {#if errorMessage}
      <div class="status-msg error">{errorMessage}</div>
    {/if}

    <div class="action-row">
      {#if !isRunning}
        <button
          type="button"
          class="wide action-btn"
          disabled={isProbingAnchors || !rangeValid || (mode === 'vobSub' && selectedVobSubStream < 0) || (mode === 'hardSub' && !hasVideoStream)}
          onclick={() => void startOcr()}
        >
          {$_('ocrdialog.start')}
        </button>
      {:else}
        <button
          type="button"
          class="wide cancel-btn"
          disabled={isCancelling}
          onclick={() => void cancelOcr()}
        >
          {isCancelling ? $_('ocrdialog.cancelling') : $_('ocrdialog.cancel-task')}
        </button>
      {/if}
    </div>
  </div>
</DialogBase>

<style lang="scss">
@use "../../util.scss" as *;

.dialog-header-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 0.5em;

  h3 {
    margin: 0;
  }

  .header-close-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 3px;
    border: none;
    background: transparent;
    box-shadow: none;
    opacity: 0.72;
    cursor: pointer;

    &:hover:not(:disabled) {
      opacity: 1;
    }
  }
}

.mode-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 0.75em;
  padding-bottom: 0.65em;
  @include separator(border-bottom);

  button {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 5px 12px;

    &.selected {
      font-weight: 600;
      @include colors(background-color, v(uchu-blue-1), v(uchu-yin-6));
      @include colors(border-color, v(uchu-blue-5), v(uchu-blue-4));
    }
  }

  .badge {
    @include code;
    font-size: 80%;
  }

  .mode-hint {
    margin-left: 6px;
    font-size: 85%;
    @include muted;
  }
}

.inline-controls {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.checkbox-label {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  margin-left: 8px;
}

.range-btn {
  padding: 2px 8px;
  font-size: 85%;
}

.hint {
  margin-top: 3px;
  font-size: 85%;
  @include muted;

  &.warning {
    @include warning-text;
  }
}

.hint-inline {
  font-size: 85%;
  @include muted;
}

.roi-section {
  margin-top: 0.6em;
  padding-top: 0.6em;
  @include separator(border-top);
}

.roi-toolbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 6px;

  .auto-roi-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    cursor: pointer;
  }

  .section-title {
    font-weight: 600;
    font-size: 90%;
  }

  .roi-coords {
    margin-left: auto;
    font-family: v(monospaceFontFamily);
    font-size: 85%;
    @include code;

    &.locked {
      color: #10b981;
    }
  }

  button.compact {
    display: inline-flex;
    align-items: center;
    padding: 2px 8px;
    font-size: 85%;

    &.right-align {
      margin-left: auto;
    }
  }
}

.roi-stage {
  position: relative;
  max-height: 300px;
  margin: 0 auto;
  overflow: hidden;
  border-radius: 4px;
  background-color: #111;
  cursor: crosshair;
  user-select: none;

  &.auto-mode {
    cursor: default;
  }

  &.disabled {
    pointer-events: none;
    opacity: 0.85;
  }

  .anchor-band {
    position: absolute;
    border: 2px solid #10b981;
    background: rgba(16, 185, 129, 0.16);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.55);
    pointer-events: none;

    &.secondary {
      border-color: #38bdf8;
      background: rgba(56, 189, 248, 0.16);
    }

    .anchor-tag {
      position: absolute;
      top: -1px;
      left: -1px;
      padding: 0 5px;
      font-size: 74%;
      font-weight: 600;
      background: #10b981;
      color: #052e16;
    }

    &.secondary .anchor-tag {
      background: #38bdf8;
      color: #082f49;
    }
  }

  .auto-stage-hint {
    position: absolute;
    bottom: 10px;
    left: 50%;
    transform: translateX(-50%);
    padding: 4px 12px;
    border-radius: 4px;
    font-size: 82%;
    background: rgba(0, 0, 0, 0.72);
    color: #e5e7eb;
    white-space: nowrap;
    max-width: 94%;
    overflow: hidden;
    text-overflow: ellipsis;
    pointer-events: none;
  }

  canvas {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: fill;
  }

  .detected-box {
    position: absolute;
    border: 2px solid #f59e0b;
    background: rgba(245, 158, 11, 0.12);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.5);
    pointer-events: none;
  }

  .mask {
    position: absolute;
    background: rgba(0, 0, 0, 0.48);
    pointer-events: none;
  }

  .roi-box {
    position: absolute;
    border: 2px solid #38bdf8;
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.55);
    cursor: move;
  }

  .handle {
    position: absolute;
    width: 9px;
    height: 9px;
    background: #ffffff;
    border: 1.5px solid #0284c7;
    border-radius: 2px;

    &.nw { top: -5px; left: -5px; cursor: nwse-resize; }
    &.n  { top: -5px; left: calc(50% - 4.5px); cursor: ns-resize; }
    &.ne { top: -5px; right: -5px; cursor: nesw-resize; }
    &.e  { top: calc(50% - 4.5px); right: -5px; cursor: ew-resize; }
    &.se { bottom: -5px; right: -5px; cursor: nwse-resize; }
    &.s  { bottom: -5px; left: calc(50% - 4.5px); cursor: ns-resize; }
    &.sw { bottom: -5px; left: -5px; cursor: nesw-resize; }
    &.w  { top: calc(50% - 4.5px); left: -5px; cursor: ew-resize; }
  }

  .stage-badge {
    position: absolute;
    top: 8px;
    left: 8px;
    padding: 2px 8px;
    border-radius: 3px;
    font-size: 82%;
    background: rgba(0, 0, 0, 0.72);
    color: #f5f5f5;
    pointer-events: none;

    &.error {
      background: rgba(160, 24, 24, 0.88);
    }
  }
}

.time-scrubber {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 6px;

  .scrubber-label {
    font-size: 85%;
    @include muted;
  }

  .step-buttons {
    display: inline-flex;
    gap: 3px;

    button {
      padding: 2px 6px;
      font-size: 82%;
    }
  }
}

.progress-panel {
  margin-top: 0.75em;
  padding-top: 0.65em;
  @include separator(border-top);
}

.progress-stats {
  display: flex;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 4px;
  font-size: 88%;

  code {
    font-family: v(monospaceFontFamily);
    @include code;
  }
}

.wide {
  width: 100%;
}

.status-msg {
  margin-top: 5px;
  font-size: 86%;

  &.notice {
    @include info-text;
  }

  &.error {
    @include error-text;
  }
}

.action-row {
  margin-top: 8px;

  .action-btn {
    padding: 6px 12px;
    font-weight: 600;
  }

  .cancel-btn {
    padding: 6px 12px;
    font-weight: 600;
    @include error-text;
  }
}
</style>
