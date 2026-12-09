<script lang="ts">
import { Debug } from "@the_dissidents/tauri-debug";
import { newMetricFilter, MetricFilterMethods, Metrics, type SimpleMetricFilter, type MetricFilter, MetricFilterDefaultMethods, type MetricContext, METRIC_CONTEXTS, type MetricFilterMethodName, type MetricType } from "./core/Filter";
import { type SubtitleStyle } from "./core/Subtitles.svelte";
import { type LabelType } from "./core/Labels";

import StyleSelect from "./StyleSelect.svelte";
import TimestampInput from "./TimestampInput.svelte";
import LabelSelect from "./LabelSelect.svelte";
import { Tooltip } from "@the_dissidents/svelte-ui";

import { Menu } from "@tauri-apps/api/menu";
import { EllipsisIcon, PlusIcon } from "@lucide/svelte";
import { tick } from "svelte";
import { _, locale } from 'svelte-i18n';
import type { Action } from "svelte/action";
  import { Editing } from "./frontend/Editing";

interface Props {
  filter: MetricFilter | null;
  availableContexts?: MetricContext[];
  onchange?: () => void;
}

let { filter = $bindable(), availableContexts, onchange }: Props = $props();
let updateCounter = $state(0);

locale.subscribe(() => updateCounter++);

const metrics = Object.entries(Metrics);
const methods = Object.entries(MetricFilterMethods);

const groupedMetrics = $derived(
  (availableContexts ?? METRIC_CONTEXTS).map(
    (x) => [x, metrics.filter(([_, y]) => y.context == x)] as const));

// FIXME: sometimes not triggered
const autoWidth: Action<HTMLSelectElement> = (elem) => {
  function updateSelectWidth() {
    const checked = elem.querySelector('option:checked');
    if (checked === null) return Debug.early();
    const text = (<HTMLElement>checked).innerText;
    const { fontWeight, fontSize, fontFamily } = window.getComputedStyle(elem);

    const span = document.createElement('span');
    span.innerHTML = text;
    span.style.fontSize = fontSize;
    span.style.fontWeight = fontWeight;
    span.style.fontFamily = fontFamily;
    span.style.visibility = 'hidden';

    document.body.appendChild(span);
    elem.style.width = `${span.offsetWidth + 25}px`;
    span.remove();
  }
  $effect(() => {
    void tick().then(() => updateSelectWidth());
    elem.addEventListener("input", updateSelectWidth);
    return () => {
      elem.removeEventListener("input", updateSelectWidth);
    }
  });
}

function createDefaultValue(type: MetricType) {
  return type == 'number' ? 0
       : type == 'string' ? ''
       : type == 'richtext' ? ''
       : type == 'style' ? Editing.activeOrFirstChannel
       : type == 'time' ? 0
       : type == 'label' ? 'none'
       : type == 'boolean' ? 'false'
       : Debug.never(type);
}

function createDefaultFilter(metric: string = 'content'): SimpleMetricFilter {
  const method = MetricFilterDefaultMethods[Metrics[metric].typeName];
  const m = MetricFilterMethods[method];
  const params = [];
  for (const type of m.parameters)
    params.push(createDefaultValue(type));
  return newMetricFilter({
    metric, method,
    parameters: params as never,
    negated: false,
  });
}

</script>

{#snippet makeParameter(f: SimpleMetricFilter, i: number)}
  {const method = MetricFilterMethods[f.method]}
  {const type = method.parameters[i]}
  {#if type == 'string' || type == 'number'}
    <input type='text' size='2' value={f.parameters[i]}
      onchange={(ev) => {
        const params = f.parameters as unknown as string[] | number[];
        if (type == 'number') {
          const num = Number.parseFloat(ev.currentTarget.value);
          if (!isNaN(num)) {
            params[i] = num;
            onchange?.();
          } else
            ev.currentTarget.value = params[i].toString();
        } else if (type == 'string') {
          params[i] = ev.currentTarget.value;
          onchange?.();
        } else {
          Debug.assert(false);
        }
      }} />
  {:else if type == 'style'}
    <span class="flexgrow">
      <StyleSelect stretch={true}
        currentStyle={f.parameters[i] as SubtitleStyle}
        onsubmit={(s) => {
          (f.parameters[i] as SubtitleStyle) = s;
          onchange?.();
        }} />
    </span>
  {:else if type == 'time'}
    <span class="flexgrow">
      <TimestampInput stretch={true}
        timestamp={f.parameters[i] as number}
        onchange={(t) => {
          (f.parameters[i] as number) = t;
          onchange?.();
        }}/>
    </span>
  {:else if type == 'label'}
    <span class="flexgrow">
      <LabelSelect stretch={true}
        bind:value={f.parameters[i] as LabelType}
        onsubmit={ () => onchange?.() }/>
    </span>
  {:else}
    {Debug.never(type)}
  {/if}
{/snippet}

{#snippet makeFilter(
  f: MetricFilter,
  parentType: 'and' | 'or' | null,
  replace: (...to: MetricFilter[]) => void,
  remove?: () => void
)}
  {#if 'type' in f}
    <fieldset>
      <ul class="combination">
        {#each f.filters as subfilter, i (subfilter)}
          <li>
            {#if i > 0}
              <div class='combinator'>
                {f.type == 'and' ? $_('filteredit.and') : $_('filteredit.or')}
              </div>
            {/if}
            {@render makeFilter(subfilter, f.type, (...to) => {
              Debug.assert('type' in f);
              f.filters.splice(i, 1, ...to);
              onchange?.();
            }, () => {
              Debug.assert('type' in f);
              f.filters.splice(i, 1);
              Debug.assert(f.filters.length >= 1);
              if (f.filters.length == 1)
                replace(f.filters[0]);
              onchange?.();
            })}
          </li>
        {/each}
      </ul>
    </fieldset>
  {:else}
    <div class="hlayout flexgrow line">
      {#if f.negated}
        <label>
          <input type='checkbox' class="button"
            checked={true} onchange={() => {
              f.negated = false;
              onchange?.();
            }}/>
          {$_('filteredit.not')}
        </label>
      {/if}
      {const metric = Metrics[f.metric]}
      {#if metric.description}
        <Tooltip text={metric.description()} position="right" />
      {/if}
      <select value={f.metric}
        use:autoWidth
        onchange={(ev) => {
          const method = MetricFilterMethods[f.method];
          // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion
          const name = <keyof typeof Metrics>ev.currentTarget.value;
          Debug.assert(name in Metrics);

          if (Metrics[name].typeName == method.subject) {
            f.metric = name;
            onchange?.();
          } else
            replace(createDefaultFilter(name));
        }}
      >
        <!-- eslint-disable-next-line svelte/require-each-key -->
        {#each groupedMetrics as [_, ms]}
          <!-- eslint-disable-next-line svelte/require-each-key -->
          {#each ms as [name, metric]}
            <option value={name}>{metric.localizedName()}</option>
          {/each}
          <hr>
        {/each}
      </select>
      <select value={f.method}
        use:autoWidth
        onchange={(ev) => {
          const name = <MetricFilterMethodName>ev.currentTarget.value;
          Debug.assert(name in MetricFilterMethods);
          const oldMethod = MetricFilterMethods[f.method];
          const newMethod = MetricFilterMethods[name];
          f.method = name;

          // fill parameters
          const params: unknown[] = [];
          const oldParams = f.parameters as unknown as unknown[];
          newMethod.parameters.forEach((x, i) => {
            const old = oldParams.at(i);
            params.push((old !== undefined && oldMethod.parameters[i] == x)
              ? old
              : createDefaultValue(x));
          });
          onchange?.();
        }}
      >
        <!-- eslint-disable-next-line svelte/require-each-key -->
        {#each methods as [name, method]}
          {#if method.subject == Metrics[f.metric].typeName}
            <option value={name}>{method.localizedName()}</option>
          {/if}
        {/each}
      </select>
      {#each {length: MetricFilterMethods[f.method].parameters.length}, i}
        {@render makeParameter(f, i)}
      {:else}
        <span class="flexgrow"></span>
      {/each}

      <button aria-label="more" onclick={async () => {
        const menu = await Menu.new({items: [
          {
            text: $_('filteredit.negate'),
            checked: f.negated,
            action: () => {
              f.negated = !f.negated;
              onchange?.();
            }
          },
          { item: 'Separator' },
          {
            text: $_('filteredit.new-and-clause'),
            action: () => parentType == 'and'
              ? replace(f, createDefaultFilter())
              : replace({
                  type: 'and',
                  filters: [f, createDefaultFilter()]
                })
          },
          {
            text: $_('filteredit.new-or-clause'),
            action: () => parentType == 'or'
              ? replace(f, createDefaultFilter())
              : replace({
                  type: 'or',
                  filters: [f, createDefaultFilter()]
                })
          },
          { item: 'Separator' },
          {
            text: $_('filteredit.delete'),
            enabled: remove !== undefined,
            action: remove
          },
        ]});
        await menu.popup();
      }}>
        <EllipsisIcon />
      </button>
    </div>
  {/if}
{/snippet}

{#key updateCounter}
  {#if filter === null}
    <button class="hlayout" onclick={() => {
      filter = createDefaultFilter();
      onchange?.();
    }}>
      <PlusIcon />
      {$_('filteredit.add-condition')}
    </button>
  {:else}
    {@render makeFilter(filter, null,
      (to) => { filter = to; onchange?.(); },
      () => { filter = null; onchange?.(); }
    )}
  {/if}
{/key}

<style lang='scss'>
@use "../util.scss" as *;
  fieldset {
    border-radius: v(border-radius-small);
    border: 1px solid;
    @include colorvars(border-color, box-border);
    margin: 3px;
    padding: 3px;
  }

  .line {
    /* margin: 0;
    padding: 0; */
    line-height: normal;
  }

  div.combinator {
    text-align: start;
    padding-left: 20px;
    overflow: hidden;
    font-size: 0.85rem;
    &::before, &::after {
      @include colorvars(background-color, separator);
      content: "";
      display: inline-block;
      height: 1px;
      position: relative;
      vertical-align: middle;
    }
    &::before {
      width: 50%;
      right: 0.5em;
      margin-left: -50%;
    }
    &::after {
      width: 100%;
      left: 0.5em;
      margin-right: -50%;
    }
  }

  input {
    flex: 1;
    min-width: 0;
  }
  ul.combination {
    display: flex;
    flex-direction: column;
    padding: 3px 0;
    margin: 1px;
    list-style: none;
  }
</style>
