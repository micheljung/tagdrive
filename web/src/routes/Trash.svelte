<script lang="ts">
  import { untrack } from 'svelte';
  import { api } from '../lib/api';
  import { bytes, fullDate, when } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { session, toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';

  let items = $state<NodeSnapshot[]>([]);
  let loading = $state(true);
  let confirmEmpty = $state(false);
  let purging = $state<NodeSnapshot | null>(null);
  let purgeOpen = $state(false);

  let seq = 0;

  async function load(quiet = false) {
    if (quiet && loading) quiet = false; // taking over a normal load: keep its loading/error handling
    const mine = ++seq;
    if (!quiet) loading = true;
    try {
      const out = await api.trash();
      if (mine === seq) items = out;
    } catch (e) {
      if (mine === seq && !quiet) toasts.error(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }
  $effect(() => {
    void load();
  });

  // A load started before a local mutation would bring the mutated item back.
  function discardLoads() {
    seq++;
    loading = false;
  }

  let lastLive = live.version;
  $effect(() => {
    const v = live.version;
    if (v !== lastLive) {
      lastLive = v;
      untrack(() => void load(true));
    }
  });

  async function restore(n: NodeSnapshot) {
    try {
      const r = await api.restore(n.id);
      discardLoads();
      items = items.filter((x) => x.id !== n.id);
      toasts.push(r.name !== n.name ? `Restored as “${r.name}”` : `“${n.name}” restored`);
    } catch (e) {
      toasts.error(e);
    }
  }

  async function purge() {
    const n = purging;
    purgeOpen = false;
    if (!n) return;
    try {
      await api.purge(n.id);
      discardLoads();
      items = items.filter((x) => x.id !== n.id);
      toasts.push(`“${n.name}” deleted forever`);
      void session.refresh();
    } catch (e) {
      toasts.error(e);
    }
  }

  async function empty() {
    confirmEmpty = false;
    try {
      const r = await api.emptyTrash();
      discardLoads();
      items = [];
      toasts.push(`Trash emptied (${r.deleted} item${r.deleted === 1 ? '' : 's'})`);
      void session.refresh();
    } catch (e) {
      toasts.error(e);
    }
  }
</script>

<div class="page-head">
  <h1>Trash</h1>
  <span class="spacer"></span>
  <button type="button" class="btn danger" disabled={items.length === 0} onclick={() => (confirmEmpty = true)}>
    <Icon name="trash" size={16} /> Empty trash
  </button>
</div>
<p class="muted note">Items in the trash still count towards your storage and are deleted automatically after the retention period.</p>

<div class="card">
  {#if loading && items.length === 0}
    <div class="empty">Loading…</div>
  {:else if items.length === 0}
    <div class="empty"><Icon name="trash" size={28} /><strong>Trash is empty</strong>Deleted files and folders show up here.</div>
  {:else}
    <table class="table">
      <thead>
        <tr><th>Name</th><th class="c-size">Size</th><th class="c-when">Deleted</th><th class="c-act"><span class="sr-only">Actions</span></th></tr>
      </thead>
      <tbody>
        {#each items as n (n.id)}
          <tr data-testid="trash-row" data-name={n.name}>
            <td>
              <span class="name">
                <Icon name={n.kind === 'folder' ? 'folder' : 'file'} size={18} />
                <span class="text">{n.name}</span>
              </span>
            </td>
            <td class="c-size num muted">{n.kind === 'file' ? bytes(n.size) : '—'}</td>
            <td class="c-when num muted" title={fullDate(n.trashed_at)}>{when(n.trashed_at)}</td>
            <td class="c-act">
              <button type="button" class="btn sm" onclick={() => restore(n)} aria-label="Restore {n.name}">
                <Icon name="restore" size={15} /> <span class="lbl">Restore</span>
              </button>
              <button type="button" class="btn sm ghost danger" aria-label="Delete {n.name} forever"
                onclick={() => ((purging = n), (purgeOpen = true))}>
                <Icon name="x" size={15} /> <span class="lbl">Delete forever</span>
              </button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</div>

<Modal bind:open={confirmEmpty} title="Empty trash?">
  <p>All {items.length} item{items.length === 1 ? '' : 's'} in the trash will be deleted permanently. This cannot be undone.</p>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (confirmEmpty = false)}>Cancel</button>
    <button type="button" class="btn danger solid" onclick={empty}>Empty trash</button>
  {/snippet}
</Modal>

<Modal bind:open={purgeOpen} title="Delete forever?">
  <p>“{purging?.name}”{purging?.kind === 'folder' ? ' and everything inside it' : ''} will be deleted permanently.</p>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (purgeOpen = false)}>Cancel</button>
    <button type="button" class="btn danger solid" onclick={purge}>Delete forever</button>
  {/snippet}
</Modal>

<style>
  .note {
    margin: -8px 0 16px;
    font-size: 13px;
  }
  .table {
    table-layout: fixed;
  }
  .c-size {
    width: 96px;
  }
  .c-when {
    width: 120px;
  }
  .c-act {
    width: 260px;
    text-align: right;
    white-space: nowrap;
  }
  .name {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    max-width: 100%;
    color: var(--ink-2);
    font-weight: 560;
  }
  .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  @media (max-width: 720px) {
    .c-size,
    .c-when {
      display: none;
    }
    .c-act {
      width: 92px;
    }
    .lbl {
      display: none;
    }
  }
</style>
