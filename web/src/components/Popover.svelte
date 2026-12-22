<script lang="ts">
  import type { Snippet } from 'svelte';

  // Anchored menu: closes on outside click and Escape. Renders the trigger and, when open, the panel.
  let {
    open = $bindable(false),
    trigger,
    children,
    align = 'right',
    class: cls = '',
  }: {
    open?: boolean;
    trigger: Snippet<[{ toggle: () => void; open: boolean }]>;
    children: Snippet<[{ close: () => void }]>;
    align?: 'left' | 'right';
    class?: string;
  } = $props();

  let root: HTMLElement | undefined = $state();
  let up = $state(false);
  const close = () => (open = false);
  const toggle = () => {
    if (!open && root) {
      // Open upwards when the anchor sits in the lower part of the viewport.
      up = root.getBoundingClientRect().bottom > window.innerHeight * 0.62;
    }
    open = !open;
  };
</script>

<svelte:window
  onclick={(e) => {
    if (open && root && !root.contains(e.target as Node)) open = false;
  }}
  onkeydown={(e) => {
    if (open && e.key === 'Escape') open = false;
  }}
/>

<div class="pop {cls}" bind:this={root}>
  {@render trigger({ toggle, open })}
  {#if open}
    <div class={["menu", { left: align === 'left', up }]} role="menu">
      {@render children({ close })}
    </div>
  {/if}
</div>

<style>
  .pop {
    position: relative;
    display: inline-block;
  }
  .menu {
    top: calc(100% + 4px);
    right: 0;
  }
  .menu.left {
    right: auto;
    left: 0;
  }
  .menu.up {
    top: auto;
    bottom: calc(100% + 4px);
  }
</style>
