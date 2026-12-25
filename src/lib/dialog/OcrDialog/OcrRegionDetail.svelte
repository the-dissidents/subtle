<script lang="ts">
  import { _ } from 'svelte-i18n';
  import StyleSelect from '../../StyleSelect.svelte';
  import { Source } from '$lib/frontend/Source.svelte';
  import { regionPixelSummary, regionStyleError } from './regions';
  import type { OcrRegionState } from './types';
  import { TrashIcon } from '@lucide/svelte';
  import { NumberInput } from '@the_dissidents/svelte-ui';

  interface Props {
    region: OcrRegionState;
    displayResolution: readonly [number, number];
    isRunning: boolean;
    onRemoveRegion: (id: number) => void;
  }

  let {
    region,
    displayResolution,
    isRunning,
    onRemoveRegion,
  }: Props = $props();

  const styleError = $derived.by(() => {
    const code = regionStyleError(region, Source.subs.styles.map((style) => style.name));
    return code === null ? null : $_(`ocrdialog.region-style-name-${code}`);
  });
</script>

<fieldset class="region-detail" disabled={isRunning}>
  <span class="roi-coords">
    {regionPixelSummary(region, displayResolution)}
  </span>

  <div class='vlayout'>
    <div class='hlayout'>
      <label class='flexgrow'>
        X
        <NumberInput min="0" max="100" step="0.1"
          bind:value={() => region.x * 100, (v) => region.x = v / 100} />
        %
      </label>
      <label class='flexgrow'>
        Y
        <NumberInput min="0" max="100" step="0.1"
          bind:value={() => region.y * 100, (v) => region.y = v / 100} />
        %
      </label>
    </div>
    <div class='hlayout'>
      <label class='flexgrow'>
        W
        <NumberInput min="4" max="100" step="0.1"
          bind:value={() => region.width * 100, (v) => region.width = v / 100} />
        %
      </label>
      <label class='flexgrow'>
        H
        <NumberInput min="4" max="100" step="0.1"
          bind:value={() => region.height * 100, (v) => region.height = v / 100} />
        %
      </label>
    </div>
  </div>

  <div class="style-picker">
    <label class="style-option">
      <input type="radio"
        bind:group={region.styleMode}
        value="use"
      />
      <span>{$_('ocrdialog.region-style-use')}</span>
      <StyleSelect
        disabled={region.styleMode !== 'use'}
        bind:currentStyle={region.style}
      />
    </label>
    <label class="style-option">
      <input type="radio"
        bind:group={region.styleMode}
        value="new"
      />
      <span>{$_('ocrdialog.region-style-new')}</span>
      <input type="text"
        class={{invalid: styleError !== null}}
        disabled={region.styleMode !== 'new'}
        value={region.styleName}
        oninput={(ev) => {
          if (!styleError)
            region.styleName = ev.currentTarget.value
        }}
      />
    </label>
    {#if styleError}
      <div class="hint warning">{styleError}</div>
    {/if}
  </div>

  <button type="button"
    onclick={(ev) => {
      ev.stopPropagation();
      onRemoveRegion(region.id);
    }}
  >
    <TrashIcon />
    {$_('ocrdialog.region-remove')}
  </button>
</fieldset>

<style lang="scss">
@use "../../../util.scss" as *;

.region-detail {
  display: flex;
  flex-direction: column;
  margin: 5px;
  gap: 5px;
}

.roi-coords {
  font-family: v(monospaceFontFamily);
  align-self: start;
  @include code;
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

button {
  display: flex;
  gap: 3px;
  align-self: start;
}
</style>
