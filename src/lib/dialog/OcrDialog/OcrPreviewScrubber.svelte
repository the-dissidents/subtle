<script lang="ts">
  import { _ } from 'svelte-i18n';
  import TimestampInput from '../../TimestampInput.svelte';

  interface Props {
    previewTime: number;
    mediaDuration: number;
    isRunning: boolean;
    onScrub: (time: number) => void;
    onStep: (delta: number) => void;
    onJumpPlayhead: () => void;
  }

  let {
    previewTime,
    mediaDuration,
    isRunning,
    onScrub,
    onStep,
    onJumpPlayhead,
  }: Props = $props();
</script>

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
    oninput={(ev) => onScrub(Number(ev.currentTarget.value))}
  />
  <TimestampInput
    tight
    disabled={isRunning}
    timestamp={previewTime}
    oninput={onScrub}
    onchange={onScrub}
  />
  <div class="step-buttons">
    <button type="button" disabled={isRunning} onclick={() => onStep(-5)}>-5s</button>
    <button type="button" disabled={isRunning} onclick={() => onStep(-1)}>-1s</button>
    <button type="button" disabled={isRunning} onclick={() => onStep(1)}>+1s</button>
    <button type="button" disabled={isRunning} onclick={() => onStep(5)}>+5s</button>
    <button type="button" disabled={isRunning} onclick={onJumpPlayhead}>
      {$_('ocrdialog.use-playhead')}
    </button>
  </div>
</div>

<style lang="scss">
@use "../../../util.scss" as *;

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
</style>
