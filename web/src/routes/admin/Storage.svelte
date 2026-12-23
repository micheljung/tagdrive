<script lang="ts">
  import { api } from '../../lib/api';
  import { CATEGORY, userName } from '../../lib/admin';
  import { bytes, ratio } from '../../lib/format';
  import { toasts } from '../../lib/stores.svelte';
  import type { AdminOverview, AdminUserView } from '../../lib/types';
  import Icon from '../../components/Icon.svelte';

  let data = $state<AdminOverview | null>(null);
  let users = $state<AdminUserView[]>([]);
  let failed = $state(false);

  async function load() {
    failed = false;
    try {
      const [o, u] = await Promise.all([api.adminOverview(), api.adminUsers()]);
      users = [...u].sort((a, b) => b.used_bytes - a.used_bytes);
      data = o;
    } catch (e) {
      failed = true;
      toasts.error(e);
    }
  }
  $effect(() => void load());

  const disk = $derived.by(() => {
    const d = data?.disk;
    if (!data || !d) return null;
    const own = Math.min(data.stored_bytes, d.used_bytes);
    return { ...d, own, other: d.used_bytes - own };
  });
</script>

<div class="page-head"><h1>Storage</h1></div>

{#if failed}
  <div class="card empty">
    <strong>Could not load</strong>
    <button type="button" class="btn" onclick={load}>Retry</button>
  </div>
{:else if !data}
  <div class="card empty">Loading…</div>
{:else}
  {#if disk}
    <section class="card" data-testid="disk">
      <h2>{bytes(disk.used_bytes)} of {bytes(disk.total_bytes)} disk used</h2>
      <div class="stack" aria-hidden="true">
        <i class="own" style:flex-grow={disk.own} hidden={!disk.own} title="TagDrive: {bytes(disk.own)}"></i>
        <i class="c-other" style:flex-grow={disk.other} hidden={!disk.other} title="Other data: {bytes(disk.other)}"></i>
        <i class="free" style:flex-grow={disk.free_bytes} hidden={!disk.free_bytes} title="Free: {bytes(disk.free_bytes)}"></i>
      </div>
      <ul class="legend">
        <li><i class="dot own"></i>TagDrive <b>{bytes(disk.own)}</b></li>
        <li><i class="dot c-other"></i>Other data <b>{bytes(disk.other)}</b></li>
        <li><i class="dot free"></i>Free <b>{bytes(disk.free_bytes)}</b></li>
      </ul>
    </section>
  {/if}

  <section class="card" data-testid="by-type">
    <h2>By file type</h2>
    {#if data.categories.length}
      <div class="stack" aria-hidden="true">
        {#each data.categories as c (c.category)}
          <i class="c-{c.category}" style:flex-grow={c.bytes} hidden={!c.bytes} title="{CATEGORY[c.category].label}: {bytes(c.bytes)}"></i>
        {/each}
      </div>
      <ul class="legend">
        {#each data.categories as c (c.category)}
          <li data-category={c.category}>
            <i class="dot c-{c.category}"></i>{CATEGORY[c.category].label} <b>{bytes(c.bytes)}</b>
            <span class="muted">· {c.files.toLocaleString()}</span>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted">No files yet.</p>
    {/if}
  </section>

  <section class="card" data-testid="reclaimable">
    <h2>Trash and old versions</h2>
    <dl>
      <dt>In trash ({data.trashed_files.toLocaleString()} file{data.trashed_files === 1 ? '' : 's'})</dt>
      <dd>{bytes(data.trashed_bytes)}</dd>
      <dt>Old file versions</dt>
      <dd>{bytes(data.version_bytes)}</dd>
    </dl>
    <p class="muted small">Sizes before deduplication, so removing them may free less disk space.</p>
  </section>

  <section class="card">
    <h2>Storage by user</h2>
    <ul class="rows">
      {#each users as u (u.id)}
        {const r = $derived(ratio(u.used_bytes, u.quota_bytes))}
        <li data-testid="storage-user">
          <div class="line">
            <span class="name">{userName(u)}</span>
            <span class="muted num">{bytes(u.used_bytes)} of {bytes(u.quota_bytes)}</span>
          </div>
          <div class={['bar', { warn: r >= 0.8 && r < 0.95, full: r >= 0.95 }]}><i style:width="{r * 100}%"></i></div>
        </li>
      {/each}
    </ul>
  </section>

  <section class="card">
    <h2>Large files</h2>
    {#if data.largest.length}
      <ul class="rows">
        {#each data.largest as f (f.id)}
          <li class="file" data-testid="large-file">
            <Icon name={CATEGORY[f.category].icon} />
            <div class="ft">
              <div class="name" title={f.name}>{f.name ?? (f.extension ? `${f.extension.toUpperCase()} file` : 'File')}</div>
              <div class="muted small">{userName(f.owner)}{f.name === null ? ' · name private' : ''}</div>
            </div>
            <span class="num">{bytes(f.size)}</span>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="muted">No files yet.</p>
    {/if}
  </section>
{/if}

<style>
  section {
    padding: 14px;
    margin-bottom: 12px;
    /* Validated categorical steps; "other" stays neutral. */
    --c-video: #2a78d6;
    --c-image: #1baf7a;
    --c-document: #eda100;
    --c-audio: #008300;
    --c-archive: #4a3aa7;
  }
  @media (prefers-color-scheme: dark) {
    section {
      --c-video: #3987e5;
      --c-image: #199e70;
      --c-document: #c98500;
      --c-audio: #008300;
      --c-archive: #9085e9;
    }
  }
  h2 {
    font-size: 15px;
    margin: 0 0 10px;
  }
  p {
    margin: 0;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .stack {
    display: flex;
    gap: 2px;
    height: 12px;
    border-radius: 4px;
    overflow: hidden;
    margin-bottom: 10px;
  }
  .stack i[hidden] {
    display: none;
  }
  .stack i {
    flex-basis: 0;
    min-width: 2px;
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 18px;
    font-size: 13px;
  }
  .dot {
    display: inline-block;
    width: 10px;
    height: 10px;
    border-radius: 3px;
    margin-right: 6px;
  }
  .own {
    background: var(--accent);
  }
  .free {
    background: var(--sunken);
    box-shadow: inset 0 0 0 1px var(--line);
  }
  .c-video {
    background: var(--c-video);
  }
  .c-image {
    background: var(--c-image);
  }
  .c-document {
    background: var(--c-document);
  }
  .c-audio {
    background: var(--c-audio);
  }
  .c-archive {
    background: var(--c-archive);
  }
  .c-other {
    background: var(--muted);
  }
  dl {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 6px 12px;
    margin: 0 0 8px;
  }
  dd {
    margin: 0;
    font-weight: 600;
  }
  .small {
    font-size: 12px;
  }
  .rows li {
    padding: 9px 0;
    border-top: 1px solid var(--line);
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 2px 12px;
    margin-bottom: 6px;
  }
  .name {
    min-width: 0;
    overflow-wrap: anywhere;
    font-weight: 600;
  }
  .rows li.file {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .ft {
    flex: 1;
    min-width: 0;
  }
  .file .num {
    flex: none;
  }
</style>
