<script lang="ts">
  import { _ } from 'svelte-i18n';
  import {
    MAPI,
    type OcrDebugCropFrame,
    type OcrDebugRecognizerCrops,
  } from '../../API';
  import { Basic } from '../../Basic';
  import OcrDebugImageCanvas from './OcrDebugImageCanvas.svelte';

  interface Props {
    activeTaskId: number | null;
  }

  let { activeTaskId }: Props = $props();

  const POLL_INTERVAL_MS = 250;
  let enabled = $state(false);
  let crop = $state<OcrDebugCropFrame | null>(null);
  let recognizer = $state<OcrDebugRecognizerCrops | null>(null);
  let lastTaskId: number | null = null;

  $effect(() => {
    if (activeTaskId !== null && activeTaskId !== lastTaskId) {
      crop = null;
      recognizer = null;
    }
    lastTaskId = activeTaskId;
  });

  $effect(() => {
    if (!enabled || activeTaskId === null) return;
    const taskId = activeTaskId;
    let disposed = false;
    let inFlight = false;
    const poll = async () => {
      if (disposed || inFlight) return;
      inFlight = true;
      const [detectorResult, recognizerResult] = await Promise.allSettled([
        MAPI.ocrGrabDebugCrop(taskId),
        MAPI.ocrGrabDebugRecognizerCrops(taskId),
      ]);
      if (!disposed) {
        if (detectorResult.status === 'fulfilled') crop = detectorResult.value;
        if (recognizerResult.status === 'fulfilled') recognizer = recognizerResult.value;
      }
      inFlight = false;
    };
    void poll();
    const timer = setInterval(() => void poll(), POLL_INTERVAL_MS);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  });
</script>

<div class="debug-view">
  <div class="debug-header">
    <label class="checkbox-label">
      <input type="checkbox" bind:checked={enabled} />
      {$_('ocrdialog.debug-crop')}
    </label>
  </div>
  {#if enabled}
    <div class="debug-subsection">
      <div class="debug-label">{$_('ocrdialog.debug-detector-input')}</div>
      {#if crop}
        <div class="debug-meta">
          {Basic.formatTimestamp(crop.time)} · #{crop.anchorIndex + 1} · {crop.sourceWidth}×{crop.sourceHeight}
        </div>
        <div class="debug-canvas-wrap detector-wrap">
          <OcrDebugImageCanvas width={crop.width} height={crop.height} rgba={crop.rgba} />
        </div>
      {:else}
        <div class="hint">{$_('ocrdialog.debug-crop-waiting')}</div>
      {/if}
    </div>

    <div class="debug-subsection">
      <div class="debug-label">{$_('ocrdialog.debug-recognizer-input')}</div>
      {#if recognizer}
        <div class="debug-meta">
          {Basic.formatTimestamp(recognizer.time)} · #{recognizer.anchorIndex + 1} ·
          {recognizer.lines.length}
        </div>
        {#if recognizer.lines.length > 0}
          <div class="recognizer-lines">
            {#each recognizer.lines as line, idx}
              <div class="recognizer-line">
                <div class="line-meta">
                  #{idx + 1} · {line.text || '∅'} ·
                  OCR {line.confidence.toFixed(3)} ·
                  DBNet {line.detectionConfidence.toFixed(3)} ·
                  {line.sourceWidth}×{line.sourceHeight}
                </div>
                <div class="line-canvas">
                  <OcrDebugImageCanvas width={line.width} height={line.height} rgba={line.rgba} />
                </div>
              </div>
            {/each}
          </div>
        {:else}
          <div class="hint">{$_('ocrdialog.debug-recognizer-empty')}</div>
        {/if}
      {:else}
        <div class="hint">{$_('ocrdialog.debug-crop-waiting')}</div>
      {/if}
    </div>
  {/if}
</div>

<style lang="scss">
@use "../../../util.scss" as *;

.debug-view {
  margin-top: 0.75em;
  padding-top: 0.65em;
  @include separator(border-top);
}

.debug-header {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: 8px;
  font-size: 88%;
}

.checkbox-label {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
}

.debug-subsection {
  margin-top: 8px;
}

.debug-label {
  font-weight: 600;
  font-size: 85%;
  margin-bottom: 3px;
}

.debug-meta {
  font-family: v(monospaceFontFamily);
  font-size: 82%;
  margin-bottom: 3px;
  @include code;
}

.debug-canvas-wrap {
  overflow: hidden;
  border-radius: 4px;
  background: #111;
  border: 1px solid rgba(128, 128, 128, 0.4);
}

.detector-wrap {
  max-width: 480px;
}

.recognizer-lines {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 320px;
  overflow-y: auto;
}

.recognizer-line {
  padding: 4px 6px;
  border-radius: 3px;
  background: rgba(128, 128, 128, 0.08);
  border: 1px solid rgba(128, 128, 128, 0.25);
}

.line-meta {
  font-family: v(monospaceFontFamily);
  font-size: 80%;
  margin-bottom: 3px;
  @include code;
}

.line-canvas {
  overflow-x: auto;
  background: #111;
  border-radius: 2px;
}

.hint {
  margin-top: 4px;
  font-size: 85%;
  @include muted;
}
</style>
