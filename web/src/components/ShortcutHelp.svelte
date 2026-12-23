<script lang="ts">
  import { overlayOpen, shortcutFor, SHORTCUTS } from '../lib/keys';
  import Modal from './Modal.svelte';

  // `?` anywhere (outside fields and dialogs) opens the list of keyboard shortcuts.
  let { open = $bindable(false) }: { open?: boolean } = $props();
  const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
</script>

<svelte:window
  onkeydown={(e) => {
    if (shortcutFor(e, overlayOpen()) === 'help') {
      e.preventDefault();
      open = true;
    }
  }}
/>

<Modal bind:open title="Keyboard shortcuts">
  <dl class="keys">
    {#each SHORTCUTS as s (s.what)}
      <dt>
        {#each s.keys as k, i (k)}
          {#if i > 0}<span class="plus">{s.join}</span>{/if}
          <kbd>{mac && k === 'Ctrl' ? '⌘' : k}</kbd>
        {/each}
      </dt>
      <dd>{s.what}</dd>
    {/each}
  </dl>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (open = false)}>Close</button>
  {/snippet}
</Modal>

<style>
  .keys {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 10px 18px;
    align-items: center;
    margin: 0;
  }
  dt {
    display: flex;
    align-items: center;
    gap: 4px;
    justify-content: flex-end;
  }
  dd {
    margin: 0;
    color: var(--ink-2);
  }
  kbd {
    display: inline-grid;
    place-items: center;
    min-width: 26px;
    height: 24px;
    padding: 0 7px;
    border-radius: 6px;
    border: 1px solid var(--line-strong);
    border-bottom-width: 2px;
    background: var(--raised);
    font: 600 12px var(--font);
    color: var(--ink);
  }
  .plus {
    color: var(--muted);
    font-size: 12px;
  }
</style>
