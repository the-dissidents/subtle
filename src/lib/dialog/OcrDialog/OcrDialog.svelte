<script lang="ts">
import { onMount } from 'svelte';
import { _ } from 'svelte-i18n';
import * as z from 'zod/v4-mini';
import { CircleXIcon } from '@lucide/svelte';

import DialogBase from '../../DialogBase.svelte';
import {
  MAPI,
  type OcrAnchor,
  type OcrLanguageInfo,
  type OcrRoi,
} from '../../API';
import { Memorized } from '$lib/config/MemorizedValue.svelte';
import { Playback } from '$lib/frontend/Playback';
import { Source } from '$lib/frontend/Source.svelte';
import type { SubtitleStyle, Subtitles } from '$lib/core/Subtitles.svelte';
import {
  clampOcrRoi,
  DEFAULT_OCR_ROI,
  getBitmapSubtitleStreams,
} from '$lib/core/OcrUtils';
import OcrProgressPanel from './OcrProgressPanel.svelte';
import OcrRegionsSection from './OcrRegionsSection.svelte';
import OcrSettingsSection from './OcrSettingsSection.svelte';
import { OcrTaskRunner } from './ocrTask.svelte';
import { OcrPreviewState } from './preview.svelte';
import {
  createRegion,
  regionAnchors,
  regionStyleAssignments,
  regionStyleError,
  replaceRegionsFromAnchors,
  setRegionPercent,
  updateRegionRect,
} from './regions';
import {
  FALLBACK_LANGUAGES,
  type OcrDialogMode,
  type OcrRegionState,
  type RegionStyleMode,
} from './types';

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

let { args, close }: Props = $props();

let inner: DialogBase;

const preview = new OcrPreviewState();
const videoPath = preview.videoPath;
const mediaDuration = preview.mediaDuration;
const hasVideoStream = preview.hasVideo;
const vobSubStreams = Playback.player ? getBitmapSubtitleStreams(Playback.player.streams) : [];
const task = new OcrTaskRunner({
  onStart: () => preview.startLivePreview(),
  onStop: () => preview.stopLivePreview(),
  onCompleted: () => inner.close('done'),
  onDetection: (time, boxes) => preview.setDetection(time, boxes),
});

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
let regions = $state<OcrRegionState[]>([
  createRegion(clampOcrRoi(DEFAULT_OCR_ROI), 0, [], Source.subs.styles),
]);
// svelte-ignore state_referenced_locally
let selectedRegionId = $state<number | null>(regions[0]?.id ?? null);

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

const selectedRegion = $derived(regions.find((region) => region.id === selectedRegionId) ?? null);
const styleNames = $derived(Source.subs.styles.map((style) => style.name));
const hasInvalidRegionStyle = $derived(
  regions.some((region) => regionStyleError(region, styleNames) !== null)
);
const startDisabled = $derived(
  isProbingAnchors
  || !rangeValid
  || (mode === 'vobSub' && selectedVobSubStream < 0)
  || (mode === 'hardSub' && (!hasVideoStream || regions.length === 0 || hasInvalidRegionStyle))
);

function persistSettings() {
  savedSettings.set({
    language,
    sampleFps: Math.min(8, Math.max(1, sampleFps)),
    similarityPercent: Math.min(98, Math.max(75, similarityPercent)),
    confidencePercent: Math.min(99, Math.max(0, confidencePercent)),
    highContrast,
  });
}

function clearError() {
  task.errorMessage = '';
}

function applyAnchors(anchors: readonly OcrAnchor[]) {
  if (anchors.length === 0) return;
  regions = replaceRegionsFromAnchors(regions, anchors, Source.subs.styles);
  selectedRegionId = regions[0]?.id ?? null;
}

async function runAnchorProbePreview() {
  if (task.isRunning || isProbingAnchors || !videoPath || !hasVideoStream) return;
  if (!rangeValid) {
    task.errorMessage = $_('ocrdialog.time-range-invalid');
    return;
  }
  isProbingAnchors = true;
  task.errorMessage = '';
  task.noticeMessage = '';
  task.resetProgress();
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
          task.progressRatio = ev.data.progress;
          task.progressTimestamp = ev.data.currentTime;
          task.recognizedCount = ev.data.recognizedCount;
          task.progressSpeedUp = ev.data.speedUp;
        } else if (ev.event === 'notice') {
          task.noticeMessage = ev.data.message;
        }
      }
    );
    task.progressRatio = 1;
    if (anchors.length > 0) {
      applyAnchors(anchors);
      task.noticeMessage = $_('ocrdialog.anchors-locked', { values: { n: anchors.length } });
    } else {
      task.noticeMessage = $_('ocrdialog.empty-result');
    }
  } catch (e) {
    task.errorMessage = String(e);
  } finally {
    isProbingAnchors = false;
  }
}

function setRangeStartToPreview() {
  rangeStart = Math.max(0, mediaDuration > 0 ? Math.min(preview.time, mediaDuration) : preview.time);
}

function setRangeEndToPreview() {
  rangeEnd = Math.max(0, mediaDuration > 0 ? Math.min(preview.time, mediaDuration) : preview.time);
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

function selectRegion(id: number | null) {
  selectedRegionId = id;
}

function addRegion() {
  if (task.isRunning) return;
  const last = regions.at(-1);
  const base = last
    ? { ...DEFAULT_OCR_ROI, y: Math.max(0, last.y - 0.08) }
    : { ...DEFAULT_OCR_ROI };
  const region = createRegion(base, 0, regions, Source.subs.styles);
  regions.push(region);
  selectedRegionId = region.id;
}

function removeRegion(id: number) {
  if (task.isRunning) return;
  const index = regions.findIndex((region) => region.id === id);
  if (index < 0) return;
  regions.splice(index, 1);
  if (selectedRegionId === id) {
    selectedRegionId = regions[Math.min(index, regions.length - 1)]?.id ?? null;
  }
}

function resetSelectedRegion() {
  if (!selectedRegion || task.isRunning) return;
  updateRegionRect(selectedRegion, DEFAULT_OCR_ROI);
}

function updateRegionRectById(id: number, rect: OcrRoi) {
  const region = regions.find((item) => item.id === id);
  if (region) updateRegionRect(region, rect);
}

function setSelectedPercent(field: 'x' | 'y' | 'width' | 'height', percent: number) {
  if (selectedRegion) setRegionPercent(selectedRegion, field, percent);
}

function setSelectedStyleMode(styleMode: RegionStyleMode) {
  if (selectedRegion) selectedRegion.styleMode = styleMode;
}

function setSelectedStyle(style: SubtitleStyle) {
  if (selectedRegion) selectedRegion.style = style;
}

function setSelectedStyleName(name: string) {
  if (selectedRegion) selectedRegion.styleName = name;
}

async function startOcr() {
  if (task.isRunning || !videoPath) return;
  if (mode === 'vobSub' && selectedVobSubStream < 0) {
    task.errorMessage = $_('ocrdialog.no-vobsub-track');
    return;
  }
  if (mode === 'hardSub' && !hasVideoStream) {
    task.errorMessage = $_('ocrdialog.no-video-track');
    return;
  }
  if (mode === 'hardSub' && regions.length === 0) {
    task.errorMessage = $_('ocrdialog.no-regions');
    return;
  }
  if (mode === 'hardSub' && hasInvalidRegionStyle) {
    task.errorMessage = $_('ocrdialog.invalid-region-style');
    return;
  }
  if (!rangeValid) {
    task.errorMessage = $_('ocrdialog.time-range-invalid');
    return;
  }
  const [taskStart, taskEnd] = rangeArgs();
  const confidenceThreshold = Math.min(0.99, Math.max(0, confidencePercent / 100));
  const anchors = mode === 'hardSub' ? regionAnchors(regions) : [];
  const assignments = mode === 'hardSub' ? regionStyleAssignments(regions) : undefined;

  persistSettings();
  await task.start({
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
    anchors,
    assignments,
  });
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
    void preview.request(preview.time);
  }

  await inner.showModal!();
  await task.shutdown();
  preview.stopLivePreview();
  close(task.completedSubs);
});
</script>

<DialogBase
  bind:this={inner}
  maxWidth="54em"
  buttons={[
    {
      name: 'close',
      localizedName: () => $_('comparedialog.close'),
      disabled: () => task.isCancelling,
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
        disabled={task.isCancelling}
        onclick={() => inner.close('close')}
      >
        <CircleXIcon />
      </button>
    </div>
  {/snippet}

  <OcrSettingsSection
    bind:mode
    {hasVideoStream}
    {vobSubStreams}
    bind:selectedVobSubStream
    isRunning={task.isRunning}
    {languages}
    bind:language
    bind:similarityPercent
    bind:confidencePercent
    bind:highContrast
    bind:sampleFps
    bind:rangeStart
    bind:rangeEnd
    {rangeValid}
    {isFullRange}
    onPersist={persistSettings}
    onRangeStartFromPreview={setRangeStartToPreview}
    onRangeEndFromPreview={setRangeEndToPreview}
    onResetRange={resetRange}
    onClearError={clearError}
  />

  {#if mode === 'hardSub'}
    <OcrRegionsSection
      {regions}
      {selectedRegionId}
      displayResolution={preview.displayResolution}
      frame={preview.frame}
      liveDetectedBoxes={preview.liveDetectedBoxes}
      frameLoading={preview.frameLoading}
      frameError={preview.frameError}
      isRunning={task.isRunning}
      {isProbingAnchors}
      previewTime={preview.time}
      {mediaDuration}
      onProbe={() => void runAnchorProbePreview()}
      onAddRegion={addRegion}
      onRemoveRegion={removeRegion}
      onResetRegion={resetSelectedRegion}
      onSelectRegion={selectRegion}
      onUpdateRect={updateRegionRectById}
      onSetPercent={setSelectedPercent}
      onSetStyleMode={setSelectedStyleMode}
      onSetStyle={setSelectedStyle}
      onSetStyleName={setSelectedStyleName}
      onScrub={(time) => void preview.request(time)}
      onStep={(delta) => preview.step(delta)}
      onJumpPlayhead={() => preview.jumpToPlayhead()}
    />
  {/if}

  <OcrProgressPanel
    progressRatio={task.progressRatio}
    progressTimestamp={task.progressTimestamp}
    recognizedCount={task.recognizedCount}
    progressSpeedUp={task.progressSpeedUp}
    {isProbingAnchors}
    noticeMessage={task.noticeMessage}
    errorMessage={task.errorMessage}
    isRunning={task.isRunning}
    isCancelling={task.isCancelling}
    {startDisabled}
    onStart={() => void startOcr()}
    onCancel={() => void task.cancel()}
  />
</DialogBase>

<style lang="scss">
@use "../../../util.scss" as *;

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
</style>
