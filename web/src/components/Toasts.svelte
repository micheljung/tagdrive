<script lang="ts">
  import { toasts } from '../lib/stores.svelte';
</script>

<div class="toasts" role="status" aria-live="polite">
  {#each toasts.items as t (t.id)}
    <button type="button" class={["toast", { error: t.kind === 'error' }]} onclick={() => toasts.dismiss(t.id)}>
      {t.text}
    </button>
  {/each}
</div>

<style>
  .toasts {
    position: fixed;
    left: 50%;
    bottom: 24px;
    transform: translateX(-50%);
    z-index: 60;
    display: grid;
    gap: 8px;
    justify-items: center;
    pointer-events: none;
    width: min(440px, calc(100vw - 32px));
  }
  .toast {
    pointer-events: auto;
    border: 0;
    padding: 10px 16px;
    border-radius: 10px;
    background: var(--ink);
    color: var(--bg);
    font-weight: 540;
    box-shadow: var(--shadow-2);
    animation: rise 0.18s ease-out;
    cursor: pointer;
    text-align: left;
  }
  .toast.error {
    background: var(--danger);
    color: #fff;
  }
</style>
