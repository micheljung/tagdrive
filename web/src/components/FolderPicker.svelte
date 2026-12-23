<script lang="ts">
  import { api } from '../lib/api';
  import { toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';

  // "Move to…" dialog: browse folders from the root and pick a destination.
  let {
    open = $bindable(false),
    moving,
    onpick,
  }: { open?: boolean; moving: NodeSnapshot[]; onpick: (folder: NodeSnapshot) => void } = $props();

  const ids = $derived(new Set(moving.map((n) => n.id)));
  const title = $derived(moving.length === 1 ? `Move “${moving[0]?.name}”` : `Move ${moving.length} items`);

  let trail = $state<NodeSnapshot[]>([]);
  let folders = $state<NodeSnapshot[]>([]);
  let loading = $state(false);
  const here = $derived(trail.at(-1) ?? null);

  async function enter(f: NodeSnapshot | null) {
    loading = true;
    try {
      const target = f ?? (await api.root());
      const idx = trail.findIndex((t) => t.id === target.id);
      trail = f === null ? [target] : idx >= 0 ? trail.slice(0, idx + 1) : [...trail, target];
      folders = (await api.children(target.id)).filter((n) => n.kind === 'folder' && !ids.has(n.id));
    } catch (e) {
      toasts.error(e);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (open) void enter(null);
  });
</script>

<Modal bind:open {title} wide>
  <nav class="crumbs" aria-label="Destination path">
    {#each trail as t, i (t.id)}
      {#if i > 0}<Icon name="chevron" size={14} />{/if}
      <button type="button" class="crumb" onclick={() => enter(t)} disabled={i === trail.length - 1}>
        {t.parent_id === null ? 'My Drive' : t.name}
      </button>
    {/each}
  </nav>
  <div class="list" aria-busy={loading}>
    {#each folders as f (f.id)}
      <button type="button" class="row" onclick={() => enter(f)}>
        <Icon name="folder" size={18} />
        <span>{f.name}</span>
        <Icon name="chevron" size={16} class="go" />
      </button>
    {:else}
      <p class="muted none">{loading ? 'Loading…' : 'No subfolders'}</p>
    {/each}
  </div>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button
      type="button"
      class="btn primary"
      disabled={!here || moving.every((n) => n.parent_id === here.id) || loading}
      onclick={() => {
        if (here) onpick(here);
        open = false;
      }}>Move here</button
    >
  {/snippet}
</Modal>

<style>
  .crumbs {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 2px;
    color: var(--muted);
    margin-bottom: 10px;
  }
  .crumb {
    border: 0;
    background: none;
    padding: 3px 6px;
    border-radius: 6px;
    cursor: pointer;
    font-weight: 560;
  }
  .crumb:hover:not(:disabled) {
    background: var(--sunken);
  }
  .crumb:disabled {
    color: var(--ink);
    cursor: default;
  }
  .list {
    border: 1px solid var(--line);
    border-radius: 10px;
    height: 260px;
    overflow-y: auto;
    padding: 4px;
    background: var(--raised);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 8px 10px;
    border: 0;
    border-radius: 7px;
    background: none;
    cursor: pointer;
    text-align: left;
    color: var(--ink-2);
  }
  .row:hover {
    background: var(--surface);
    color: var(--ink);
  }
  .row span {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .row :global(.go) {
    color: var(--muted);
  }
  .none {
    text-align: center;
    margin-top: 100px;
  }
</style>
