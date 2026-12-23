<script lang="ts">
  import { tick, type Snippet } from 'svelte';

  // Right-click menu at the pointer, kept inside the viewport. Closes on outside click, Escape, scroll or resize.
  let {
    at = $bindable(null),
    children,
  }: { at?: { x: number; y: number } | null; children: Snippet<[{ close: () => void }]> } = $props();

  let el: HTMLElement | undefined = $state();
  let pos = $state({ x: 0, y: 0 });
  const close = () => (at = null);

  $effect(() => {
    const p = at;
    if (!p) return;
    pos = { x: p.x, y: p.y };
    void tick().then(() => {
      if (!el) return;
      const r = el.getBoundingClientRect();
      pos = {
        x: Math.max(8, Math.min(p.x, window.innerWidth - r.width - 8)),
        y: Math.max(8, p.y + r.height > window.innerHeight - 8 ? p.y - r.height : p.y),
      };
      el.querySelector<HTMLElement>('button, a')?.focus();
    });
  });
</script>

<svelte:window
  onpointerdown={(e) => {
    if (at && el && !el.contains(e.target as Node)) close();
  }}
  onkeydown={(e) => {
    if (at && e.key === 'Escape') {
      e.preventDefault();
      close();
    }
  }}
  onscroll={() => at && close()}
  onresize={() => at && close()}
/>

{#if at}
  <div class="menu ctx" role="menu" tabindex="-1" bind:this={el} style:left="{pos.x}px" style:top="{pos.y}px" data-testid="context-menu">
    {@render children({ close })}
  </div>
{/if}

<style>
  .ctx {
    position: fixed;
    z-index: 45;
  }
</style>
