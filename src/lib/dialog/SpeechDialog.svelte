<script lang="ts">
import { onMount, untrack } from 'svelte';
import { _ } from 'svelte-i18n';
import { Channel, invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import DialogBase from '../DialogBase.svelte';
import TimestampInput from '../TimestampInput.svelte';
import { Playback } from '../frontend/Playback';
import { parseOcrSrtToSubtitles } from '../core/OcrUtils';
import type { Subtitles } from '../core/Subtitles.svelte';

interface Props {
  args: [initialTrack: number | undefined];
  close: (result: Subtitles | null) => void;
}

interface Plan { bytes: number; auth: boolean; available: boolean; device: string | null }
interface Progress { stage: string; done?: number; total?: number }

let { args, close }: Props = $props();
let dialog: DialogBase;
const player = Playback.player!;
const tracks = player.streams.filter(s => s.type === 'audio');
const first = player.startTime;
const last = player.endTime;
const area = Playback.playArea.value;
const offset = Playback.offset;
let start = $state(first);
let end = $state(last);
// Containers commonly use ISO 639-2 codes. Keep the language editable for untagged tracks.
const languages: Record<string, string> = {
  fr: 'fr', fra: 'fr', fre: 'fr', en: 'en', eng: 'en',
  zh: 'zh', chi: 'zh', zho: 'zh', ja: 'ja', jpn: 'ja',
};
const initial = untrack(() => tracks.find(t => t.index === args[0]) ?? tracks[0]);
let track = $state(initial?.index);
let language = $state(languages[initial?.languageCode] ?? 'en');
let token = $state('');
let device = $state('cuda32');
let initialized = false;
const gpu = $derived(device !== 'cpu');
let plan = $state<Plan>();
let busy = $state(false);
let cancelled = $state(false);
let status = $state('');
let progress = $state<number>();
let seconds = $state(0);
let result = $state.raw<Subtitles | null>(null);
let review = $state(false);
let closed = false;
const valid = $derived(start >= first && end > start && end <= last);

async function refresh() {
  const requested = language;
  const useGpu = gpu;
  plan = undefined;
  try {
    const info = await invoke<Plan>('speech_plan', { language, gpu });
    if (requested !== language || useGpu !== gpu) return;
    // Only default to FP16 on hardware verified against the CPU transcript.
    if (!initialized && info.device?.includes('RTX 4050 Laptop')) device = 'cuda16';
    initialized = true;
    plan = info;
  } catch (error) {
    status = $_('speech.' + String(error));
  }
}

function size(bytes: number) {
  return bytes >= 1e9 ? (bytes / 1e9).toFixed(2) + ' GB' : Math.ceil(bytes / 1e6) + ' MB';
}

async function cancel() {
  cancelled = true;
  await invoke('speech_cancel');
}

async function run() {
  if (!plan || busy || !valid) return;
  busy = true;
  review = false;
  cancelled = false;
  status = $_('speech.prepare');
  seconds = 0;
  const timer = setInterval(() => seconds++, 1000);
  const channel = new Channel<Progress>(event => {
    if (closed || cancelled) return;
    if (event.stage === 'review') review = true;
    status = $_('speech.' + event.stage);
    progress = event.total ? (event.done ?? 0) / event.total : undefined;
  });
  try {
    const srt = await invoke<string>('speech_run', {
      job: {
        media: player.source, language, track, start, end, offset,
        gpu: gpu && plan.available, half: device === 'cuda16', token: token.trim(),
      },
      channel,
    });
    if (closed || cancelled) return;
    result = parseOcrSrtToSubtitles(srt);
    if (result && review) status = $_('speech.review');
    else if (result) dialog.close('done');
    else status = $_('ocrdialog.empty-result');
  } catch (error) {
    const code = String(error);
    status = ['network', 'auth', 'unauthorized', 'forbidden', 'rateLimit', 'cudaError',
      'checksum', 'space', 'busy', 'installError'].includes(code)
      ? $_('speech.' + code) : $_('speech.failed', { values: { stage: status } });
  } finally {
    clearInterval(timer);
    token = '';
    busy = false;
    progress = undefined;
    if (cancelled) status = $_('ocrdialog.cancelled');
    if (!closed && !result) await refresh();
  }
}

onMount(async () => {
  void refresh();
  const action = await dialog.showModal!();
  closed = true;
  if (busy) await cancel();
  close(action === 'done' ? result : null);
});
</script>

<DialogBase bind:this={dialog} maxWidth="38em"
  buttons={[{ name: 'close', localizedName: () => $_('comparedialog.close') }]}>
  {#snippet header()}<h3>{$_('speech.title')}</h3>{/snippet}
  {#if !tracks.length}
    <p>{$_('speech.noAudio')}</p>
  {:else}
    <div class="settings">
      <label>{$_('menu.select-audio-stream')}
        <select disabled={busy} bind:value={track}>
          {#each tracks as stream (stream.index)}
            <option value={stream.index}>[{stream.index}] {stream.codecId ?? ''} {stream.languageCode}</option>
          {/each}
        </select>
      </label>
      <label>{$_('speech.language')}
        <select disabled={busy} bind:value={language} onchange={() => queueMicrotask(() => void refresh())}>
          <option value="en">English</option><option value="fr">Français</option>
          <option value="zh">中文</option><option value="ja">日本語</option>
        </select>
      </label>
      <div class="row">
        {$_('ocrdialog.time-range')}
        <TimestampInput tight disabled={busy} bind:timestamp={start} />
        →
        <TimestampInput tight disabled={busy} bind:timestamp={end} />
      </div>
      <div class="row">
        <button disabled={busy} onclick={() => { start = first; end = last; }}>{$_('ocrdialog.range-reset')}</button>
        <button disabled={busy || (area.start === undefined && area.end === undefined)}
          onclick={() => {
            start = area.start === undefined ? first : Playback.toMediaTime(area.start);
            end = area.end === undefined ? last : Playback.toMediaTime(area.end);
          }}>{$_('speech.area')}</button>
        <button disabled={busy} onclick={() => start = Playback.toMediaTime(Playback.position)}>{$_('ocrdialog.range-set-start')}</button>
        <button disabled={busy} onclick={() => end = Playback.toMediaTime(Playback.position)}>{$_('ocrdialog.range-set-end')}</button>
      </div>
      {#if !valid}<span>{$_('ocrdialog.time-range-invalid')}</span>{/if}
      <div class="row">
        WhisperX · large-v3
        {#if plan?.available}
          <select aria-label="Device" title={plan.device ?? ''} disabled={busy} bind:value={device}
            onchange={() => queueMicrotask(() => void refresh())}>
            <option value="cuda16">NVIDIA CUDA · FP16</option>
            <option value="cuda32">NVIDIA CUDA · FP32</option>
            <option value="cpu">CPU · FP32</option>
          </select>
        {:else}
          CPU
        {/if}
      </div>
      <div>{$_('speech.local')}</div>
      {#if plan?.auth && !busy}
        <div class="row">
          <button onclick={() => openUrl('https://huggingface.co/pyannote/speaker-diarization-community-1')}>{$_('speech.terms')}</button>
          <button onclick={() => openUrl('https://huggingface.co/settings/tokens')}>{$_('speech.create')}</button>
        </div>
        <label>{$_('speech.paste')}
          <input type="password" autocomplete="off" bind:value={token} placeholder="hf_…" />
        </label>
      {/if}
      {#if status}<strong role="status">{status}{busy ? ' · ' + seconds + ' s' : ''}</strong>{/if}
      {#if review && !busy && result}
        <button onclick={() => dialog.close('done')}>{$_('speech.accept')}</button>
      {:else if busy}
        <progress max="1" value={progress}></progress>
        {#if progress !== undefined}<small>{Math.floor(progress * 100)}%</small>{/if}
        <button disabled={cancelled} onclick={cancel}>{$_('cancel')}</button>
      {:else}
        <button class="submit" disabled={!valid || !plan || (plan.auth && !token.trim())}
          onclick={run}>{plan?.bytes ? $_('speech.begin') + ' (' + size(plan.bytes) + ')' : $_('speech.run')}</button>
      {/if}
    </div>
  {/if}
</DialogBase>

<style>
  .settings { display: grid; gap: 0.85em; padding: 1em; }
  label, .row { display: flex; flex-wrap: wrap; gap: 0.5em; align-items: center; }
  label { justify-content: space-between; }
  progress { width: 100%; }
  select, input { min-width: 12em; }
</style>
