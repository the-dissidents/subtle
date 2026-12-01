<script lang="ts">
import { _ } from 'svelte-i18n';

import { ChangeType, Source } from "../../frontend/Source.svelte";
import { Frontend, focusablePanel } from '../../frontend/Frontend';
import { Playback } from '../../frontend/Playback';
import { hook } from '../../details/Hook.svelte';

import { TimelineLayout } from "./Layout";
import { TimelineInput, TimelineHandle } from "./Input.svelte";
import { TimelineRenderer } from "./Render.svelte";

import { AlignCenterVerticalIcon, FrameIcon, MagnetIcon, MousePointerIcon, PenLineIcon, ScissorsIcon, SquarePlusIcon } from '@lucide/svelte';

import { Popup, Tooltip } from '@the_dissidents/svelte-ui';
  import { Basic } from '../../Basic';
  import { Debug } from '$lib/Debug';

let currentMode = TimelineHandle.currentMode;
let useSnap = TimelineHandle.useSnap;
let lockCursor = TimelineHandle.lockCursor;
let snapToFrame = TimelineHandle.snapToFrame;

let styleRefreshCounter = $state(0);
let buttonPosX = $state(0);
let buttonPosY = $state(0);
let uiFocus = Frontend.uiFocus;

let layout = $state<TimelineLayout>();
let input = $state<TimelineInput>();
let rowPopup: Popup;

// Setup function for the canvas
function setup(canvas: HTMLCanvasElement) {
  layout = new TimelineLayout(canvas);
  input = new TimelineInput(layout);
  new TimelineRenderer(layout, input);

  layout.onLayout.bind(layout, () => {
    buttonPosX = layout!.leftColumnWidth - TimelineLayout.LEFT_COLUMN_MARGIN;
  });
  layout.manager.onUserScroll.bind(layout, () => {
    buttonPosY = -layout!.manager.scroll[1];
  });

  Source.onSubtitleObjectReload.bind(layout, () => {
    styleRefreshCounter++;
  });

  Source.onSubtitlesChanged.bind(layout, (type) => {
    if (type == ChangeType.StyleDefinitions
     || type == ChangeType.General) styleRefreshCounter++;
  });

  uiFocus.subscribe((x) => {
    if (x != 'Timeline')
      TimelineHandle.useSnap.override = undefined;
  });

  hook(() => Playback.playArea.setting,
       () => layout!.manager.requestRender());
}

function updateSnapOverride(ev: KeyboardEvent) {
  if ($uiFocus !== 'Timeline') return;
  TimelineHandle.useSnap.override =
    ev.altKey ? !TimelineHandle.useSnap.setting : undefined;
}
</script>

<svelte:document
  on:keydown={updateSnapOverride}
  on:keyup={updateSnapOverride}/>

<div class="hlayout container area"
  class:focused={$uiFocus === 'Timeline'}
  {@attach focusablePanel('Timeline')}
>
  <div class="vlayout toolbox">
    <Tooltip text={$_('timeline.select-tool')} position="right">
      <label>
        <input type="checkbox" class="button"
          checked={$currentMode == 'select'}
          onclick={(e) => {
            e.preventDefault();
            void Basic.wait(0).then(() => $currentMode = 'select');
          }} />
        <MousePointerIcon />
      </label>
    </Tooltip>
    <Tooltip text={$_('timeline.create-tool')} position="right">
      <label>
        <input type="checkbox" class="button"
          checked={$currentMode == 'create'}
          onclick={(e) => {
            e.preventDefault();
            void Basic.wait(0).then(() => $currentMode = 'create');
          }} />
        <SquarePlusIcon />
      </label>
    </Tooltip>
    <Tooltip text={$_('timeline.split-tool')} position="right">
      <label>
        <input type="checkbox" class="button"
          checked={$currentMode == 'split'}
          onclick={(e) => {
            e.preventDefault();
            void Basic.wait(0).then(() => $currentMode = 'split');
          }} />
        <ScissorsIcon />
      </label>
    </Tooltip>
    <hr/>
    <Tooltip text={$_('timeline.enable-snap')} position="right">
      <label>
        <input type="checkbox" class="button"
          checked={$useSnap}
          onclick={() => useSnap.setting = !useSnap.setting} />
        <MagnetIcon />
      </label>
    </Tooltip>
    <Tooltip text={$_('timeline.snap-to-frame')} position="right">
      <label>
        <input type="checkbox" class="button"
          bind:checked={$snapToFrame} />
        <FrameIcon />
      </label>
    </Tooltip>
    <Tooltip text={$_('timeline.lock-cursor')} position="right">
      <label>
        <input type="checkbox" class="button"
          bind:checked={$lockCursor} />
        <AlignCenterVerticalIcon />
      </label>
    </Tooltip>
  </div>

  <div class="overlay-container">
    <div class="button-container"
        style:width="{buttonPosX}px">
      <button aria-label='edit'
        style:top="{buttonPosY}px"
        onclick={(ev) => {
          const rect = ev.currentTarget.getBoundingClientRect();
          rowPopup.open(rect);
        }}
      >
        <PenLineIcon />
      </button>
    </div>
    <canvas class="timeline fill" use:setup>
    </canvas>
  </div>

  <Popup bind:this={rowPopup} position="right">
    <div class="vlayout">
      <h5>
        {$_('timeline.filter-styles')}
      </h5>
      {#key styleRefreshCounter}
      <label>
        <input type='checkbox' bind:checked={Source.subs.view.timelineShowHidden}
          onchange={() => {
            Debug.assert(!!layout);
            layout.requestedLayout = true;
            styleRefreshCounter++;
            Source.markChangedNonSaving();
          }}>
        {$_('table.show-hidden-channels')}
      </label>
      <hr>
      {const exclude = Source.subs.view.timelineExcludeStyles}
      {#each Source.subs.styles as style (style.name)}
        <label>
          {const hidden = $derived(!Source.subs.view.timelineShowHidden && style.hidden)}
          <input type="checkbox"
            disabled={hidden}
            checked={!exclude.has(style) && !hidden}
            onchange={(ev) => {
              if (ev.currentTarget.checked)
                exclude.delete(style);
              else
                exclude.add(style);

              Debug.assert(!!layout);
              layout.requestedLayout = true;
              Source.markChangedNonSaving();
            }} />
          {style.name}
        </label>
      {/each}
      {/key}
    </div>
  </Popup>
</div>

<style lang='scss'>
@media (prefers-color-scheme: light) {
  canvas.timeline {
    background-color: var(--uchu-gray-1);
  }
}

@media (prefers-color-scheme: dark) {
  canvas.timeline {
    background-color: black;
  }
}

h5 {
  padding-top: 0;
}

.timeline {
  display: block;
  user-select: none; -webkit-user-select: none;
  -moz-user-select: none; -ms-user-select: none;
  -webkit-user-drag: none;
}

.button-container {
  position: absolute;
  left: 0;
  top: 0;
  margin: 0;
  height: 100%;
  overflow: hidden;
  pointer-events: none;
}
.button-container button {
  position: absolute;
  top: 0;
  right: 0;
  margin-right: 0;
  margin-top: 2px;
  pointer-events: auto;
}

.toolbox {
  padding: 0 3px 0 3px;
  justify-items: end;

  & hr {
    margin: 7px 0px;
  }
}

.container {
  width: 100%;
  height: 100%;
  border-radius: 4px;
  overflow: hidden;
  /* background-color: gray; */
}

.overlay-container {
  position: relative;
  width: 100%;
}
</style>
