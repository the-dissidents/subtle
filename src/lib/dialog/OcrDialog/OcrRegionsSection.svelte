<script lang="ts">
  import { _ } from 'svelte-i18n';
  import { PlusIcon, RotateCcwIcon, ScanTextIcon } from '@lucide/svelte';
  import type { OcrPreviewFrame, OcrRect, OcrRoi } from '../../API';
  import OcrPreviewScrubber from './OcrPreviewScrubber.svelte';
  import OcrRegionDetail from './OcrRegionDetail.svelte';
  import OcrRegionStage from './OcrRegionStage.svelte';
  import type { OcrRegionState } from './types';
  import { TabPage, TabView } from '@the_dissidents/svelte-ui';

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
    <div class="toolbar-actions">
      <button type="button"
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
      <button type="button"
        class="compact"
        disabled={isRunning || !selectedRegion}
        onclick={onResetRegion}
      >
        <RotateCcwIcon />&nbsp;{$_('ocrdialog.region-reset')}
      </button>
    </div>
  </div>

  <div class='view'>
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

    {#if regions.length > 0}
      <TabView current="r{selectedRegionId}">
        {#each regions as region, idx (region.id)}
          <TabPage id="r{region.id}" header="#{idx + 1}"
            onActivate={() => onSelectRegion(region.id)}
          >
            <OcrRegionDetail
              {region}
              {displayResolution}
              {isRunning}
              {onRemoveRegion}
            />
          </TabPage>
        {/each}
      </TabView>
    {:else}
      <div class="hint warning">{$_('ocrdialog.no-regions')}</div>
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

.view {
  display: flex;
  flex-direction: row;
  gap: 8px;
}

.hint {
  margin-top: 3px;
  font-size: 85%;
  @include muted;

  &.warning {
    @include warning-text;
  }
}
</style>
