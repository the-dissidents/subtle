<script lang="ts">
import { Filter } from "$lib/core/Filter";
import { LABEL_TYPES } from "$lib/core/Labels";
import { DialogCommands } from "$lib/frontend/Dialogs";
import LabelSelect from "$lib/LabelSelect.svelte";
import { Memorized } from "../config/MemorizedValue.svelte";
import { CompiledLintProfile, CompoundLinter } from "../core/LintProfile";
import { Compatibility } from "../frontend/Compatibility.svelte";
import { RichText } from "../core/RichText";
import { SubtitleEntry, type SubtitleStyle } from "../core/Subtitles.svelte";
import { Debug } from "@the_dissidents/tauri-debug";
import { Editing, Selection, SelectMode } from "../frontend/Editing";
import { Frontend } from "../frontend/Frontend";
import { ChangeCause, ChangeType, Source } from "../frontend/Source.svelte";
import { Diagnostic } from "../linter/Common";

import { ConfigRow, ConfigTable } from "@the_dissidents/svelte-ui";
import { _ } from 'svelte-i18n';
import * as z from 'zod/mini';

function getLinters() {
  const compatLinter = Compatibility.getLinter();
  return new Map(Source.subs.styles.map((x) =>
    [x, new CompoundLinter([
      x.lintProfile ? new CompiledLintProfile(x.lintProfile) : undefined,
      compatLinter,
    ])] as const));
}

async function fixAll() {
  const linters = getLinters();

  let nChanged = 0, nTotal = 0;
  Source.subs.entries.forEach((ent) => {
    const modifications: [SubtitleStyle, RichText][] = [];

    ent.texts.forEach((text, style) => {
      const linter = linters.get(style);
      if (!linter) return;

      const result = linter.check(RichText.toString(text));
      if (result.length > 0) nTotal++;
      else return;

      const fixes = Diagnostic.getNonOverlappingFixes(result);
      let newText = text, changed = false;
      fixes.forEach((f) => {
        newText = RichText.edit(newText, f.start, f.to - f.start,
          RichText.leaf(f.substitute, ...RichText.attrsAt(newText, f.start)));
        changed = true;
      });
      if (changed) {
        nChanged++;
        modifications.push([style, newText]);
      }
    });
    modifications.forEach(([s, t]) => ent.texts.set(s, t));
  });

  if (nTotal == 0) {
    Frontend.setStatus($_('review.nothing-to-fix'));
  } else {
    if (nChanged > 0)
      await Source.markChanged(ChangeType.InPlace, $_('c.fix-lint-problems'));

    Frontend.setStatus(
      $_('review.auto-fix-problems', { values: { n: nChanged, m: nTotal - nChanged } })
    + (nTotal > nChanged
      ? $_('review.n-problems-cannot-be-fixed-automatically', { values: {n: nTotal - nChanged} })
      : ''))
  }
}

let checkLint = Memorized.$('review-goto-lint', z.boolean(), true);
let checkFilter = Memorized.$('review-goto-filter', z.boolean(), true);
let checkLabel = Memorized.$('review-goto-label', z.boolean(), true);
let label = Memorized.$('review-label', z.enum(LABEL_TYPES), 'red');

let updateCounter = $state(0);
const me = {};
Editing.onSelectionChanged.bind(me, () => { updateCounter++ });

async function gotoProblem(select: 'forward' | 'backward' | 'all') {
  const focusedEntry = Selection.focusedEntry;
  if (!focusedEntry) return;

  const linters = getLinters();
  let i = select == 'all' ? 0 : Source.subs.entries.indexOf(focusedEntry);
  const dir = select == 'backward' ? -1 : 1;
  Debug.assert(i >= 0);
  i += dir;

  const toSelect: SubtitleEntry[] = [];
  while (i >= 0 && i < Source.subs.entries.length) {
    const ent = Source.subs.entries[i];
    const hasProblem = ($checkLabel && ent.label == $label)
     || [...ent.texts.entries()].find(([style, text]) => {
          if ($checkFilter && style.validator
          && Filter.evaluate(style.validator, ent, style).failed.length > 0)
            return true;
          if ($checkLint) {
            const linter = linters.get(style);
            if (linter && linter.check(RichText.toString(text)).length > 0)
              return true;
          }
          return false;
        });
    if (hasProblem) {
      if (select == 'all') {
        toSelect.push(ent);
      } else {
        await Editing.selectEntry(ent, SelectMode.Single, ChangeCause.Action);
        Frontend.setStatus(dir > 0 ? $_('review.found-next') : $_('review.found-previous'));
        return;
      }
    }

    i += dir;
  }
  if (select == 'all') {
    await Selection.set(toSelect);
    Frontend.setStatus($_('search.selected-n-lines', {values: {n: toSelect.length}}), 'info');
  } else Frontend.setStatus(
    dir > 0 ? $_('review.not-found-next') : $_('review.not-found-previous'), 'error');
}
</script>

<div class='vlayout fill'>
  <h5>{$_('review.navigation')}</h5>
  <ConfigTable>
    <ConfigRow name=''>
      <label>
        <input type='checkbox' bind:checked={$checkLint}>
        {$_('review.problem-lint')}
      </label>
      <br>
      <label>
        <input type='checkbox' bind:checked={$checkFilter}>
        {$_('review.problem-filter')}
      </label>
      <br>
      <label>
        <input type='checkbox' bind:checked={$checkLabel}>
        {$_('review.problem-label')}
        <LabelSelect disabled={!$checkLabel} bind:value={$label} />
      </label>
    </ConfigRow>
    <ConfigRow name={$_('review.goto')}>
    {#key updateCounter}
      <div>
        <button disabled={!Selection.focusedEntry}
          onclick={() => gotoProblem('backward')}>{$_('review.previous')}</button>
        <button disabled={!Selection.focusedEntry}
          onclick={() => gotoProblem('forward')}>{$_('review.next')}</button>
        <button
          onclick={() => gotoProblem('all')}>{$_('review.find-all')}</button>
      </div>
    {/key}
    </ConfigRow>
  </ConfigTable>

  <h5>{$_('review.lint')}</h5>
  <div>
    <button onclick={() => fixAll()}>{$_('review.fix-all-problems')}</button>
  </div>

  <h5>{$_('review.tools')}</h5>
  <div>
    <button onclick={() => DialogCommands.wordCount.call()}>
      {$_('wordcountdialog.header')}
    </button>
    <button onclick={() => DialogCommands.compareDialog.call()}>
      {$_('action.compare-documents')}
    </button>
  </div>
</div>
