<script lang="ts">
  import { api } from '../../lib/api';
  import { actionText, userName } from '../../lib/admin';
  import { bytes, fullDate, ratio, when } from '../../lib/format';
  import { toasts } from '../../lib/stores.svelte';
  import type { AdminOverview } from '../../lib/types';

  let data = $state<AdminOverview | null>(null);
  let failed = $state(false);

  async function load() {
    failed = false;
    try {
      data = await api.adminOverview();
    } catch (e) {
      failed = true;
      toasts.error(e);
    }
  }
  $effect(() => void load());
</script>

<div class="page-head"><h1>Overview</h1></div>

{#if failed}
  <div class="card empty">
    <strong>Could not load</strong>
    <button type="button" class="btn" onclick={load}>Retry</button>
  </div>
{:else if !data}
  <div class="card empty">Loading…</div>
{:else}
  <div class="tiles">
    <div class="card tile" data-testid="stat-users">
      <span class="k">Users</span>
      <b>{data.users.toLocaleString()}</b>
      <span class="muted">+{data.users_new} in 24 h</span>
    </div>
    <div class="card tile" data-testid="stat-files">
      <span class="k">Files</span>
      <b>{data.files.toLocaleString()}</b>
      <span class="muted">+{data.files_new} in 24 h</span>
    </div>
    <div class="card tile" data-testid="stat-stored">
      <span class="k">Storage used</span>
      <b>{bytes(data.stored_bytes)}</b>
      <span class="muted">after deduplication</span>
    </div>
    <div class="card tile" data-testid="stat-disk">
      <span class="k">Disk free</span>
      {#if data.disk}
        {const r = $derived(ratio(data.disk.total_bytes - data.disk.free_bytes, data.disk.total_bytes))}
        <b>{bytes(data.disk.free_bytes)}</b>
        <div class={['bar', { warn: r >= 0.8 && r < 0.95, full: r >= 0.95 }]}><i style:width="{r * 100}%"></i></div>
        <span class="muted">of {bytes(data.disk.total_bytes)}</span>
      {:else}
        <b>—</b>
        <span class="muted">not available</span>
      {/if}
    </div>
  </div>

  <section class="card">
    <h2>Recent activity</h2>
    {#if data.activity.length}
      <ul>
        {#each data.activity as a, i (i)}
          <li data-testid="activity-row">
            <div class="what"><b>{userName(a.user)}</b> {actionText(a)}</div>
            <time class="muted num" title={fullDate(a.at)}>{when(a.at)}</time>
          </li>
        {/each}
      </ul>
    {:else}
      <div class="empty">No activity yet.</div>
    {/if}
  </section>
{/if}

<style>
  .tiles {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 12px;
    margin-bottom: 12px;
  }
  .tile {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 14px;
    min-width: 0;
  }
  .tile .k {
    font-size: 13px;
    color: var(--ink-2);
  }
  .tile b {
    font-size: 26px;
    line-height: 1.15;
    overflow-wrap: anywhere;
  }
  .tile .muted {
    font-size: 12px;
  }
  h2 {
    font-size: 15px;
    margin: 0;
    padding: 14px 14px 6px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 12px;
    padding: 9px 14px;
    border-top: 1px solid var(--line);
  }
  .what {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  time {
    flex: none;
    font-size: 12px;
  }
  @media (max-width: 860px) {
    .tiles {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
</style>
