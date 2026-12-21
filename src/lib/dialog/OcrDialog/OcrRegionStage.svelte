<script lang="ts">
  import { _ } from 'svelte-i18n';
  import type { OcrPreviewFrame, OcrRect, OcrRoi } from '../../API';
  import { regionStyleLabel } from './regions';
  import type { DragHandle, OcrRegionState } from './types';

  interface Props {
    regions: readonly OcrRegionState[];
    selectedRegionId: number | null;
    displayResolution: readonly [number, number];
    frame: OcrPreviewFrame | null;
    liveDetectedBoxes: readonly OcrRect[];
    frameLoading: boolean;
    frameError: string;
    isRunning: boolean;
    onSelectRegion: (id: number | null) => void;
    onUpdateRect: (id: number, rect: OcrRoi) => void;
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
    onSelectRegion,
    onUpdateRect,
  }: Props = $props();

  let canvas: HTMLCanvasElement | undefined = $state();
  let stage: HTMLDivElement | undefined = $state();

  const stageStyle = $derived.by(() => {
    const [dw, dh] = displayResolution;
    const safeW = dw > 0 ? dw : 16;
    const safeH = dh > 0 ? dh : 9;
    const maxWidth = (300 * safeW) / safeH;
    return `width: min(100%, ${maxWidth.toFixed(2)}px); aspect-ratio: ${safeW} / ${safeH};`;
  });

  $effect(() => {
    const current = frame;
    if (!canvas || !current) return;
    canvas.width = current.width;
    canvas.height = current.height;
    const ctx = canvas.getContext('2d');
    if (ctx) {
      ctx.putImageData(new ImageData(current.rgba, current.width, current.height), 0, 0);
    }
  });

  function beginRegionDrag(ev: MouseEvent, regionId: number, handle: DragHandle) {
    if (isRunning || !stage) return;
    ev.preventDefault();
    ev.stopPropagation();
    onSelectRegion(regionId);
    const region = regions.find((item) => item.id === regionId);
    if (!region) return;

    const rect = stage.getBoundingClientRect();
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
        onUpdateRect(regionId, {
          x: Math.min(1 - startRegion.width, Math.max(0, startRegion.x + dx)),
          y: Math.min(1 - startRegion.height, Math.max(0, startRegion.y + dy)),
          width: startRegion.width,
          height: startRegion.height,
        });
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

      onUpdateRect(regionId, {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
      });
    };

    const onUp = () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
    };

    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
  }
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="roi-stage"
  class:disabled={isRunning}
  style={stageStyle}
  bind:this={stage}
  onmousedown={(ev) => {
    if (!isRunning && (ev.target === stage || ev.target === canvas)) {
      onSelectRegion(null);
    }
  }}
>
  <canvas bind:this={canvas}></canvas>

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

<style lang="scss">
@use "../../../util.scss" as *;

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
</style>
