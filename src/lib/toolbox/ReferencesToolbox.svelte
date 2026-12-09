<script lang="ts" module>
import { UICommand } from '../frontend/CommandBase';
import { CommandBinding, KeybindingManager } from '../frontend/Keybinding';
import { Editing } from '../frontend/Editing';
import { get } from 'svelte/store';

type Handler = {
  query?: (term?: string) => Promise<void>;
  focus?: () => void;
};

const handler: Handler = {};

const SearchCommands = {
  openReference: new UICommand(() => get(_)('category.references'),
    [ CommandBinding.from(['CmdOrCtrl+R']), ],
  {
      name: () => get(_)('action.open-references'),
      call: () => handler.focus!()
  }),
  referenceSearch: new UICommand(() => get(_)('category.references'),
    [ CommandBinding.from(['CmdOrCtrl+T'], ['EditingField']), ],
  {
      name: () => get(_)('action.search-in-reference'),
      isApplicable() {
          const ctrl = Editing.focused.control;
          if (!ctrl) return false;
          const [start, end] = ctrl.selection();
          return end - start > 0;
      },
      async call() {
          const ctrl = Editing.focused.control;
          if (!ctrl) return;
          const [start, end] = ctrl.selection();
          const term = RichText.toString(ctrl.getText()).substring(start, end);
          await handler.query!(term);
      },
  }),
};
KeybindingManager.register(SearchCommands);
</script>

<script lang="ts">
import { PencilLineIcon } from '@lucide/svelte';
import { Collapsible, ConfigRow, ConfigTable } from "@the_dissidents/svelte-ui";

import { _ } from 'svelte-i18n';
import * as z from 'zod/v4-mini';

import { Reference, type ReferenceSource } from '../frontend/References';
import { Frontend, guardAsync } from '../frontend/Frontend';
import { Memorized } from '../config/MemorizedValue.svelte';
import { RichText } from '../core/RichText';
import { openDialog } from '../DialogOutlet.svelte';
import { Dialog } from '../dialog';

let keyword = $state('');
let params = new Map<string, string>();
let sources = Reference.sources;
let currentSourceName = Memorized.$('currentReferenceSource', z.string(), '');
let currentSource = $state<ReferenceSource>();
let iframe = $state<HTMLIFrameElement>();
let input = $state<HTMLInputElement>();

let toolboxFocus = Frontend.toolboxFocus;

handler.query = async (term?: string) => {
  if (term) keyword = term;
  if ($toolboxFocus !== 'references') $toolboxFocus = 'references';
  await guardAsync(async () => {
    const k = keyword.trim();
    if (currentSource === undefined || iframe === undefined || k.length == 0) return;
    Frontend.setStatus($_('msg.querying-source', {values: {source: currentSource.name}}));
    await Reference.displayInFrame(currentSource, { keyword: k, variables: params }, iframe);
    Frontend.setStatus($_('msg.query-successful'));
  }, $_('msg.error-when-querying-reference-source'))
};

handler.focus = () => {
  $toolboxFocus = 'references';
  setTimeout(() => input?.focus(), 0);
};

currentSourceName.subscribe((x) => {
  const s = $sources.find((a) => a.name == x);
  if (s) currentSource = s;
});
</script>

<div class='vlayout fill'>
  <div class='hlayout'>
    <input type="text" class='flexgrow' bind:value={keyword} bind:this={input}
      onkeydown={async (ev) => {
        if (ev.key == 'Enter') await handler.query!();
      }} />
    <button onclick={() => handler.query!()}
            disabled={currentSource === undefined || keyword.trim().length == 0}>
      {$_('refs.query')}
    </button>
  </div>
  <div class='hlayout'>
    <select class='flexgrow' bind:value={currentSource}
            onchange={() => currentSourceName.set(currentSource!.name)}>
      {#each $sources as source (source)}
        <option value={source}>{source.name}</option>
      {/each}
    </select>
    <button onclick={async () => await openDialog(Dialog.referenceSources)}>
      <PencilLineIcon />
    </button>
  </div>
  {#if currentSource && currentSource.variables.length > 0}
  <Collapsible header={$_('refs.parameters')}>
    <ConfigTable>
      {#each currentSource.variables as {name, defaultValue} (name)}
        <ConfigRow {name}>
          <input type='text'
            value={params.has(name) ? params.get(name) : defaultValue}
            oninput={(ev) => params.set(name, ev.currentTarget.value)} />
        </ConfigRow>
      {/each}
    </ConfigTable>
  </Collapsible>
  {/if}
  <iframe sandbox="allow-same-origin" title="reference" class='flexgrow' bind:this={iframe}>
  </iframe>
</div>

<style lang='scss'>
@use "../../util.scss" as *;
  iframe {
    margin-top: 5px;
    border-radius: 4px;
    border: 1px solid;
    @include colorvars(border-color, box-border);
  }
</style>
