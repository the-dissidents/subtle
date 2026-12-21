<script lang="ts">
  import { _ } from 'svelte-i18n';
  import StyleSelect from '../../StyleSelect.svelte';
  import { Source } from '$lib/frontend/Source.svelte';
  import { regionPixelSummary, regionStyleError } from './regions';
  import type { OcrRegionState, RegionStyleMode } from './types';
  import type { SubtitleStyle } from '$lib/core/Subtitles.svelte';

  interface Props {
    region: OcrRegionState;
    index: number;
    displayResolution: readonly [number, number];
    isRunning: boolean;
    onSetPercent: (field: 'x' | 'y' | 'width' | 'height', percent: number) => void;
    onSetStyleMode: (mode: RegionStyleMode) => void;
    onSetStyle: (style: SubtitleStyle) => void;
    onSetStyleName: (name: string) => void;
  }

  let {
    region,
    index,
    displayResolution,
    isRunning,
    onSetPercent,
    onSetStyleMode,
    onSetStyle,
    onSetStyleName,
  }: Props = $props();

  const styleError = $derived.by(() => {
    const code = regionStyleError(region, Source.subs.styles.map((style) => style.name));
    return code === null ? null : $_(`ocrdialog.region-style-name-${code}`);
  });
</script>

<div class="region-detail">
  <div class="detail-header">
    <span class="detail-title">#{index + 1}</span>
    <span class="roi-coords">{regionPixelSummary(region, displayResolution)}</span>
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
        onchange={(ev) => onSetPercent('x', Number(ev.currentTarget.value))}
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
        onchange={(ev) => onSetPercent('y', Number(ev.currentTarget.value))}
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
        onchange={(ev) => onSetPercent('width', Number(ev.currentTarget.value))}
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
        onchange={(ev) => onSetPercent('height', Number(ev.currentTarget.value))}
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
        onchange={() => onSetStyleMode('use')}
      />
      <span>{$_('ocrdialog.region-style-use')}</span>
      <StyleSelect
        disabled={isRunning || region.styleMode !== 'use'}
        bind:currentStyle={() => region.style, (style) => onSetStyle(style)}
      />
    </label>
    <label class="style-option">
      <input
        type="radio"
        name="region-style-mode"
        checked={region.styleMode === 'new'}
        disabled={isRunning}
        onchange={() => onSetStyleMode('new')}
      />
      <span>{$_('ocrdialog.region-style-new')}</span>
      <input
        type="text"
        class={{invalid: styleError !== null}}
        disabled={isRunning || region.styleMode !== 'new'}
        value={region.styleName}
        oninput={(ev) => onSetStyleName(ev.currentTarget.value)}
      />
    </label>
    {#if styleError}
      <div class="hint warning">{styleError}</div>
    {/if}
  </div>
</div>

<style lang="scss">
@use "../../../util.scss" as *;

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

  .hint {
    margin-top: 3px;
    font-size: 85%;
    @include muted;

    &.warning {
      @include warning-text;
    }
  }
}
</style>
