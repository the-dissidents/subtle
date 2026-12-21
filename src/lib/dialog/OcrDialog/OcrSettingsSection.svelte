<script lang="ts">
  import { _ } from 'svelte-i18n';
  import { ConfigRow, ConfigTable, NumberInput } from '@the_dissidents/svelte-ui';
  import TimestampInput from '../../TimestampInput.svelte';
  import type { OcrLanguageInfo } from '../../API';
  import type { StreamDescription } from '$lib/bindings/StreamDescription';
  import type { OcrDialogMode } from './types';

  interface Props {
    mode: OcrDialogMode;
    hasVideoStream: boolean;
    vobSubStreams: readonly StreamDescription[];
    selectedVobSubStream: number;
    isRunning: boolean;
    languages: readonly OcrLanguageInfo[];
    language: string;
    similarityPercent: number;
    confidencePercent: number;
    highContrast: boolean;
    sampleFps: number;
    rangeStart: number;
    rangeEnd: number;
    rangeValid: boolean;
    isFullRange: boolean;
    onPersist: () => void;
    onRangeStartFromPreview: () => void;
    onRangeEndFromPreview: () => void;
    onResetRange: () => void;
    onClearError: () => void;
  }

  let {
    mode = $bindable(),
    hasVideoStream,
    vobSubStreams,
    selectedVobSubStream = $bindable(),
    isRunning,
    languages,
    language = $bindable(),
    similarityPercent = $bindable(),
    confidencePercent = $bindable(),
    highContrast = $bindable(),
    sampleFps = $bindable(),
    rangeStart = $bindable(),
    rangeEnd = $bindable(),
    rangeValid,
    isFullRange,
    onPersist,
    onRangeStartFromPreview,
    onRangeEndFromPreview,
    onResetRange,
    onClearError,
  }: Props = $props();

  const selectedLangInfo = $derived(languages.find((item) => item.tag === language));

  function localizedLangLabel(item: OcrLanguageInfo): string {
    const statusTag = item.installed
      ? ''
      : ` [${$_('ocrdialog.lang-fallback-badge')}]`;
    if (item.tag === 'auto') return $_('ocrdialog.lang-auto');
    if (item.tag === 'multi') return $_('ocrdialog.lang-multi');
    return `${item.displayName}${statusTag}`;
  }
</script>

<!-- Mode Switcher -->
<div class="mode-bar">
  <button
    type="button"
    class:selected={mode === 'hardSub'}
    disabled={isRunning || !hasVideoStream}
    onclick={() => {
      mode = 'hardSub';
      onClearError();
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
      onClearError();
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
        {#each vobSubStreams as stream}
          <option value={stream.index}>
            [{stream.index}] {stream.codecId ?? 'bitmap'} ({stream.languageCode})
          </option>
        {/each}
      </select>
      <div class="hint">{$_('ocrdialog.vobsub-hint')}</div>
    </ConfigRow>
  {/if}

  <ConfigRow name={$_('ocrdialog.language')}>
    <select bind:value={language} disabled={isRunning} onchange={onPersist}>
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
        onchange={onPersist}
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
        onchange={onPersist}
      />
      <span>%</span>
      <span class="hint-inline">{$_('ocrdialog.confidence-threshold-d')}</span>
    </div>
  </ConfigRow>

  <ConfigRow name={$_('ocrdialog.time-range')}>
    <div class="inline-controls">
      <TimestampInput tight disabled={isRunning} bind:timestamp={rangeStart} />
      <span>→</span>
      <TimestampInput tight disabled={isRunning} bind:timestamp={rangeEnd} />
      {#if mode === 'hardSub'}
        <button type="button" class="range-btn" disabled={isRunning} onclick={onRangeStartFromPreview}>
          {$_('ocrdialog.range-set-start')}
        </button>
        <button type="button" class="range-btn" disabled={isRunning} onclick={onRangeEndFromPreview}>
          {$_('ocrdialog.range-set-end')}
        </button>
      {/if}
      <button type="button" class="range-btn" disabled={isRunning || isFullRange} onclick={onResetRange}>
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
          onchange={onPersist}
        />
        <span>FPS</span>
        <label class="checkbox-label">
          <input type="checkbox" disabled={isRunning} bind:checked={highContrast} onchange={onPersist} />
          {$_('ocrdialog.high-contrast')}
        </label>
      </div>
      <div class="hint">{$_('ocrdialog.sampling-d')}</div>
    </ConfigRow>
  {/if}
</ConfigTable>

<style lang="scss">
@use "../../../util.scss" as *;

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
</style>
