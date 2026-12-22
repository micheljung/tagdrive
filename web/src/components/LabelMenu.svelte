<script lang="ts">
  import { api } from '../lib/api';
  import { LABEL_COLORS } from '../lib/format';
  import { labels, toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';

  // Checklist of the user's labels for one node; toggling assigns/unassigns immediately.
  let { node, onchange }: { node: NodeSnapshot; onchange: (n: NodeSnapshot) => void } = $props();

  let filter = $state('');
  let busy = $state(false);
  const shown = $derived(
    labels.list.filter((l) => l.name.toLowerCase().includes(filter.trim().toLowerCase())),
  );
  const exact = $derived(labels.list.some((l) => l.name.toLowerCase() === filter.trim().toLowerCase()));

  async function toggle(id: string) {
    if (busy) return;
    busy = true;
    try {
      const has = node.labels.includes(id);
      onchange(has ? await api.unassignLabel(node.id, id) : await api.assignLabel(node.id, id));
    } catch (e) {
      toasts.error(e);
    } finally {
      busy = false;
    }
  }

  async function createAndAssign() {
    const name = filter.trim();
    if (!name || busy) return;
    busy = true;
    try {
      const l = await api.createLabel(name, LABEL_COLORS[labels.list.length % LABEL_COLORS.length] ?? null);
      labels.upsert(l);
      onchange(await api.assignLabel(node.id, l.id));
      filter = '';
    } catch (e) {
      toasts.error(e);
    } finally {
      busy = false;
    }
  }
</script>

<div class="lm" aria-label="Labels for {node.name}">
  <input
    class="input sm"
    placeholder="Find or create label…"
    aria-label="Find or create label"
    bind:value={filter}
    onkeydown={(e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        if (!exact) void createAndAssign();
        else {
          const l = labels.list.find((x) => x.name.toLowerCase() === filter.trim().toLowerCase());
          if (l) void toggle(l.id);
        }
      }
    }}
  />
  <div class="list">
    {#each shown as l (l.id)}
      <button
        type="button"
        role="menuitemcheckbox"
        aria-checked={node.labels.includes(l.id)}
        disabled={busy}
        onclick={() => toggle(l.id)}
      >
        <span class={["box", { on: node.labels.includes(l.id) }]}>
          {#if node.labels.includes(l.id)}<Icon name="check" size={12} />{/if}
        </span>
        <span class="dot" style:--c={l.color ?? 'var(--muted)'}></span>
        <span class="name">{l.name}</span>
      </button>
    {/each}
    {#if filter.trim() && !exact}
      <button type="button" class="create" disabled={busy} onclick={createAndAssign}>
        <Icon name="plus" size={15} /> Create “{filter.trim()}”
      </button>
    {:else if labels.list.length === 0}
      <p class="muted hint">No labels yet — type a name to create one.</p>
    {/if}
  </div>
</div>

<style>
  .lm {
    width: 240px;
  }
  .input.sm {
    height: 32px;
    margin-bottom: 4px;
  }
  .list {
    max-height: 260px;
    overflow-y: auto;
  }
  .box {
    display: grid;
    place-items: center;
    width: 16px;
    height: 16px;
    border-radius: 4px;
    border: 1.5px solid var(--line-strong);
    flex: none;
  }
  .box.on {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .create {
    color: var(--accent);
    font-weight: 600;
  }
  .hint {
    margin: 6px 10px;
    font-size: 12.5px;
  }
</style>
