<script lang="ts">
  import type { NodeSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';
  import LabelMenu from './LabelMenu.svelte';
  import Popover from './Popover.svelte';

  // Bulk actions for the selected items (replaces the listing toolbar while something is selected).
  let {
    selected,
    onmove,
    onlabel,
    ondownload,
    ontrash,
    onclear,
  }: {
    selected: NodeSnapshot[];
    onmove: () => void;
    onlabel: (n: NodeSnapshot) => void;
    ondownload: () => void;
    ontrash: () => void;
    onclear: () => void;
  } = $props();

  const folders = $derived(selected.filter((n) => n.kind === 'folder').length);
</script>

<div class="selbar" role="toolbar" aria-label="Selection" data-testid="selection-bar">
  <span class="count num" data-testid="selection-count">{selected.length} selected</span>
  <span class="grow"></span>
  <button type="button" class="btn sm ghost" onclick={onmove}><Icon name="move" size={16} /><span class="t">Move</span></button>
  <Popover>
    {#snippet trigger({ toggle, open })}
      <button type="button" class="btn sm ghost" aria-expanded={open} onclick={toggle}>
        <Icon name="tag" size={16} /><span class="t">Label</span>
      </button>
    {/snippet}
    {#snippet children()}
      <LabelMenu nodes={selected} onchange={onlabel} />
    {/snippet}
  </Popover>
  <button
    type="button"
    class="btn sm ghost"
    onclick={ondownload}
    title={folders > 0 ? 'Download (folders as .zip)' : selected.length > 1 ? `Download ${selected.length} files` : 'Download'}
  >
    <Icon name="download" size={16} /><span class="t">Download</span>
  </button>
  <button type="button" class="btn sm ghost danger" onclick={ontrash}>
    <Icon name="trash" size={16} /><span class="t">Move to trash</span>
  </button>
  <span class="div" aria-hidden="true"></span>
  <button type="button" class="btn sm ghost icon" aria-label="Clear selection" title="Clear selection (Esc)" onclick={onclear}>
    <Icon name="x" size={16} />
  </button>
</div>

<style>
  .selbar {
    display: flex;
    align-items: center;
    gap: 2px;
    flex: 1;
    min-width: 0;
    animation: fade 0.12s;
  }
  .count {
    font-weight: 650;
    color: var(--accent);
    white-space: nowrap;
    margin-right: 8px;
  }
  .grow {
    flex: 1;
  }
  .div {
    width: 1px;
    height: 20px;
    margin: 0 4px;
    background: var(--line);
  }
  @media (max-width: 720px) {
    .t {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip: rect(0 0 0 0);
      white-space: nowrap;
    }
    .selbar .btn:not(.icon) {
      width: 34px;
      padding: 0;
      justify-content: center;
    }
  }
</style>
