<script lang="ts">
  import { _ } from 'svelte-i18n';
  import { Basic } from '../../Basic';

  interface Props {
    progressRatio: number;
    progressTimestamp: number;
    recognizedCount: number;
    progressSpeedUp: number;
    isProbingAnchors: boolean;
    noticeMessage: string;
    errorMessage: string;
    isRunning: boolean;
    isPaused: boolean;
    isCancelling: boolean;
    startDisabled: boolean;
    onStart: () => void;
    onCancel: () => void;
    onTogglePause: () => void;
  }

  let {
    progressRatio,
    progressTimestamp,
    recognizedCount,
    progressSpeedUp,
    isProbingAnchors,
    noticeMessage,
    errorMessage,
    isRunning,
    isPaused,
    isCancelling,
    startDisabled,
    onStart,
    onCancel,
    onTogglePause,
  }: Props = $props();
</script>

<div class="progress-panel">
  <div class="progress-stats">
    <span>
      {$_('ocrdialog.progress')}：<strong>{(progressRatio * 100).toFixed(1)}%</strong>
    </span>
    <span>
      {$_('ocrdialog.current-timestamp')}：<code>{Basic.formatTimestamp(progressTimestamp)}</code>
    </span>
    {#if isProbingAnchors}
      <span>
        {$_('ocrdialog.probed-frames')}：<strong>{recognizedCount}</strong>
      </span>
    {/if}
    {#if progressSpeedUp > 0.05}
      <span>
        {$_('ocrdialog.speedup')}：<strong>{progressSpeedUp.toFixed(1)}x</strong>
      </span>
    {/if}
    {#if isPaused}
      <span class="paused-label">{$_('ocrdialog.paused')}</span>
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
        disabled={startDisabled}
        onclick={onStart}
      >
        {$_('ocrdialog.start')}
      </button>
    {:else}
      <div class="action-buttons">
        <button
          type="button"
          class="wide pause-btn"
          disabled={isCancelling}
          onclick={onTogglePause}
        >
          {isPaused ? $_('ocrdialog.resume-task') : $_('ocrdialog.pause-task')}
        </button>
        <button
          type="button"
          class="wide cancel-btn"
          disabled={isCancelling}
          onclick={onCancel}
        >
          {isCancelling ? $_('ocrdialog.cancelling') : $_('ocrdialog.cancel-task')}
        </button>
      </div>
    {/if}
  </div>
</div>

<style lang="scss">
@use "../../../util.scss" as *;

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

.paused-label {
  font-weight: 600;
  @include warning-text;
}

.action-row {
  margin-top: 8px;

  .action-buttons {
    display: flex;
    gap: 6px;
  }

  .action-btn {
    padding: 6px 12px;
    font-weight: 600;
  }

  .pause-btn {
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
