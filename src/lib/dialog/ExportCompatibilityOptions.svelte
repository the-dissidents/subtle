<script lang="ts">
import { COMPATIBILITY_ENCODINGS, type CompatibilityEncodingId } from '../core/Compatibility';
import type { EncodingCheck } from '../frontend/Compatibility.svelte';

import { _ } from 'svelte-i18n';

interface Props {
  encoding: CompatibilityEncodingId | null;
  check: EncodingCheck;
}

let { encoding = $bindable(null), check }: Props = $props();

const MAX_LISTED = 100;

function codepoint(ch: string) {
  return `U+${ch.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}`;
}
</script>

<h5>{$_('exportdialog.compatibility-mode')}</h5>
<label class="picker">
  <select bind:value={encoding}>
    <option value={null}>{$_('exportdialog.compatibility-mode-none')}</option>
    {#each Object.entries(COMPATIBILITY_ENCODINGS) as [id, name] (id)}
      <option value={id}>{name}</option>
    {/each}
  </select>
</label>

{#if check.state == 'loading'}
  <p class="hint">{$_('exportdialog.checking-characters')}</p>
{:else if check.state == 'unsupported'}
  <p class="unsupported">
    <span class="message">
      {$_('exportdialog.unsupported-characters', {values: {
        encoding: encoding ? COMPATIBILITY_ENCODINGS[encoding] : '',
        n: check.chars.size,
      }})}
    </span>
    {#each [...check.chars.keys()].slice(0, MAX_LISTED) as ch (ch)}
      <span class="char" title={codepoint(ch)}>{ch}</span>
    {/each}
    {#if check.chars.size > MAX_LISTED}…{/if}
  </p>
{/if}

<style lang='scss'>
@use "../../util.scss" as *;
  .picker select {
    max-width: 100%;
  }
  .hint {
    font-size: 90%;
    @include muted;
    margin: 2px 0 5px;
  }
  .unsupported {
    font-size: 90%;
    margin: 5px 0 2px;
    .message {
      @include error-text;
    }
  }
  .char {
    border: 1px solid;
    @include colorvars(border-color, box-border);
    border-radius: v(border-radius-large);
    padding: 0 3px;
    min-width: 1em;
    text-align: center;

    user-select: auto;
    -webkit-user-select: auto;
    cursor: text;
  }
</style>
