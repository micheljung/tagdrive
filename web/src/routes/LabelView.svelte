<script lang="ts">
  import { untrack } from 'svelte';
  import { api } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { labelsHref, router } from '../lib/router.svelte';
  import { labels } from '../lib/stores.svelte';
  import type { LabelSnapshot, NodeSnapshot } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import LabelEditor from '../components/LabelEditor.svelte';
  import NodeList from '../components/NodeList.svelte';

  // Virtual folder: every live file/folder carrying all (or any) of the selected labels.
  let { ids, mode }: { ids: string[]; mode: 'all' | 'any' } = $props();

  let nodes = $state<NodeSnapshot[]>([]);
  let loading = $state(false);
  let failed = $state<string | null>(null);
  let editorOpen = $state(false);
  let editing = $state<LabelSnapshot | null>(null);
  let seq = 0;

  const selected = $derived(ids.filter((id) => labels.byId.has(id)));

  async function load(sel: string[], m: 'all' | 'any', quiet = false) {
    if (quiet && loading) quiet = false; // taking over a normal load: keep its loading/error handling
    const mine = ++seq;
    if (sel.length === 0) {
      nodes = [];
      return;
    }
    if (!quiet) {
      loading = true;
      failed = null;
    }
    try {
      const out = await api.labelView(sel, m);
      if (mine === seq) {
        nodes = out;
        failed = null;
      }
    } catch (e) {
      if (mine === seq && !quiet) failed = e instanceof Error ? e.message : String(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  // `selected` gets a new identity on every labels write; key the load on its contents.
  const key = $derived(`${mode}:${selected.join(',')}`);
  $effect(() => {
    void key;
    if (labels.loaded) untrack(() => void load(selected, mode));
  });

  function toggle(id: string) {
    const next = selected.includes(id) ? selected.filter((x) => x !== id) : [...selected, id];
    router.go(labelsHref(next, mode), true);
  }

  function edit(l: LabelSnapshot | null) {
    editing = l;
    editorOpen = true;
  }

  // A node that lost a selected label (mode all) disappears from the view: reload after label edits.
  const reload = () => void load(selected, mode);

  let lastLive = live.version;
  $effect(() => {
    const v = live.version;
    if (v !== lastLive) {
      lastLive = v;
      untrack(() => void load(selected, mode, true));
    }
  });
</script>

<div class="page-head">
  <h1>Labels</h1>
  <span class="spacer"></span>
  <div class="seg" role="group" aria-label="Match mode">
    <button type="button" aria-pressed={mode === 'all'} onclick={() => router.go(labelsHref(selected, 'all'), true)}>
      Match all
    </button>
    <button type="button" aria-pressed={mode === 'any'} onclick={() => router.go(labelsHref(selected, 'any'), true)}>
      Match any
    </button>
  </div>
  <button type="button" class="btn" onclick={() => edit(null)}><Icon name="plus" size={16} /> New label</button>
</div>

<div class="pills" role="group" aria-label="Select labels">
  {#each labels.list as l (l.id)}
    <span class={["pill", { on: selected.includes(l.id) }]} style:--c={l.color ?? 'var(--muted)'}>
      <button type="button" class="sel" aria-pressed={selected.includes(l.id)} onclick={() => toggle(l.id)}>
        <span class="dot"></span>{l.name}
      </button>
      <button type="button" class="edit" aria-label="Edit label {l.name}" title="Edit" onclick={() => edit(l)}>
        <Icon name="edit" size={13} />
      </button>
    </span>
  {:else}
    {#if labels.loaded}
      <p class="muted">You have no labels yet. Create one, then tag files from the <Icon name="tag" size={14} class="inline" /> button.</p>
    {/if}
  {/each}
</div>

<div class="card">
  {#if selected.length === 0}
    <div class="empty">
      <Icon name="tag" size={28} />
      <strong>Pick one or more labels</strong>
      Files and folders carrying {mode === 'all' ? 'all' : 'any'} of the selected labels appear here — wherever they live.
    </div>
  {:else if failed}
    <div class="empty"><strong>Couldn’t load this view</strong>{failed}</div>
  {:else if loading && nodes.length === 0}
    <div class="empty">Loading…</div>
  {:else}
    <NodeList bind:nodes {reload}>
      {#snippet empty()}
        <div class="empty"><strong>Nothing here</strong>No items carry {selected.length > 1 ? (mode === 'all' ? 'all of these labels' : 'any of these labels') : 'this label'}.</div>
      {/snippet}
    </NodeList>
  {/if}
</div>

<LabelEditor
  bind:open={editorOpen}
  label={editing}
  ondeleted={(id) => router.go(labelsHref(selected.filter((x) => x !== id), mode), true)}
/>

<style>
  .seg {
    display: inline-flex;
    padding: 3px;
    border-radius: 9px;
    background: var(--sunken);
    border: 1px solid var(--line);
  }
  .seg button {
    border: 0;
    background: none;
    padding: 5px 12px;
    border-radius: 6px;
    font-weight: 560;
    color: var(--muted);
    cursor: pointer;
  }
  .seg button[aria-pressed='true'] {
    background: var(--surface);
    color: var(--ink);
    box-shadow: var(--shadow-1);
  }
  .pills {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin-bottom: 16px;
  }
  .pill {
    --c: var(--muted);
    display: inline-flex;
    align-items: center;
    border-radius: 99px;
    border: 1px solid var(--line-strong);
    background: var(--surface);
    overflow: hidden;
    transition:
      background 0.12s,
      border-color 0.12s;
  }
  .pill.on {
    background: color-mix(in srgb, var(--c) 16%, var(--surface));
    border-color: color-mix(in srgb, var(--c) 55%, transparent);
  }
  .pill button {
    border: 0;
    background: none;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
  }
  .sel {
    gap: 7px;
    padding: 6px 4px 6px 12px;
    font-weight: 580;
  }
  .sel .dot {
    background: var(--c);
  }
  .edit {
    padding: 6px 10px 6px 6px;
    color: var(--muted);
  }
  .edit:hover {
    color: var(--ink);
  }
  :global(.inline) {
    display: inline !important;
    vertical-align: -2px;
  }
</style>
