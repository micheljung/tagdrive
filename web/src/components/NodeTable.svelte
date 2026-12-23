<script lang="ts">
  import type { Snippet } from 'svelte';
  import { api } from '../lib/api';
  import { bytes, fullDate, when } from '../lib/format';
  import type { ItemHandlers, Locate } from '../lib/listing';
  import { folderHref } from '../lib/router.svelte';
  import type { SortKey, SortSpec } from '../lib/sort';
  import { labels } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import FileIcon from './FileIcon.svelte';
  import Icon from './Icon.svelte';
  import LabelChip from './LabelChip.svelte';

  // List rendering of NodeList: checkbox, name (+ location), labels, size, modified, row actions.
  let {
    items,
    selected,
    dropTarget,
    sort,
    sortable,
    onsort,
    locate,
    on,
    actions,
  }: {
    items: NodeSnapshot[];
    selected: ReadonlySet<string>;
    dropTarget: string | null;
    sort: SortSpec | null;
    /** Columns that can be sorted by clicking the header. */
    sortable: ReadonlySet<SortKey>;
    onsort: (k: SortKey) => void;
    locate?: Locate;
    on: ItemHandlers;
    actions: Snippet<[NodeSnapshot]>;
  } = $props();

  const ariaSort = (k: SortKey) =>
    sort?.key === k ? (sort.dir === 'asc' ? 'ascending' : 'descending') : undefined;
</script>

{#snippet head(k: SortKey, text: string, cls: string)}
  <th class={cls} aria-sort={ariaSort(k)}>
    {#if sortable.has(k)}
      <button type="button" class={["sort", { on: sort?.key === k }]} onclick={() => onsort(k)} data-testid="sort-{k}">
        {text}
        <span class="arrow" aria-hidden="true">
          <Icon name={sort?.key === k && sort.dir === 'desc' ? 'downArrow' : 'up'} size={13} />
        </span>
      </button>
    {:else}
      {text}
    {/if}
  </th>
{/snippet}

<table class="table nodes">
  <thead>
    <tr>
      <th class="c-sel"><span class="sr-only">Selected</span></th>
      {@render head('name', 'Name', 'c-name')}
      <th class="c-labels">Labels</th>
      {@render head('size', 'Size', 'c-size')}
      {@render head('modified', 'Modified', 'c-mod')}
      <th class="c-act"><span class="sr-only">Actions</span></th>
    </tr>
  </thead>
  <tbody>
    {#each items as n (n.id)}
      {const loc = $derived(locate?.(n) ?? null)}
      {const isSel = $derived(selected.has(n.id))}
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
      <tr
        data-testid="node-row"
        data-name={n.name}
        data-kind={n.kind}
        data-selected={isSel}
        class={{ sel: isSel, drop: dropTarget === n.id }}
        draggable="true"
        onclick={(e) => on.click(e, n)}
        oncontextmenu={(e) => on.context(e, n)}
        ondragstart={(e) => on.dragstart(e, n)}
        ondragend={on.dragend}
        ondragover={(e) => on.dragover(e, n)}
        ondragleave={(e) => on.dragleave(e, n)}
        ondrop={(e) => on.drop(e, n)}
      >
        <td class="c-sel">
          <input
            type="checkbox"
            class="check"
            checked={isSel}
            aria-label="Select {n.name}"
            onclick={(e) => {
              const el = e.currentTarget;
              on.check(n, e.shiftKey);
              setTimeout(() => (el.checked = selected.has(n.id))); // shift-ranges may differ from the native toggle
            }}
          />
        </td>
        <td class="c-name">
          {#if n.kind === 'folder'}
            <a class="name" href={folderHref(n.id)} draggable="false">
              <FileIcon node={n} />
              <span class="text">{n.name}</span>
            </a>
          {:else}
            <a
              class="name"
              href={api.contentUrl(n.id)}
              download={n.name}
              draggable="false"
              title="Preview {n.name}"
              onclick={(e) => on.openFile(e, n)}
            >
              <FileIcon node={n} />
              <span class="text">{n.name}</span>
            </a>
          {/if}
          {#if loc}
            <a class="loc muted" href={folderHref(loc.folder)} draggable="false" data-testid="location" title="Open {loc.names.join(' / ')}">
              <Icon name="folder" size={13} /><span>{loc.names.join(' / ')}</span>
            </a>
          {/if}
          <span class="m-meta muted num">{n.kind === 'file' ? `${bytes(n.size)} · ` : ''}{when(n.updated_at)}</span>
          {#if n.labels.length}
            <div class="chips m-chips">
              {#each n.labels as id (id)}
                {const l = $derived(labels.byId.get(id))}
                {#if l}<LabelChip label={l} />{/if}
              {/each}
            </div>
          {/if}
        </td>
        <td class="c-labels">
          <div class="chips">
            {#each n.labels as id (id)}
              {const l = $derived(labels.byId.get(id))}
              {#if l}<LabelChip label={l} />{/if}
            {/each}
          </div>
        </td>
        <td class="c-size num muted">{n.kind === 'file' ? bytes(n.size) : '—'}</td>
        <td class="c-mod num muted" title={fullDate(n.updated_at)}>{when(n.updated_at)}</td>
        <td class="c-act">
          <div class="acts">{@render actions(n)}</div>
        </td>
      </tr>
    {/each}
  </tbody>
</table>

<style>
  .nodes {
    table-layout: fixed;
  }
  .c-sel {
    width: 44px;
    padding-right: 0;
  }
  .c-labels {
    width: 30%;
  }
  .c-size {
    width: 104px;
  }
  .c-mod {
    width: 128px;
  }
  .c-act {
    width: 84px;
    text-align: right;
  }
  th .sort {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin: -4px -6px;
    padding: 4px 6px;
    border: 0;
    border-radius: 6px;
    background: none;
    font: inherit;
    letter-spacing: inherit;
    text-transform: inherit;
    color: inherit;
    cursor: pointer;
  }
  th .sort:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  th .sort.on {
    color: var(--ink);
  }
  .arrow {
    opacity: 0;
    transition: opacity 0.1s;
  }
  .sort:hover .arrow,
  .sort.on .arrow {
    opacity: 1;
  }
  tbody tr {
    cursor: default;
  }
  .table tbody tr.sel {
    background: color-mix(in srgb, var(--accent) 9%, var(--surface));
  }
  .table tbody tr.sel:hover {
    background: color-mix(in srgb, var(--accent) 13%, var(--surface));
  }
  .table tbody tr.drop {
    background: var(--drop);
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .check {
    display: block;
    width: 16px;
    height: 16px;
    margin: 0 0 0 2px;
    accent-color: var(--accent);
    cursor: pointer;
    opacity: 0.45;
    transition: opacity 0.1s;
  }
  tr:hover .check,
  .check:checked,
  .check:focus-visible {
    opacity: 1;
  }
  .name {
    display: inline-flex;
    align-items: center;
    gap: 11px;
    max-width: 100%;
    text-decoration: none;
    font-weight: 560;
    color: var(--ink);
    vertical-align: middle;
  }
  .name:hover .text {
    text-decoration: underline;
    text-underline-offset: 3px;
    text-decoration-color: var(--line-strong);
  }
  .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .loc {
    display: flex;
    align-items: center;
    gap: 5px;
    width: fit-content;
    max-width: calc(100% - 41px);
    margin: 1px 0 0 41px;
    font-size: 12px;
    text-decoration: none;
  }
  .loc span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .loc:hover {
    color: var(--accent);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .acts {
    display: inline-flex;
    gap: 2px;
    opacity: 0.55;
    transition: opacity 0.12s;
  }
  tr:hover .acts,
  tr.sel .acts,
  .acts:focus-within {
    opacity: 1;
  }
  .m-chips {
    display: none;
    margin: 6px 0 0 41px;
  }
  .m-meta {
    display: none;
    font-size: 12px;
    margin: 2px 0 0 41px;
  }

  @media (max-width: 720px) {
    /* Only the name column is left: sorting moves to the toolbar menu. */
    thead {
      display: none;
    }
    .c-size,
    .c-mod,
    th.c-labels,
    td.c-labels {
      display: none;
    }
    .c-sel {
      width: 36px;
      padding-left: 12px;
    }
    .m-meta {
      display: block;
    }
    .m-chips {
      display: flex;
    }
    .acts,
    .check {
      opacity: 1;
    }
    .c-act {
      width: 76px;
    }
  }
  @media (hover: none) {
    .check,
    .acts {
      opacity: 1;
    }
  }
</style>
