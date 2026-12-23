<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    open = $bindable(false),
    title,
    children,
    actions,
    tools,
    onclose,
    wide = false,
    xl = false,
  }: {
    open?: boolean;
    title: string;
    children: Snippet;
    actions?: Snippet;
    /** Buttons at the right end of the header. */
    tools?: Snippet;
    onclose?: () => void;
    wide?: boolean;
    /** Near full-viewport (previews). */
    xl?: boolean;
  } = $props();

  let dlg: HTMLDialogElement | undefined = $state();

  $effect(() => {
    if (!dlg) return;
    if (open && !dlg.open) dlg.showModal();
    else if (!open && dlg.open) dlg.close();
  });
</script>

<dialog
  bind:this={dlg}
  class={["modal", { wide, xl }]}
  aria-label={title}
  onclose={() => {
    open = false;
    onclose?.();
  }}
  onclick={(e) => {
    if (e.target === dlg) open = false;
  }}
>
  {#if open}
    <header>
      <span class="title">{title}</span>
      {#if tools}<div class="tools">{@render tools()}</div>{/if}
    </header>
    <div class="body">{@render children()}</div>
    {#if actions}<footer>{@render actions()}</footer>{/if}
  {/if}
</dialog>

<style>
  dialog.wide {
    width: min(560px, calc(100vw - 32px));
  }
  dialog.xl {
    width: min(1100px, calc(100vw - 32px));
    max-height: calc(100vh - 32px);
  }
  header {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tools {
    display: flex;
    align-items: center;
    gap: 4px;
    margin: -6px -8px -6px 0;
    font-size: 14px;
    font-weight: 500;
  }
</style>
