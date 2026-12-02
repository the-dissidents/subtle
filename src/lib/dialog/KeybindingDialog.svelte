<script lang="ts">
import { Debug } from "@the_dissidents/tauri-debug";
import { KeybindingManager, type CommandBinding } from '../frontend/Keybinding';
import type { UICommand } from '../frontend/CommandBase';
import DialogBase from '../DialogBase.svelte';
import { openDialog } from '../DialogOutlet.svelte';
import KeybindingInputDialog from './KeybindingInputDialog.svelte';

import { CreditCardIcon, MenuIcon, PlusIcon, RefreshCwIcon, Trash2Icon } from '@lucide/svelte';
import { onMount } from 'svelte';
import { _, locale } from 'svelte-i18n';

interface Props {
  args: [],
  close: (ret: void) => void
}

let {
  args: _args, close
}: Props = $props();

let inner: DialogBase;

onMount(async () => {
  Debug.assert(inner !== undefined);
  await inner.showModal!();
  await KeybindingManager.save();
  close();
});

let refresh = $state(false);

function groupedCommands() {
  const result = new Map<string, UICommand<unknown>[]>();
  KeybindingManager.commands.forEach((cmd, _) => {
    const category = cmd.category();
    if (!result.has(category))
      result.set(category, []);
    result.get(category)!.push(cmd);
  });
  return result;
}

function isDefault(cmd: UICommand<unknown>) {
  const a = JSON.stringify(cmd.bindings.map((x) => x.toSerializable()));
  const b = JSON.stringify(cmd.defaultBindings.map((x) => x.toSerializable()));
  return a == b;
}

locale.subscribe(() => refresh = !refresh);
</script>

<DialogBase bind:this={inner} maxWidth="60em" buttons={[{
  name: 'ok',
  localizedName: () => $_('ok')
}]}>
  {#snippet header()}
    <h3>{$_('menu.keybinding')}</h3>
  {/snippet}

  <div class="vlayout">
    <!-- <input type="text" bind:value={filter}
      placeholder={$_('keybindingdialog.filter')}/> -->

    <table class="data">
    {#key refresh}
    <tbody>
      {#each groupedCommands() as [category, cmds] (category)}
      <tr class='heading'>
        <td colspan="6">
          {category}
        </td>
      </tr>
      {#each cmds as cmd (cmd)}
        {const lines = cmd.bindings.length}
        {#snippet row(binding: CommandBinding)}
          {const error = KeybindingManager.findConflict(binding, cmd).length > 0}
          <!-- keybinding -->
          <td>
            <button onclick={async () => {
              const result = await openDialog(KeybindingInputDialog, cmd, binding);
              if (result) {
                binding.contexts = result.contexts;
                binding.sequence = result.sequence;
                refresh = !refresh;
                KeybindingManager.update();
              }
            }} class={{key: true, error}}>
              <kbd>{binding.sequence.map((x) => x.toString()).join(' ')}</kbd>
            </button>
          </td>
          <!-- contexts -->
          <td class="ctx">
            {#if !binding.contexts}
              {$_('keyinput.any')}
            {:else}
            <div class="ctxs hlayout">
              {#each [...binding.contexts].sort() as ctx, i (ctx)}
              <span>{$_(`context.${ctx}`)}</span>
              {#if i < binding.contexts.size - 1}
                <span class="separator">|</span>
              {/if}
              {/each}
            </div>
            {/if}
          </td>
          <!-- delete -->
          <td>
            <button aria-label='delete' onclick={() => {
              const i = cmd.bindings.indexOf(binding);
              Debug.assert(i >= 0);
              cmd.bindings.splice(i, 1);
              refresh = !refresh;
              KeybindingManager.update();
            }}>
              <Trash2Icon />
            </button>
          </td>
        {/snippet}

        {#snippet addrow()}
          <td>
            <!-- add -->
            <button aria-label='add' onclick={async () => {
              const result = await openDialog(KeybindingInputDialog, cmd, null);
              if (result) {
                cmd.bindings.push(result);
                refresh = !refresh;
                KeybindingManager.update();
              }
            }}>
              <PlusIcon />
            </button>
          </td>
          <td colspan="2"></td>
        {/snippet}

        <tr class="row">
          <td rowspan={lines+1} class="rowhead">
            <!-- refresh -->
            <button aria-label="reset"
              disabled={isDefault(cmd)}
              onclick={() => {
                cmd.bindings = cmd.defaultBindings.map((x) => x.clone());
                refresh = !refresh;
                KeybindingManager.update();
              }}
            ><RefreshCwIcon /></button>
          </td>
          <td rowspan={lines+1} class="rowhead">{cmd.name}</td>
          <td rowspan={lines+1} class="rowhead">
            {#if cmd.type == 'menu'}
              <MenuIcon />
            {:else if cmd.type == 'dialog'}
              <CreditCardIcon />
            {/if}
          </td>
          {#if lines == 0}
            {@render addrow()}
          {:else}
            {@render row(cmd.bindings[0])}
          {/if}
        </tr>
        {#each cmd.bindings.slice(1) as binding (binding)}
          <tr>{@render row(binding)}</tr>
        {/each}
        {#if lines > 0}
          <tr>{@render addrow()}</tr>
        {/if}
      {/each}
      {/each}
    </tbody>
    {/key}
    </table>
  </div>
</DialogBase>

<style lang='scss'>
@use "../../util.scss" as *;
  .error {
    @include error-background;
  }
  table {
    font-size: 0.9rem;
    border-collapse: collapse;
  }
  tr {
    padding: 0;
    margin: 0;
    box-sizing: content-box;
  }
  .heading {
    font-size: 0.8rem;
    font-weight: bold;
    text-transform: uppercase;
    & td {
      padding-top: 10px;
    }
  }
  .row {
    @include separator(border-top);

    :global(.lucide) {
      @include muted;
      height: 0.9lh;
    }
  }
  td.ctx {
    white-space: nowrap;
  }
  .key {
    width: 100%;
    text-align: start;
    font-family: v(monospaceFontFamily);
  }
  div.ctxs {
    justify-content: start;
    justify-items: start;
  }
  span.separator {
    @include muted;
    padding: 0 3px 0 3px;
  }
</style>
