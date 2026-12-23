<script lang="ts">
  import { toasts, type Toast } from '../lib/stores.svelte';
  import Icon from './Icon.svelte';

  function act(t: Toast) {
    toasts.dismiss(t.id);
    t.action?.run();
  }
</script>

<div class="toasts" role="status" aria-live="polite">
  {#each toasts.items as t (t.id)}
    {#if t.action}
      <div class={["toast", "has-act", { error: t.kind === 'error' }]} data-testid="toast">
        <span class="txt">{t.text}</span>
        <button type="button" class="act" onclick={() => act(t)}>{t.action.label}</button>
        <button type="button" class="x" aria-label="Dismiss" onclick={() => toasts.dismiss(t.id)}>
          <Icon name="x" size={15} />
        </button>
      </div>
    {:else}
      <button type="button" class={["toast", { error: t.kind === 'error' }]} data-testid="toast" onclick={() => toasts.dismiss(t.id)}>
        {t.text}
      </button>
    {/if}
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
  .has-act {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 6px 6px 16px;
    cursor: default;
    max-width: 100%;
  }
  .txt {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .act,
  .x {
    flex: none;
    border: 0;
    background: none;
    color: inherit;
    cursor: pointer;
    border-radius: 7px;
  }
  .act {
    padding: 5px 10px;
    font-weight: 700;
    color: color-mix(in srgb, var(--accent) 55%, var(--bg));
  }
  .x {
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    opacity: 0.7;
  }
  .act:hover,
  .x:hover {
    background: color-mix(in srgb, var(--bg) 14%, transparent);
    opacity: 1;
  }
</style>
