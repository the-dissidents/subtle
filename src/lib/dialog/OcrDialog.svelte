<script lang="ts">
import { onMount } from 'svelte';
import { _ } from 'svelte-i18n';
import * as z from 'zod/v4-mini';
import { ConfigRow, ConfigTable, NumberInput } from '@the_dissidents/svelte-ui';
import { CircleXIcon, PlusIcon, RotateCcwIcon, ScanTextIcon, Trash2Icon } from '@lucide/svelte';

import DialogBase from '../DialogBase.svelte';
import TimestampInput from '../TimestampInput.svelte';
import StyleSelect from '../StyleSelect.svelte';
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
import { Source } from '$lib/frontend/Source.svelte';
import type { SubtitleStyle, Subtitles } from '$lib/core/Subtitles.svelte';
import {
  clampOcrRoi,
  DEFAULT_OCR_ROI,
  getBitmapSubtitleStreams,
  OCR_EXTRA_STYLE_NAME,
  ocrCuesToSubtitles,
  type OcrRegionStyleAssignment,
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
});

const savedSettings = Memorized.$('ocrDialogSettings', ZOcrMemorized, {
  language: 'auto',
  sampleFps: 3,
  similarityPercent: 85,
  confidencePercent: 90,
  highContrast: false,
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

type DragHandle = 'move' | 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';
type RegionStyleMode = 'use' | 'new';

type OcrRegionState = {
  id: number;
  x: number;
  y: number;
  width: number;
  height: number;
  hitCount: number;
  styleMode: RegionStyleMode;
  style: SubtitleStyle;
  styleName: string;
};

let nextRegionId = 1;

function defaultRegionStyleName(existing: readonly OcrRegionState[], index: number): string {
  const names = new Set(Source.subs.styles.map((style) => style.name));
  for (const region of existing) {
    if (region.styleMode === 'new' && region.styleName.trim()) names.add(region.styleName.trim());
  }
  const base = `REGION_${index + 1}`;
  if (!names.has(base)) return base;
  let suffix = 1;
  while (names.has(`${base}_${suffix}`)) suffix += 1;
  return `${base}_${suffix}`;
}

function createRegion(
  rect: OcrRoi,
  hitCount: number,
  existing: readonly OcrRegionState[],
): OcrRegionState {
  const clamped = clampOcrRoi(rect);
  return {
    id: nextRegionId++,
    x: clamped.x,
    y: clamped.y,
    width: clamped.width,
    height: clamped.height,
    hitCount,
    styleMode: 'new',
    style: Source.subs.styles[0],
    styleName: defaultRegionStyleName(existing, existing.length),
  };
}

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
let isProbingAnchors = $state<boolean>(false);
let regions = $state<OcrRegionState[]>([createRegion(clampOcrRoi(DEFAULT_OCR_ROI), 0, [])]);
// svelte-ignore state_referenced_locally
let selectedRegionId = $state<number | null>(regions[0]?.id ?? null);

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
const selectedRegion = $derived(regions.find((region) => region.id === selectedRegionId) ?? null);
const selectedRegionIndex = $derived(regions.findIndex((region) => region.id === selectedRegionId));

function regionStyleError(region: OcrRegionState): string | null {
  if (region.styleMode !== 'new') return null;
  const name = region.styleName.trim();
  if (!name) return $_('ocrdialog.region-style-name-empty');
  if (name === OCR_EXTRA_STYLE_NAME) return $_('ocrdialog.region-style-name-reserved');
  if (Source.subs.styles.some((style) => style.name === name)) {
    return $_('ocrdialog.region-style-name-duplicate');
  }
  return null;
}

const hasInvalidRegionStyle = $derived(regions.some((region) => regionStyleError(region) !== null));
const selectedRegionStyleError = $derived(
  selectedRegion ? regionStyleError(selectedRegion) : null
);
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
  });
}

function replaceRegionsFromAnchors(anchors: readonly OcrAnchor[]) {
  if (anchors.length === 0) return;
  const previous = regions;
  const next: OcrRegionState[] = [];
  for (const [index, anchor] of anchors.entries()) {
    const prev = previous[index];
    const region = createRegion(
      { x: anchor.x, y: anchor.y, width: anchor.width, height: anchor.height },
      anchor.hitCount,
      [...previous, ...next],
    );
    if (prev) {
      region.styleMode = prev.styleMode;
      region.style = prev.style;
      region.styleName = prev.styleName;
    }
    next.push(region);
  }
  regions = next;
  selectedRegionId = next[0]?.id ?? null;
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
    progressRatio = 1;
    if (anchors.length > 0) {
      replaceRegionsFromAnchors(anchors);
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

function setRangeStartToPreview() {
  rangeStart = Math.max(0, mediaDuration > 0 ? Math.min(previewTime, mediaDuration) : previewTime);
}

function setRangeEndToPreview() {
  rangeEnd = Math.max(0, mediaDuration > 0 ? Math.min(previewTime, mediaDuration) : previewTime);
}

function resetRange() {
  rangeStart = 0;
  rangeEnd = mediaDuration;
}

/** Returns `[start, end]` for the backend, using `null` for open-ended (whole-file) bounds. */
function rangeArgs(): [number | null, number | null] {
  if (isFullRange) return [null, null];
  return [
    rangeStart > 0.05 ? rangeStart : null,
    mediaDuration > 0 && rangeEnd >= mediaDuration - 0.05 ? null : (rangeEnd > 0.05 ? rangeEnd : null),
  ];
}

function regionAnchors(): OcrAnchor[] {
  return regions.map((region) => ({
    x: region.x,
    y: region.y,
    width: region.width,
    height: region.height,
    hitCount: region.hitCount,
  }));
}

function regionStyleAssignments(): OcrRegionStyleAssignment[] {
  return regions.map((region) => region.styleMode === 'use'
    ? { type: 'use', style: region.style }
    : { type: 'new', name: region.styleName.trim() });
}

function regionStyleLabel(region: OcrRegionState): string {
  if (region.styleMode === 'use') return region.style?.name ?? '';
  return region.styleName.trim() || '…';
}

function regionPixelSummary(region: OcrRegionState): string {
  const [dw, dh] = displayResolution;
  const px = Math.round(region.x * dw);
  const py = Math.round(region.y * dh);
  const pw = Math.round(region.width * dw);
  const ph = Math.round(region.height * dh);
  return `${px}, ${py} — ${pw} × ${ph} px`;
}

function setRegionPercent(region: OcrRegionState, field: 'x' | 'y' | 'width' | 'height', percent: number) {
  if (!Number.isFinite(percent)) return;
  const rect = {
    x: region.x,
    y: region.y,
    width: region.width,
    height: region.height,
  };
  rect[field] = percent / 100;
  const clamped = clampOcrRoi(rect);
  region.x = clamped.x;
  region.y = clamped.y;
  region.width = clamped.width;
  region.height = clamped.height;
}

function selectRegion(id: number) {
  selectedRegionId = id;
}

function addRegion() {
  if (isRunning) return;
  const last = regions.at(-1);
  const base = last
    ? { ...DEFAULT_OCR_ROI, y: Math.max(0, last.y - 0.08) }
    : { ...DEFAULT_OCR_ROI };
  const region = createRegion(base, 0, regions);
  regions.push(region);
  selectedRegionId = region.id;
}

function removeRegion(id: number) {
  if (isRunning) return;
  const index = regions.findIndex((region) => region.id === id);
  if (index < 0) return;
  regions.splice(index, 1);
  if (selectedRegionId === id) {
    selectedRegionId = regions[Math.min(index, regions.length - 1)]?.id ?? null;
  }
}

function resetSelectedRegion() {
  const region = selectedRegion;
  if (!region || isRunning) return;
  const clamped = clampOcrRoi(DEFAULT_OCR_ROI);
  region.x = clamped.x;
  region.y = clamped.y;
  region.width = clamped.width;
  region.height = clamped.height;
}

function beginRegionDrag(ev: MouseEvent, regionId: number, handle: DragHandle) {
  if (isRunning || !roiStage) return;
  ev.preventDefault();
  ev.stopPropagation();
  selectedRegionId = regionId;
  const region = regions.find((item) => item.id === regionId);
  if (!region) return;

  const rect = roiStage.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return;

  const startMouseX = (ev.clientX - rect.left) / rect.width;
  const startMouseY = (ev.clientY - rect.top) / rect.height;
  const startRegion = {
    x: region.x,
    y: region.y,
    width: region.width,
    height: region.height,
  };

  const onMove = (moveEv: MouseEvent) => {
    const curX = Math.min(1, Math.max(0, (moveEv.clientX - rect.left) / rect.width));
    const curY = Math.min(1, Math.max(0, (moveEv.clientY - rect.top) / rect.height));
    const dx = curX - startMouseX;
    const dy = curY - startMouseY;

    if (handle === 'move') {
      const clamped = clampOcrRoi({
        x: Math.min(1 - startRegion.width, Math.max(0, startRegion.x + dx)),
        y: Math.min(1 - startRegion.height, Math.max(0, startRegion.y + dy)),
        width: startRegion.width,
        height: startRegion.height,
      });
      region.x = clamped.x;
      region.y = clamped.y;
      return;
    }

    const MIN_W = 0.05;
    const MIN_H = 0.04;
    let left = startRegion.x;
    let top = startRegion.y;
    let right = startRegion.x + startRegion.width;
    let bottom = startRegion.y + startRegion.height;

    if (handle.includes('w')) left = Math.min(right - MIN_W, Math.max(0, left + dx));
    if (handle.includes('e')) right = Math.max(left + MIN_W, Math.min(1, right + dx));
    if (handle.includes('n')) top = Math.min(bottom - MIN_H, Math.max(0, top + dy));
    if (handle.includes('s')) bottom = Math.max(top + MIN_H, Math.min(1, bottom + dy));

    const clamped = clampOcrRoi({
      x: left,
      y: top,
      width: right - left,
      height: bottom - top,
    });
    region.x = clamped.x;
    region.y = clamped.y;
    region.width = clamped.width;
    region.height = clamped.height;
  };

  const onUp = () => {
    document.removeEventListener('mousemove', onMove);
    document.removeEventListener('mouseup', onUp);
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
  if (mode === 'hardSub' && regions.length === 0) {
    errorMessage = $_('ocrdialog.no-regions');
    return;
  }
  if (mode === 'hardSub' && hasInvalidRegionStyle) {
    errorMessage = $_('ocrdialog.invalid-region-style');
    return;
  }
  if (!rangeValid) {
    errorMessage = $_('ocrdialog.time-range-invalid');
    return;
  }
  const [taskStart, taskEnd] = rangeArgs();
  const confidenceThreshold = Math.min(0.99, Math.max(0, confidencePercent / 100));
  const anchors = regionAnchors();
  const assignments = regionStyleAssignments();

  persistSettings();
  errorMessage = '';
  noticeMessage = '';
  progressRatio = 0;
  progressTimestamp = 0;
  recognizedCount = 0;
  progressSpeedUp = 0;
  isCancelling = false;
  isRunning = true;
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
                sampleFps: Math.min(8, Math.max(1, sampleFps)),
                highContrast,
                anchors,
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
          case 'detectedBoxes':
            latestDetection = { time: ev.data.time, boxes: ev.data.boxes };
            break;
          case 'notice':
            noticeMessage = ev.data.message;
            break;
          case 'cancelled': {
            isRunning = false;
            isCancelling = false;
            activeTaskId = null;
            stopLivePreview();
            const parsed = ocrCuesToSubtitles(ev.data.cues, confidenceThreshold, anchors, assignments);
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
            activeTaskId = null;
            stopLivePreview();

            const parsed = ocrCuesToSubtitles(ev.data.cues, confidenceThreshold, anchors, assignments);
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
        />
        <span>→</span>
        <TimestampInput
          tight
          disabled={isRunning}
          bind:timestamp={rangeEnd}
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

  <!-- Hard-Subtitle Regions Editor & Single-Frame Preview -->
  {#if mode === 'hardSub'}
    <div class="roi-section">
      <div class="roi-toolbar">
        <span class="section-title">{$_('ocrdialog.regions')}</span>
        <span class="hint-inline">{$_('ocrdialog.regions-d')}</span>
        <div class="toolbar-actions">
          <button
            type="button"
            class="compact"
            disabled={isRunning || isProbingAnchors}
            onclick={() => void runAnchorProbePreview()}
          >
            <ScanTextIcon />&nbsp;{isProbingAnchors
              ? $_('ocrdialog.probing-anchors')
              : $_('ocrdialog.probe-anchors')}
          </button>
          <button
            type="button"
            class="compact"
            disabled={isRunning}
            onclick={() => addRegion()}
          >
            <PlusIcon />&nbsp;{$_('ocrdialog.region-add')}
          </button>
          <button
            type="button"
            class="compact"
            disabled={isRunning || !selectedRegion}
            onclick={() => resetSelectedRegion()}
          >
            <RotateCcwIcon />&nbsp;{$_('ocrdialog.region-reset')}
          </button>
        </div>
      </div>

      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="roi-stage"
        class:disabled={isRunning}
        style={previewStageStyle}
        bind:this={roiStage}
        onmousedown={(ev) => {
          if (!isRunning && (ev.target === roiStage || ev.target === previewCanvas)) {
            selectedRegionId = null;
          }
        }}
      >
        <canvas bind:this={previewCanvas}></canvas>

        {#each regions as region, idx (region.id)}
          <div
            class="region-box"
            class:selected={region.id === selectedRegionId}
            style="left: {region.x * 100}%; top: {region.y * 100}%; width: {region.width * 100}%; height: {region.height * 100}%;"
            onmousedown={(ev) => beginRegionDrag(ev, region.id, 'move')}
          >
            <span class="region-tag">#{idx + 1} · {regionStyleLabel(region)}</span>
            {#if region.id === selectedRegionId}
              <span class="handle nw" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'nw')}></span>
              <span class="handle n" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'n')}></span>
              <span class="handle ne" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'ne')}></span>
              <span class="handle e" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'e')}></span>
              <span class="handle se" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'se')}></span>
              <span class="handle s" onmousedown={(ev) => beginRegionDrag(ev, region.id, 's')}></span>
              <span class="handle sw" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'sw')}></span>
              <span class="handle w" onmousedown={(ev) => beginRegionDrag(ev, region.id, 'w')}></span>
            {/if}
          </div>
        {/each}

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

      <div class="region-editor">
        <div class="region-list">
          {#each regions as region, idx (region.id)}
            <div
              class="region-item"
              class:selected={region.id === selectedRegionId}
              role="button"
              tabindex="0"
              onclick={() => selectRegion(region.id)}
              onkeydown={(ev) => {
                if (ev.key === 'Enter' || ev.key === ' ') {
                  ev.preventDefault();
                  selectRegion(region.id);
                }
              }}
            >
              <span class="region-item-index">#{idx + 1}</span>
              <span class="region-item-summary">
                {Math.round(region.x * 100)}%, {Math.round(region.y * 100)}% ·
                {Math.round(region.width * 100)}×{Math.round(region.height * 100)}%
              </span>
              <span class="region-item-style">{regionStyleLabel(region)}</span>
              <button
                type="button"
                class="icon-btn"
                disabled={isRunning}
                title={$_('ocrdialog.region-remove')}
                aria-label={$_('ocrdialog.region-remove')}
                onclick={(ev) => {
                  ev.stopPropagation();
                  removeRegion(region.id);
                }}
              >
                <Trash2Icon />
              </button>
            </div>
          {/each}
          {#if regions.length === 0}
            <div class="hint warning">{$_('ocrdialog.no-regions')}</div>
          {/if}
        </div>

        {#if selectedRegion}
          {@const region = selectedRegion}
          {@const styleError = selectedRegionStyleError}
          <div class="region-detail">
            <div class="detail-header">
              <span class="detail-title">#{selectedRegionIndex + 1}</span>
              <span class="roi-coords">{regionPixelSummary(region)}</span>
            </div>
            <div class="coord-grid">
              <label>
                X
                <input
                  type="number"
                  min="0"
                  max="100"
                  step="0.1"
                  disabled={isRunning}
                  value={(region.x * 100).toFixed(1)}
                  onchange={(ev) => setRegionPercent(region, 'x', Number(ev.currentTarget.value))}
                />%
              </label>
              <label>
                Y
                <input
                  type="number"
                  min="0"
                  max="100"
                  step="0.1"
                  disabled={isRunning}
                  value={(region.y * 100).toFixed(1)}
                  onchange={(ev) => setRegionPercent(region, 'y', Number(ev.currentTarget.value))}
                />%
              </label>
              <label>
                W
                <input
                  type="number"
                  min="5"
                  max="100"
                  step="0.1"
                  disabled={isRunning}
                  value={(region.width * 100).toFixed(1)}
                  onchange={(ev) => setRegionPercent(region, 'width', Number(ev.currentTarget.value))}
                />%
              </label>
              <label>
                H
                <input
                  type="number"
                  min="4"
                  max="100"
                  step="0.1"
                  disabled={isRunning}
                  value={(region.height * 100).toFixed(1)}
                  onchange={(ev) => setRegionPercent(region, 'height', Number(ev.currentTarget.value))}
                />%
              </label>
            </div>
            <div class="style-picker">
              <label class="style-option">
                <input
                  type="radio"
                  name="region-style-mode"
                  checked={region.styleMode === 'use'}
                  disabled={isRunning}
                  onchange={() => { region.styleMode = 'use'; }}
                />
                <span>{$_('ocrdialog.region-style-use')}</span>
                <StyleSelect
                  disabled={isRunning || region.styleMode !== 'use'}
                  bind:currentStyle={() => region.style, (style) => { region.style = style; }}
                />
              </label>
              <label class="style-option">
                <input
                  type="radio"
                  name="region-style-mode"
                  checked={region.styleMode === 'new'}
                  disabled={isRunning}
                  onchange={() => { region.styleMode = 'new'; }}
                />
                <span>{$_('ocrdialog.region-style-new')}</span>
                <input
                  type="text"
                  class={{invalid: styleError !== null}}
                  disabled={isRunning || region.styleMode !== 'new'}
                  value={region.styleName}
                  oninput={(ev) => { region.styleName = ev.currentTarget.value; }}
                />
              </label>
              {#if styleError}
                <div class="hint warning">{styleError}</div>
              {/if}
            </div>
          </div>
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
        {#if isProbingAnchors}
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
          disabled={isProbingAnchors || !rangeValid || (mode === 'vobSub' && selectedVobSubStream < 0) || (mode === 'hardSub' && (!hasVideoStream || regions.length === 0 || hasInvalidRegionStyle))}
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

  .section-title {
    font-weight: 600;
    font-size: 90%;
  }

  .toolbar-actions {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    margin-left: auto;
  }

  button.compact {
    display: inline-flex;
    align-items: center;
    padding: 2px 8px;
    font-size: 85%;
  }
}

.roi-stage {
  position: relative;
  max-height: 300px;
  margin: 0 auto;
  overflow: hidden;
  border-radius: 4px;
  background-color: #111;
  user-select: none;

  &.disabled {
    pointer-events: none;
    opacity: 0.85;
  }

  .region-box {
    position: absolute;
    box-sizing: border-box;
    border: 2px solid #38bdf8;
    background: rgba(56, 189, 248, 0.12);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.55);
    cursor: move;
    z-index: 1;

    &.selected {
      border-color: #f59e0b;
      background: rgba(245, 158, 11, 0.15);
      z-index: 2;
    }

    .region-tag {
      position: absolute;
      top: -2px;
      left: -2px;
      padding: 0 5px;
      font-size: 74%;
      font-weight: 600;
      background: #38bdf8;
      color: #082f49;
      white-space: nowrap;
      max-width: 240px;
      overflow: hidden;
      text-overflow: ellipsis;
      pointer-events: none;
    }

    &.selected .region-tag {
      background: #f59e0b;
      color: #451a03;
    }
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

  .handle {
    position: absolute;
    width: 9px;
    height: 9px;
    background: #ffffff;
    border: 1.5px solid #d97706;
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

.region-editor {
  display: flex;
  gap: 10px;
  margin-top: 8px;
  align-items: flex-start;

  .region-list {
    flex: 0 0 42%;
    display: flex;
    flex-direction: column;
    gap: 3px;
    max-height: 180px;
    overflow-y: auto;
  }

  .region-item {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 6px;
    border-radius: 3px;
    cursor: pointer;
    font-size: 86%;
    @include separator(border, 1px);

    &.selected {
      @include colors(background-color, v(uchu-blue-1), v(uchu-yin-6));
      @include colors(border-color, v(uchu-blue-5), v(uchu-blue-4));
    }

    .region-item-index {
      font-weight: 600;
    }

    .region-item-summary {
      font-family: v(monospaceFontFamily);
      font-size: 80%;
      @include muted;
      white-space: nowrap;
    }

    .region-item-style {
      margin-left: auto;
      max-width: 35%;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 80%;
      @include muted;
    }

    .icon-btn {
      display: inline-flex;
      align-items: center;
      padding: 1px 3px;
      border: none;
      background: transparent;
      box-shadow: none;
      opacity: 0.75;

      &:hover:not(:disabled) {
        opacity: 1;
        @include error-text;
      }

      :global(svg) {
        width: 14px;
        height: 14px;
      }
    }
  }

  .region-detail {
    flex: 1 1 0;
    min-width: 0;
    padding: 6px 8px;
    border-radius: 4px;
    @include separator(border, 1px);

    .detail-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      margin-bottom: 4px;
    }

    .detail-title {
      font-weight: 600;
      font-size: 90%;
    }

    .roi-coords {
      font-family: v(monospaceFontFamily);
      font-size: 82%;
      @include code;
    }

    .coord-grid {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
      margin-bottom: 6px;
      font-size: 85%;

      label {
        display: inline-flex;
        align-items: center;
        gap: 3px;
      }

      input {
        width: 62px;
        padding: 1px 4px;
        font-size: 90%;
      }
    }

    .style-picker {
      display: flex;
      flex-direction: column;
      gap: 4px;
      font-size: 86%;

      .style-option {
        display: flex;
        align-items: center;
        flex-wrap: wrap;
        gap: 5px;

        input[type="text"] {
          flex: 1 1 100px;
          min-width: 80px;
          padding: 1px 4px;
          font-size: 90%;

          &.invalid:not([disabled]) {
            @include error-background;
          }
        }
      }
    }
  }
}

@media (max-width: 760px) {
  .region-editor {
    flex-direction: column;

    .region-list {
      flex: none;
      width: 100%;
      max-height: 120px;
    }

    .region-detail {
      width: 100%;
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
