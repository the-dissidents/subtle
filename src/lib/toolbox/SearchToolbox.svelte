<script lang="ts" module>
import { Frontend } from '../frontend/Frontend';
import { UICommand } from '../frontend/CommandBase';
import { CommandBinding, KeybindingManager } from '../frontend/Keybinding';
import { get } from 'svelte/store';

type SearchAction = 'select' | 'replace' | 'replaceStyles';
type SearchOption = 'all' | 'next' | 'previous';
type Handler = {
  execute?: (type: SearchAction, option: SearchOption) => Promise<void>,
  focus?: () => void
};
const handler: Handler = {};

const SearchCommands = {
    openSearch: new UICommand(() => get(_)('category.search'),
      [ CommandBinding.from(['CmdOrCtrl+F']), ],
  {
      name: () => get(_)('action.open-search'),
      call: () => handler.focus!()
  }),
  findNext: new UICommand(() => get(_)('category.search'),
      [ CommandBinding.from(['CmdOrCtrl+G']), ],
  {
      name: () => get(_)('action.find-next'),
      call: () => handler.execute!('select', 'next')
  }),
  findPrevious: new UICommand(() => get(_)('category.search'),
      [ CommandBinding.from(['CmdOrCtrl+Shift+G']), ],
  {
      name: () => get(_)('action.find-previous'),
      call: () => handler.execute!('select', 'previous')
  }),
  replaceNext: new UICommand(() => get(_)('category.search'),
      [ CommandBinding.from(['CmdOrCtrl+H']), ],
  {
      name: () => get(_)('action.replace-next'),
      call: () => handler.execute!('replace', 'next')
  }),
  replacePrevious: new UICommand(() => get(_)('category.search'),
      [ CommandBinding.from(['CmdOrCtrl+Shift+H']), ],
  {
      name: () => get(_)('action.replace-previous'),
      call: () => handler.execute!('replace', 'previous')
  }),
};
KeybindingManager.register(SearchCommands);
</script>

<script lang="ts">
import { Basic } from '../Basic';
import { Debug } from "@the_dissidents/tauri-debug";

import { SubtitleEntry, type SubtitleStyle } from '../core/Subtitles.svelte';
import { LABEL_TYPES, type LabelType } from "../core/Labels";
import { Filter, type MetricFilter } from '../core/Filter';
import { RichText } from '../core/RichText';

import { Editing, Selection, SelectMode } from '../frontend/Editing';
import { ChangeCause, ChangeType, Source } from '../frontend/Source.svelte';

import FilterEdit from '../FilterEdit.svelte';
import StyleSelect from '../StyleSelect.svelte';

import { ButtonStrip, Collapsible, StripItem, Tooltip } from "@the_dissidents/svelte-ui";

import { _ } from 'svelte-i18n';
import * as z from "zod/v4-mini";

import { Memorized } from '../config/MemorizedValue.svelte';
  import { AsteriskIcon } from '@lucide/svelte';
  import { Menu } from '@tauri-apps/api/menu';

handler.execute = execute;
handler.focus = () => {
  Frontend.toolboxFocus.set('search');
  setTimeout(() => termInput?.focus(), 0);
};

let termInput = $state<HTMLInputElement>();

let term             = Memorized.$('search-term', z.string(), ''),
    replaceTerm      = Memorized.$('search-replaceTerm', z.string(), ''),
    useRegex         = Memorized.$('search-useRegex', z.boolean(), false),
    useEscape        = Memorized.$('search-useEscape', z.boolean(), true),
    caseSensitive    = Memorized.$('search-caseSensitive', z.boolean(), true),
    useReplaceStyle  = Memorized.$('use-replace-style', z.boolean(), false),
    onlyReplaceStyle = Memorized.$('only-replace-style', z.boolean(), false),
    replaceStyle     = $state(Editing.activeOrFirstChannel);

// condition (simple)
let selectionOnly   = Memorized.$('search-selectionOnly', z.boolean(), false),
    useStyle        = $state(false),
    useLabel        = $state(false);

let searchStyle  = $state(Editing.activeOrFirstChannel);
let label: LabelType = $state('none');

// condition (advanced)
let useFilter = $state(false);
let filter: MetricFilter | null = $state(null);

// states of ongoing search
let resumeFrom: {
  entry: SubtitleEntry,
  style: SubtitleStyle,
  fromIndex: number
} | null = null;

function test(entry: SubtitleEntry, style: SubtitleStyle): boolean {
  if (useFilter) {
    return !filter || Filter.evaluate(filter, entry, style).failed.length == 0;
  } else {
    // not using filter
    return (!useStyle || style.name === searchStyle.name)
        && (!$selectionOnly || Selection.has(entry))
        && (!useLabel || entry.label === label);
  }
}

function* iterate(
  startIndex: number, startStyleIndex: number, backwards = false
): Generator<[SubtitleEntry, SubtitleStyle, RichText, boolean], void, boolean> {
  const entries = Source.subs.entries;
  let first = true;
  for (let i = startIndex;
    i < entries.length && i >= 0;
    i += backwards ? -1 : 1)
  {
    const entry = entries[i];
    for (let j = i == startIndex ? startStyleIndex : 0;
      j < Source.subs.styles.length; j++)
    {
      const style = Source.subs.styles[j];
      const text = entry.texts.get(style);
      if (text === undefined || !test(entry, style)) continue;
      const skip = yield [entry, style, text, first];
      first = false;
      if (skip) break;
    }
  }
}

const replEscapedSequences = {
  't': '\t',
  'n': '\n',
  'v': '\v'
};

function processReplacement(original: string, match: RegExpExecArray, repl: string) {
  if (!$useEscape)
    return repl;
  let i = 0;
  let result = '';
  const digits = /\d{1,2}/y;
  while (i < repl.length) {
    const char = repl[i];
    if (char == '\\') {
      i++;
      if (i >= repl.length) {
        result += char;
        break;
      }
      const char2 = repl[i];
      result += (char2 in replEscapedSequences)
        ? replEscapedSequences[char2 as keyof typeof replEscapedSequences] : char2;
    } else if (char == '$') {
      i++;
      if (i >= repl.length) {
        result += char;
        break;
      }
      const char2 = repl[i];
      if (char2 == '&') {
        result += match[0];
      } else if (char2 == '`') {
        result += original.slice(0, match.index);
      } else if (char2 == "'") {
        result += original.slice(match.index + match[0].length);
      } else if (char2 == '$') {
        result += '$';
      } else {
        digits.lastIndex = i;
        const match2 = digits.exec(repl);
        if (match2) {
          result += match[Number.parseInt(match2[0])] ?? '';
          i += match2[0].length - 1;
        } else {
          result += char + char2;
        }
      }
    } else {
      result += char;
    }
    i++;
  }
  return result;
}

async function execute(type: SearchAction, option: SearchOption) {
  const entries = Source.subs.entries;
  if (entries.length == 0) {
    Frontend.setStatus($_('msg.subtitle-is-empty'), 'error');
    return;
  }

  const focusedEntry = Selection.focusedEntry;
  let focus = focusedEntry ? focusedEntry : entries[0];
  if ($selectionOnly)
    focus = Source.subs.entries.find((x) => Selection.has(x)) ?? focus;

  // only apply resumeFrom if the focus has not changed
  if (resumeFrom && (resumeFrom.entry !== focus || option == "all"))
      resumeFrom = null;

  let expr: RegExp;
  if ($term !== '') {
    // construct regex from search term
    try {
      expr = new RegExp(
        $useRegex ? $term : Basic.escapeRegexp($term),
        `ug${$caseSensitive ? '' : 'i'}`
      );
    } catch (e) {
      Debug.assert(e instanceof Error);
      Frontend.setStatus($_('msg.search-failed') + e.message, 'error');
      return;
    }
  } else if (useLabel || useStyle || useFilter) {
    // permit empty term if using conditions
    expr = /.*/;
  } else {
    Frontend.setStatus($_('msg.search-expression-is-empty'), 'error');
    return;
  }

  await Debug.debug('executing search:', expr.source, type, option);

  const repl = type == "replace" ? $replaceTerm : '';
  const startIndex = option == "all"
    ? 0 : Math.max(entries.indexOf(focus), 0);
  const styleIndex = resumeFrom ? Source.subs.styles.indexOf(resumeFrom.style) : 0;

  if (!resumeFrom && option !== 'all') {
    type = 'select';
    await Debug.trace('no resumeFrom; falling back to select');
  }

  const selection: SubtitleEntry[] = [];
  if (type == "select" || !$selectionOnly) {
    await Selection.clear(ChangeCause.Action);
  }

  let nDone = 0, nEntries = 0;
  const gen = iterate(startIndex, styleIndex, option == 'previous');
  let res = gen.next(false);
  let newType = type;
  outer: while (!res.done) {
    const [entry, style, text, first] = res.value;
    expr.lastIndex = (first && resumeFrom) ? resumeFrom.fromIndex : 0;

    const str = RichText.toString(text);
    if (!expr.test(str)) {
      res = gen.next(false);
      continue;
    }

    // matched
    nEntries++;
    const codepointPrefixLengths: number[] = [0];
    for (const cp of str)
      codepointPrefixLengths.push(codepointPrefixLengths.at(-1)! + cp.length);

    if (type == 'select' && option == 'all') {
      selection.push(entry);
      res = gen.next(true);
      continue; // selecting one channel suffices
    }

    let newStyle = style;
    if (newType == "replaceStyles"
      || ($useReplaceStyle && newType == "replace"))
    {
      // FIXME: should warn when overwriting? or add an option
      entry.texts.delete(style);
      entry.texts.set(replaceStyle, text);
      newStyle = replaceStyle;
    }

    let match: RegExpExecArray | null;
    let newStr = str, newRich = text;
    expr.lastIndex = (first && resumeFrom) ? resumeFrom.fromIndex : 0;
    const nextCodepointIndex = (from: number) => {
      const i = codepointPrefixLengths.find((x) => x > from);
      return i ?? codepointPrefixLengths.at(-1)!;
    };

    while ((match = expr.exec(newStr)) !== null) {
      nDone++;
      if (newType == 'replace') {
        const replacement = processReplacement(newStr, match, repl);
        const attrs = RichText.attrsAt(newRich, match.index);
        newRich = RichText.edit(newRich, match.index, match[0].length, [{
          type: 'leaf', content: replacement, attrs
        }]);
        newStr = RichText.toString(newRich);

        const advancement = replacement.length - match[0].length;
        if (advancement > 0)
          expr.lastIndex += replacement.length - match[0].length;
        else
          expr.lastIndex = nextCodepointIndex(expr.lastIndex);
      }
      if (option != "all") {
        if (newType == 'select') {
          // select this, and done
          await Editing.selectEntry(entry, SelectMode.Single, ChangeCause.Action);
          Source.subs.view.activeChannel = newStyle;

          await Basic.wait(0);
          const editor = Editing.styleToEditor.get(newStyle);
          if (!editor) {
            await Debug.warn('no editor', entry);
          } else {
            editor.focus();
            editor.scrollIntoView();
            editor.setSelectionRange(match.index, match.index + match[0].length);
          }

          await Debug.trace('done selecting', text);
          resumeFrom = {
            entry, style: newStyle,
            fromIndex: match[0].length > 0
              ? match.index + match[0].length
              : nextCodepointIndex(match.index)
          };
          break outer;
        } else {
          // just replaced one, select next
          entry.texts.set(newStyle, newRich);
          newType = 'select';
          await Debug.trace('just replaced, start selecting');
        }
      }
    }

    if (type == 'replace') {
      entry.texts.set(newStyle, newRich);
    }

    res = gen.next(false);
  }

  if (res.done) {
    // reached the end
    resumeFrom = null;
  }

  let status: string;
  if (nEntries > 0) {
    if (type == "select") {
      if (option == 'all')
        await Selection.set(selection);
      status = $_('search.selected-n-lines', {values: {n: nEntries}});
    } else if (type == "replace" || type === "replaceStyles") {
      status = $_('search.replaced-n-lines', {values: {n: nDone, nEntries}});
      await Source.markChanged(ChangeType.InPlace, $_('c.replace'));
    } else {
      Debug.never(type);
    }
  } else {
    status = $_('search.found-nothing');
    resumeFrom = null;
    if (option != "all") {
      await Selection.clear();
      Editing.onSelectionChanged.dispatch(ChangeCause.Action);
    }
  }
  Frontend.setStatus(status);
}

let replInput = $state<HTMLInputElement>();

function insertSpecial(t: string) {
  replInput?.setRangeText(t,
    replInput.selectionStart!,
    replInput.selectionEnd!,
    'end'
  );
}
</script>

<div class="vlayout">

<div class="hlayout">
  <input class='flexgrow' type="text"
    spellcheck="false" autocomplete="off"
    bind:value={$term}
    bind:this={termInput}
    id='expr' placeholder={$_('search.expression')}/>
</div>
<div class="hlayout">
  <input class='flexgrow' type="text"
    spellcheck="false" autocomplete="off"
    bind:value={$replaceTerm}
    bind:this={replInput}
    id='repl' placeholder={$_('search.replace-term')}/>
  <!-- TODO: make a menu for inserting common escape sequences,
    but problem is that text inputs lose cursor once unfocused
    -->
  {#if $useEscape}
  <Tooltip text={$_('search.insert-special')}>
    <button onmousedown={(e) => e.preventDefault()}
      onclick={() => {
        void Menu.new({items: [
          {
            text: $_('search.pattern.newline'),
            action: () => insertSpecial('\\n'),
          },
          {
            text: $_('search.pattern.tab'),
            action: () => insertSpecial('\\t'),
          },
          {
            text: $_('search.pattern.match-content'),
            action: () => insertSpecial('$&'),
          },
          {
            text: $_('search.pattern.before-match'),
            action: () => insertSpecial('$`'),
          },
          {
            text: $_('search.pattern.after-match'),
            action: () => insertSpecial('$\''),
          }
        ]}).then((x) => x.popup());
      }}
    >
      <AsteriskIcon />
    </button>
  </Tooltip>
  {/if}
</div>

<div class="hlayout gapped" style="margin-top: 5px;">
  <ButtonStrip>
    <StripItem disabled={true}>{$_('search.find')}</StripItem>
    <StripItem onclick={() => execute("select", "next")}>{$_('search.next')}</StripItem>
    <StripItem onclick={() => execute("select", "previous")}>{$_('search.previous')}</StripItem>
    <StripItem onclick={() => execute("select", "all")}>{$_('search.all')}</StripItem>
  </ButtonStrip>
  <ButtonStrip>
    {const cmd = $derived($useReplaceStyle && $onlyReplaceStyle ? 'replaceStyles' : 'replace')}
    <StripItem disabled={true}>{$_('search.replace')}</StripItem>
    <StripItem onclick={() => execute(cmd, "next")}>{$_('search.next')}</StripItem>
    <StripItem onclick={() => execute(cmd, "previous")}>{$_('search.previous')}</StripItem>
    <StripItem onclick={() => execute(cmd, "all")}>{$_('search.all')}</StripItem>
  </ButtonStrip>
</div>

</div>

<div class='form vlayout'>
  <h5>{$_('search.options')}</h5>
  <div class="hlayout gapped">
    <div class="vlayout">
      <label>
        <input type='checkbox' bind:checked={$useRegex}/>
        {$_('search.use-regular-expressions')}
        <Tooltip text={$_('search.regex-help')} />
      </label>
      <label>
        <input type='checkbox' bind:checked={$useEscape}/>
        {$_('search.use-escape-sequences-in-replacement')}
        <Tooltip text={$_('search.escape-sequence-help')} />
      </label>
      <label><input type='checkbox' bind:checked={$caseSensitive}/>
        {$_('search.case-sensitive')}
      </label>
    </div>
    <div class="vlayout">
      <label><input type='checkbox' bind:checked={$useReplaceStyle}/>
        {$_('search.replace-by-style')}
        <StyleSelect
          onsubmit={() => $useReplaceStyle = true}
          bind:currentStyle={replaceStyle}/>
      </label>
      <label><input type='checkbox'
          disabled={!$useReplaceStyle}
          bind:checked={
            () => $onlyReplaceStyle && $useReplaceStyle,
            (v) => { if (v) $useReplaceStyle = true; $onlyReplaceStyle = v; }
          }/>
        {$_('search.only-replace-styles')}
      </label>
    </div>
  </div>

  <h5>{$_('search.range')}</h5>
  <Collapsible header={$_('search.simple')}
    active={!useFilter} checked={!useFilter}
    onActiveChanged={(a) => useFilter = !a}
  >
    <div class="form vlayout">
      <label><input type='checkbox' bind:checked={$selectionOnly}/>
        {$_('search.search-only-in-selected-entries')}
      </label>
      <label><input type='checkbox' bind:checked={useLabel}/>
        {$_('search.search-only-in-label')}
        <select
          bind:value={label}
          oninput={() => useLabel = true}
        >
          {#each LABEL_TYPES as color (color)}
            <option value={color}>{color}</option>
          {/each}
        </select>
      </label>
      <label><input type='checkbox' bind:checked={useStyle}/>
        {$_('search.search-only-in-style')}
        <StyleSelect
          onsubmit={() => useStyle = true}
          bind:currentStyle={searchStyle}/>
      </label>
    </div>
  </Collapsible>
  <Collapsible header={$_('search.advanced')}
    active={useFilter} checked={useFilter}
    onActiveChanged={(a) => useFilter = a}
  >
    <FilterEdit bind:filter
      availableContexts={['editing', 'entry', 'style', 'channel']} />
  </Collapsible>
</div>

<style lang='scss'>
  .form > * {
    margin-top: 2px;
  }

  .gapped {
    gap: 10px;
  }
</style>
