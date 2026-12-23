<script lang="ts">
  import { untrack } from 'svelte';
  import { api, describe } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { router } from '../lib/router.svelte';
  import {
    locationOf,
    MODIFIED,
    MODIFIED_LABEL,
    modifiedAfter,
    SEARCH_TYPES,
    searchHref,
    TYPE_LABEL,
    type Ancestor,
    type SearchQuery,
  } from '../lib/search';
  import { labels, toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot, SearchPage } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import NodeList from '../components/NodeList.svelte';
  import Popover from '../components/Popover.svelte';

  // Name search over the whole drive with type / modified / label filters; results show where each item lives.
  let { query }: { query: SearchQuery } = $props();

  const PAGE = 100;

  let nodes = $state<NodeSnapshot[]>([]);
  let ancestors = $state<Map<string, Ancestor>>(new Map());
  let next = $state<string | null>(null);
  let loading = $state(false);
  let more = $state(false);
  let failed = $state<string | null>(null);
  let seq = 0;
  let ctrl: AbortController | null = null;

  /** Unknown (deleted) labels are dropped from the filter instead of failing the search. */
  const labelIds = $derived(labels.loaded ? query.labels.filter((id) => labels.byId.has(id)) : query.labels);
  const active = $derived(!!(query.q || query.type || query.modified || labelIds.length));
  const filtered = $derived(!!(query.type || query.modified || labelIds.length));

  function params(cursor: string | null, limit: number) {
    return {
      q: query.q || undefined,
      type: query.type,
      labels: labelIds,
      modified_after: modifiedAfter(query.modified),
      sort: query.sort,
      cursor,
      limit,
    };
  }

  function addAncestors(page: SearchPage, base: Map<string, Ancestor>): Map<string, Ancestor> {
    const m = new Map(base);
    for (const a of page.ancestors) m.set(a.id, a);
    return m;
  }

  /** `quiet`: live refresh — refetch as many items as are shown, keep the list on screen. Every call supersedes
   * the previous one (its response is dropped). */
  async function load(quiet = false) {
    if (quiet && loading) quiet = false;
    const mine = ++seq;
    ctrl?.abort();
    const c = (ctrl = new AbortController());
    more = false;
    if (!active) {
      nodes = [];
      next = null;
      loading = false;
      failed = null;
      return;
    }
    if (!quiet) {
      loading = true;
      failed = null;
      next = null; // an old cursor must never page into a new query
    }
    try {
      const limit = quiet ? Math.min(1000, Math.max(PAGE, nodes.length)) : PAGE;
      const page = await api.search(params(null, limit), c.signal);
      if (mine !== seq) return;
      nodes = page.items;
      next = page.next;
      ancestors = addAncestors(page, new Map());
      failed = null;
    } catch (e) {
      if (mine !== seq || (e instanceof DOMException && e.name === 'AbortError')) return;
      if (!quiet) {
        // Rows of the previous query would pass for results of this one.
        failed = describe(e);
        nodes = [];
        next = null;
      }
    } finally {
      if (mine === seq) loading = false;
    }
  }

  async function loadMore() {
    if (!next || more || loading) return;
    const mine = seq;
    more = true;
    try {
      const page = await api.search(params(next, PAGE), ctrl?.signal);
      if (mine !== seq) return;
      const have = new Set(nodes.map((n) => n.id));
      nodes = [...nodes, ...page.items.filter((n) => !have.has(n.id))];
      next = page.next;
      ancestors = addAncestors(page, ancestors);
    } catch (e) {
      if (mine === seq && !(e instanceof DOMException && e.name === 'AbortError')) toasts.error(e);
    } finally {
      if (mine === seq) more = false;
    }
  }

  const key = $derived(JSON.stringify([query.q, query.type, query.modified, query.sort, labelIds]));
  $effect(() => {
    void key;
    untrack(() => void load());
  });
  $effect(() => () => ctrl?.abort());

  let lastLive = live.version;
  $effect(() => {
    const v = live.version;
    if (v !== lastLive) {
      lastLive = v;
      untrack(() => void load(true));
    }
  });

  const reload = () => void load(true);

  function set(patch: Partial<SearchQuery>) {
    router.go(searchHref({ ...query, labels: labelIds, ...patch }), true);
  }

  function toggleLabel(id: string) {
    set({ labels: labelIds.includes(id) ? labelIds.filter((x) => x !== id) : [...labelIds, id] });
  }

  const locate = (n: NodeSnapshot) => locationOf(n.parent_id, ancestors);
  const labelText = $derived(
    labelIds.length === 0
      ? 'Labels'
      : labelIds.length === 1
        ? (labels.byId.get(labelIds[0]!)?.name ?? 'Label')
        : `${labelIds.length} labels`,
  );
</script>

<div class="page-head">
  <h1>{query.q ? `Results for “${query.q}”` : 'Search'}</h1>
</div>

<div class="filters" role="group" aria-label="Filters">
  <Popover align="left">
    {#snippet trigger({ toggle, open })}
      <button type="button" class={["fchip", { on: query.type }]} aria-expanded={open} onclick={toggle} data-testid="filter-type">
        <Icon name="file" size={15} />{query.type ? TYPE_LABEL[query.type] : 'Type'}<Icon name="down" size={14} />
      </button>
    {/snippet}
    {#snippet children({ close })}
      <button type="button" role="menuitemradio" aria-checked={!query.type} onclick={() => (close(), set({ type: null }))}>
        <span class="tick">{#if !query.type}<Icon name="check" size={15} />{/if}</span>Any type
      </button>
      <hr />
      {#each SEARCH_TYPES as t (t)}
        <button type="button" role="menuitemradio" aria-checked={query.type === t} onclick={() => (close(), set({ type: t }))}>
          <span class="tick">{#if query.type === t}<Icon name="check" size={15} />{/if}</span>{TYPE_LABEL[t]}
        </button>
      {/each}
    {/snippet}
  </Popover>

  <Popover align="left">
    {#snippet trigger({ toggle, open })}
      <button type="button" class={["fchip", { on: query.modified }]} aria-expanded={open} onclick={toggle} data-testid="filter-modified">
        <Icon name="clock" size={15} />{query.modified ? MODIFIED_LABEL[query.modified] : 'Modified'}<Icon name="down" size={14} />
      </button>
    {/snippet}
    {#snippet children({ close })}
      <button type="button" role="menuitemradio" aria-checked={!query.modified} onclick={() => (close(), set({ modified: null }))}>
        <span class="tick">{#if !query.modified}<Icon name="check" size={15} />{/if}</span>Any time
      </button>
      <hr />
      {#each MODIFIED as m (m)}
        <button type="button" role="menuitemradio" aria-checked={query.modified === m} onclick={() => (close(), set({ modified: m }))}>
          <span class="tick">{#if query.modified === m}<Icon name="check" size={15} />{/if}</span>{MODIFIED_LABEL[m]}
        </button>
      {/each}
    {/snippet}
  </Popover>

  <Popover align="left">
    {#snippet trigger({ toggle, open })}
      <button type="button" class={["fchip", { on: labelIds.length }]} aria-expanded={open} onclick={toggle} data-testid="filter-labels">
        <Icon name="tag" size={15} />{labelText}<Icon name="down" size={14} />
      </button>
    {/snippet}
    {#snippet children()}
      {#each labels.list as l (l.id)}
        <button type="button" role="menuitemcheckbox" aria-checked={labelIds.includes(l.id)} onclick={() => toggleLabel(l.id)}>
          <span class="tick">{#if labelIds.includes(l.id)}<Icon name="check" size={15} />{/if}</span>
          <span class="dot" style:--c={l.color ?? 'var(--muted)'}></span>
          <span class="lname">{l.name}</span>
        </button>
      {:else}
        <p class="muted nolabels">No labels yet</p>
      {/each}
    {/snippet}
  </Popover>

  {#if filtered}
    <button type="button" class="btn sm ghost" onclick={() => set({ type: null, modified: null, labels: [] })}>Clear filters</button>
  {/if}
</div>

<div class="card">
  {#if !active}
    <div class="empty">
      <Icon name="search" size={28} />
      <strong>Search your drive</strong>
      Type a name in the search box, or pick a filter.
    </div>
  {:else if failed}
    <div class="empty"><Icon name="alert" size={28} /><strong>Search failed</strong>{failed}</div>
  {:else if loading && nodes.length === 0}
    <div class="empty">Searching…</div>
  {:else}
    <NodeList
      bind:nodes
      {reload}
      {locate}
      order={{ key: query.sort, set: (k) => set({ sort: k }) }}
    >
      {#snippet empty()}
        <div class="empty" data-testid="no-results">
          <Icon name="search" size={28} />
          <strong>No results</strong>
          {query.q ? `Nothing matches “${query.q}”` : 'Nothing matches'}{filtered ? ' with these filters' : ''}.
        </div>
      {/snippet}
    </NodeList>
    {#if next}
      <div class="more">
        <button type="button" class="btn" onclick={loadMore} disabled={more || loading}>{more ? 'Loading…' : 'Load more'}</button>
      </div>
    {/if}
  {/if}
</div>

<style>
  .page-head h1 {
    overflow-wrap: anywhere;
  }
  .filters {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin: -4px 0 16px;
  }
  .fchip {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    height: 32px;
    padding: 0 10px 0 12px;
    border-radius: 99px;
    border: 1px solid var(--line-strong);
    background: var(--surface);
    color: var(--ink-2);
    font-weight: 560;
    cursor: pointer;
    max-width: 220px;
    white-space: nowrap;
  }
  .fchip:hover {
    border-color: var(--muted);
    color: var(--ink);
  }
  .fchip.on {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
    color: var(--accent);
  }
  .tick {
    display: grid;
    place-items: center;
    width: 16px;
    flex: none;
    color: var(--accent);
  }
  .lname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .nolabels {
    margin: 6px 10px;
    font-size: 13px;
  }
  .more {
    display: flex;
    justify-content: center;
    padding: 14px;
    border-top: 1px solid var(--line);
  }
</style>
