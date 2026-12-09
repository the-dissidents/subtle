<script lang="ts">
import { onDestroy } from "svelte";
import type { SubtitleStyle } from "./core/Subtitles.svelte";
import { ChangeType, Source } from "./frontend/Source.svelte";
import { EventHost } from "@the_dissidents/svelte-ui";
  import { Debug } from "@the_dissidents/tauri-debug";

interface Props {
  disabled?: boolean,
  stretch?: boolean;
  currentStyle: SubtitleStyle;
  onsubmit?: (style: SubtitleStyle, cancel: () => void) => void;
}

let { disabled = false, stretch = false, currentStyle = $bindable(), onsubmit }: Props = $props();
let refresh = $state(0);
let styles = $state(Source.subs.styles);

const me = {};
onDestroy(() => EventHost.unbind(me));

Source.onSubtitlesChanged.bind(me, (t) => {
  if (t == ChangeType.StyleDefinitions || t == ChangeType.General) {
    styles = Source.subs.styles;
    Debug.assert(styles.length > 0);
    currentStyle = styles[0];
    refresh++;
  }
});
</script>

<select tabindex='-1' class={{stretch}}
  disabled={disabled}
  oninput={(ev) => {
    let oldStyle = currentStyle;
    currentStyle = styles[ev.currentTarget.selectedIndex];
    onsubmit?.(currentStyle, () => currentStyle = oldStyle);
  }}
  onclick={() => refresh++}
>
  {#key refresh}
    {#each styles as style (style.name)}
      <option selected={currentStyle.name == style.name}>{style.name}</option>
    {/each}
  {/key}
</select>

<style lang='scss'>
  .stretch {
    width: 100%;
  }
</style>
