<script lang="ts">
  import { bytes } from '../lib/format';
  import { uploads } from '../lib/stores.svelte';
  import Icon from './Icon.svelte';

  let collapsed = $state(false);
  const total = $derived(uploads.items.length);
  const done = $derived(uploads.items.filter((i) => i.view.phase === 'done').length);
  const LABEL: Record<string, string> = {
    queued: 'Waiting…',
    uploading: '',
    retrying: 'Connection lost — resuming…',
    processing: 'Finishing…',
    done: 'Uploaded',
    cancelled: 'Cancelled',
  };
</script>

{#if total > 0}
  <section class="panel" aria-label="Uploads" data-testid="upload-panel">
    <header>
      <strong>{uploads.active ? `Uploading ${total - done} of ${total}` : `${done} of ${total} uploaded`}</strong>
      <button type="button" class="btn ghost icon sm" aria-label={collapsed ? 'Expand' : 'Collapse'} onclick={() => (collapsed = !collapsed)}>
        <Icon name="down" size={16} class={collapsed ? 'flip' : ''} />
      </button>
      {#if !uploads.active}
        <button type="button" class="btn ghost icon sm" aria-label="Close uploads" onclick={() => uploads.clearFinished()}>
          <Icon name="x" size={16} />
        </button>
      {/if}
    </header>
    {#if !collapsed}
      <ul>
        {#each uploads.items as it (it.key)}
          {const pct = $derived(it.view.size ? Math.floor((it.view.sent / it.view.size) * 100) : 100)}
          <li data-testid="upload-item" data-phase={it.view.phase} data-name={it.view.name}>
            <div class="row">
              <span class="fname">{it.view.name}</span>
              {#if it.view.phase === 'done'}
                <span class="ok"><Icon name="check" size={16} /></span>
              {:else if it.view.phase === 'error'}
                <span class="bad"><Icon name="alert" size={16} /></span>
              {:else if it.view.phase !== 'cancelled'}
                <button type="button" class="btn ghost icon sm" aria-label="Cancel upload of {it.view.name}" onclick={() => it.upload.cancel()}>
                  <Icon name="x" size={14} />
                </button>
              {/if}
            </div>
            <div class={["bar", { full: it.view.phase === 'error' }]}>
              <i style:width="{it.view.phase === 'error' ? 100 : pct}%"></i>
            </div>
            <div class="sub num">
              {#if it.view.phase === 'error'}
                <span class="err">{it.view.error}</span>
              {:else}
                <span>{LABEL[it.view.phase] || `${bytes(it.view.sent)} of ${bytes(it.view.size)}`}</span>
                <span class="pct" data-testid="upload-pct">{pct}%</span>
              {/if}
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}

<style>
  .panel {
    position: fixed;
    right: 20px;
    bottom: 20px;
    z-index: 50;
    width: min(360px, calc(100vw - 32px));
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 14px;
    box-shadow: var(--shadow-2);
    animation: rise 0.22s cubic-bezier(0.2, 0.8, 0.2, 1);
    overflow: hidden;
  }
  header {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 10px 10px 10px 16px;
    background: var(--raised);
    border-bottom: 1px solid var(--line);
  }
  header strong {
    flex: 1;
    font-size: 13.5px;
  }
  header :global(.flip) {
    transform: rotate(180deg);
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 6px 0;
    max-height: 300px;
    overflow-y: auto;
  }
  li {
    padding: 8px 16px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 28px;
  }
  .fname {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 560;
  }
  .ok {
    color: var(--accent);
  }
  .bad,
  .err {
    color: var(--danger);
  }
  .bar {
    margin: 4px 0 5px;
  }
  .sub {
    display: flex;
    justify-content: space-between;
    font-size: 12px;
    color: var(--muted);
  }
  @media (max-width: 520px) {
    .panel {
      right: 16px;
      bottom: 16px;
    }
  }
</style>
