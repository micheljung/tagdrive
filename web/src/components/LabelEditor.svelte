<script lang="ts">
  import { api } from '../lib/api';
  import { LABEL_COLORS } from '../lib/format';
  import { labels, toasts } from '../lib/stores.svelte';
  import type { LabelSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';

  // Create (label = null) or edit a label: name, color, delete.
  let {
    open = $bindable(false),
    label,
    ondeleted,
  }: { open?: boolean; label: LabelSnapshot | null; ondeleted?: (id: string) => void } = $props();

  let name = $state('');
  let color = $state<string | null>(LABEL_COLORS[0] ?? null);
  let confirmDelete = $state(false);
  let busy = $state(false);

  $effect(() => {
    if (open) {
      name = label?.name ?? '';
      color = label ? label.color : (LABEL_COLORS[labels.list.length % LABEL_COLORS.length] ?? null);
      confirmDelete = false;
    }
  });

  async function save(e: Event) {
    e.preventDefault();
    const n = name.trim();
    if (!n || busy) return;
    busy = true;
    try {
      const saved = label
        ? await api.updateLabel(label.id, { name: n, color })
        : await api.createLabel(n, color);
      labels.upsert(saved);
      open = false;
    } catch (err) {
      toasts.error(err);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (!label || busy) return;
    busy = true;
    try {
      await api.deleteLabel(label.id);
      labels.remove(label.id);
      ondeleted?.(label.id);
      toasts.push(`Label “${label.name}” deleted`);
      open = false;
    } catch (err) {
      toasts.error(err);
    } finally {
      busy = false;
    }
  }
</script>

<Modal bind:open title={label ? 'Edit label' : 'New label'}>
  <form id="label-form" onsubmit={save}>
    <label class="field">
      <span>Name</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={name} autofocus aria-label="Label name" maxlength="100" />
    </label>
    <div class="field">
      <span>Color</span>
      <div class="swatches" role="radiogroup" aria-label="Color">
        {#each LABEL_COLORS as c (c)}
          <button
            type="button"
            class="sw"
            role="radio"
            aria-checked={color === c}
            aria-label={c}
            style:--c={c}
            onclick={() => (color = c)}
          >
            {#if color === c}<Icon name="check" size={14} />{/if}
          </button>
        {/each}
        <button type="button" class="sw none" role="radio" aria-checked={color === null} aria-label="No color" onclick={() => (color = null)}>
          {#if color === null}<Icon name="check" size={14} />{/if}
        </button>
      </div>
    </div>
    <div class="preview">
      <span class="chip" style:--c={color ?? 'var(--muted)'}><span>{name.trim() || 'Label'}</span></span>
    </div>
  </form>
  {#snippet actions()}
    {#if label}
      {#if confirmDelete}
        <button type="button" class="btn danger solid" onclick={remove} disabled={busy}>Delete label</button>
      {:else}
        <button type="button" class="btn danger" onclick={() => (confirmDelete = true)}>Delete…</button>
      {/if}
      <span class="grow"></span>
    {/if}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="submit" form="label-form" class="btn primary" disabled={!name.trim() || busy}>
      {label ? 'Save' : 'Create label'}
    </button>
  {/snippet}
</Modal>

<style>
  .swatches {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .sw {
    --c: var(--muted);
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 8px;
    border: 0;
    background: var(--c);
    color: #fff;
    cursor: pointer;
    box-shadow: inset 0 0 0 1px rgb(0 0 0 / 12%);
  }
  .sw[aria-checked='true'] {
    box-shadow:
      0 0 0 2px var(--surface),
      0 0 0 4px var(--c);
  }
  .sw.none {
    background: var(--sunken);
    color: var(--ink);
    box-shadow: inset 0 0 0 1.5px var(--line-strong);
  }
  .preview {
    padding: 4px 0;
  }
  .grow {
    flex: 1;
  }
</style>
