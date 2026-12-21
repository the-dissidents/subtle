<script lang="ts">
  import { _ } from 'svelte-i18n';
  import { PlusIcon, RotateCcwIcon, ScanTextIcon, Trash2Icon } from '@lucide/svelte';
  import type { OcrPreviewFrame, OcrRect, OcrRoi } from '../../API';
  import type { SubtitleStyle } from '$lib/core/Subtitles.svelte';
  import OcrPreviewScrubber from './OcrPreviewScrubber.svelte';
  import OcrRegionDetail from './OcrRegionDetail.svelte';
  import OcrRegionStage from './OcrRegionStage.svelte';
  import { regionStyleLabel } from './regions';
  import type { OcrRegionState, RegionStyleMode } from './types';

  interface Props {
    regions: readonly OcrRegionState[];
    selectedRegionId: number | null;
    displayResolution: readonly [number, number];
    frame: OcrPreviewFrame | null;
    liveDetectedBoxes: readonly OcrRect[];
    frameLoading: boolean;
    frameError: string;
    isRunning: boolean;
    isProbingAnchors: boolean;
    previewTime: number;
    mediaDuration: number;
    onProbe: () => void;
    onAddRegion: () => void;
    onRemoveRegion: (id: number) => void;
    onResetRegion: () => void;
    onSelectRegion: (id: number | null) => void;
    onUpdateRect: (id: number, rect: OcrRoi) => void;
    onSetPercent: (field: 'x' | 'y' | 'width' | 'height', percent: number) => void;
    onSetStyleMode: (mode: RegionStyleMode) => void;
    onSetStyle: (style: SubtitleStyle) => void;
    onSetStyleName: (name: string) => void;
    onScrub: (time: number) => void;
    onStep: (delta: number) => void;
    onJumpPlayhead: () => void;
  }

  let {
    regions,
    selectedRegionId,
    displayResolution,
    frame,
    liveDetectedBoxes,
    frameLoading,
    frameError,
    isRunning,
    isProbingAnchors,
    previewTime,
    mediaDuration,
    onProbe,
    onAddRegion,
    onRemoveRegion,
    onResetRegion,
    onSelectRegion,
    onUpdateRect,
    onSetPercent,
    onSetStyleMode,
    onSetStyle,
    onSetStyleName,
    onScrub,
    onStep,
    onJumpPlayhead,
  }: Props = $props();

  const selectedRegionIndex = $derived(
    regions.findIndex((region) => region.id === selectedRegionId),
  );
  const selectedRegion = $derived(selectedRegionIndex >= 0 ? regions[selectedRegionIndex] : null);
</script>

<!-- Hard-Subtitle Regions Editor & Single-Frame Preview -->
<div class="roi-section">
  <div class="roi-toolbar">
    <span class="section-title">{$_('ocrdialog.regions')}</span>
    <span class="hint-inline">{$_('ocrdialog.regions-d')}</span>
    <div class="toolbar-actions">
      <button
        type="button"
        class="compact"
        disabled={isRunning || isProbingAnchors}
        onclick={onProbe}
      >
        <ScanTextIcon />&nbsp;{isProbingAnchors
          ? $_('ocrdialog.probing-anchors')
          : $_('ocrdialog.probe-anchors')}
      </button>
      <button type="button" class="compact" disabled={isRunning} onclick={onAddRegion}>
        <PlusIcon />&nbsp;{$_('ocrdialog.region-add')}
      </button>
      <button
        type="button"
        class="compact"
        disabled={isRunning || !selectedRegion}
        onclick={onResetRegion}
      >
        <RotateCcwIcon />&nbsp;{$_('ocrdialog.region-reset')}
      </button>
    </div>
  </div>

  <OcrRegionStage
    {regions}
    {selectedRegionId}
    {displayResolution}
    {frame}
    {liveDetectedBoxes}
    {frameLoading}
    {frameError}
    {isRunning}
    {onSelectRegion}
    {onUpdateRect}
  />

  <div class="region-editor">
    <div class="region-list">
      {#each regions as region, idx (region.id)}
        <div
          class="region-item"
          class:selected={region.id === selectedRegionId}
          role="button"
          tabindex="0"
          onclick={() => onSelectRegion(region.id)}
          onkeydown={(ev) => {
            if (ev.key === 'Enter' || ev.key === ' ') {
              ev.preventDefault();
              onSelectRegion(region.id);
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
              onRemoveRegion(region.id);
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
      <OcrRegionDetail
        region={selectedRegion}
        index={selectedRegionIndex}
        {displayResolution}
        {isRunning}
        {onSetPercent}
        {onSetStyleMode}
        {onSetStyle}
        {onSetStyleName}
      />
    {/if}
  </div>

  <OcrPreviewScrubber
    {previewTime}
    {mediaDuration}
    {isRunning}
    {onScrub}
    {onStep}
    {onJumpPlayhead}
  />
</div>

<style lang="scss">
@use "../../../util.scss" as *;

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

  .hint-inline {
    font-size: 85%;
    @include muted;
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

.hint {
  margin-top: 3px;
  font-size: 85%;
  @include muted;

  &.warning {
    @include warning-text;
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
}

@media (max-width: 760px) {
  .region-editor {
    flex-direction: column;

    .region-list {
      flex: none;
      width: 100%;
      max-height: 120px;
    }

    :global(.region-detail) {
      width: 100%;
    }
  }
}
</style>
