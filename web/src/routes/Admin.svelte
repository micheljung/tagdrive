<script lang="ts">
  import { api, ApiError } from '../lib/api';
  import { bytes, parseBytes, ratio, when } from '../lib/format';
  import { session, toasts } from '../lib/stores.svelte';
  import type { AdminUserView } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';

  let users = $state<AdminUserView[]>([]);
  let loading = $state(true);
  let forbidden = $state(false);
  let editing = $state<AdminUserView | null>(null);
  let editOpen = $state(false);
  let quotaText = $state('');
  const parsed = $derived(parseBytes(quotaText));

  async function load() {
    loading = true;
    try {
      users = await api.adminUsers();
    } catch (e) {
      if (e instanceof ApiError && e.status === 403) forbidden = true;
      else toasts.error(e);
    } finally {
      loading = false;
    }
  }
  $effect(() => {
    if (session.me?.is_admin) void load();
    else if (session.me) {
      forbidden = true;
      loading = false;
    }
  });

  function replace(u: AdminUserView) {
    users = users.map((x) => (x.id === u.id ? u : x));
  }

  function edit(u: AdminUserView) {
    editing = u;
    quotaText = bytes(u.quota_bytes).replace(/\.0+ /, ' ');
    editOpen = true;
  }

  async function saveQuota(e: Event) {
    e.preventDefault();
    if (!editing || parsed === null) return;
    try {
      replace(await api.updateUser(editing.id, { quota_bytes: parsed }));
      if (editing.id === session.me?.id) void session.refresh();
      editOpen = false;
      toasts.push(`Quota for ${label(editing)} set to ${bytes(parsed)}`);
    } catch (err) {
      toasts.error(err);
    }
  }

  async function toggleDisabled(u: AdminUserView) {
    try {
      replace(await api.updateUser(u.id, { disabled: !u.disabled }));
    } catch (err) {
      toasts.error(err);
    }
  }

  function label(u: AdminUserView): string {
    return u.display_name || u.email || u.id.slice(0, 8);
  }

  const totals = $derived({
    used: users.reduce((s, u) => s + u.used_bytes, 0),
    quota: users.reduce((s, u) => s + u.quota_bytes, 0),
  });
</script>

{#if forbidden}
  <div class="card empty" data-testid="forbidden">
    <Icon name="shield" size={30} />
    <strong>Forbidden</strong>
    This page is only available to administrators.
  </div>
{:else}
  <div class="page-head">
    <h1>Users</h1>
    <span class="spacer"></span>
    {#if users.length}
      <span class="muted num summary">{users.length} user{users.length === 1 ? '' : 's'} · {bytes(totals.used)} of {bytes(totals.quota)} allotted</span>
    {/if}
  </div>
  <div class="card">
    {#if loading && users.length === 0}
      <div class="empty">Loading…</div>
    {:else}
      <table class="table">
        <thead><tr><th>User</th><th class="c-usage">Usage</th><th class="h">Last login</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>
          {#each users as u (u.id)}
            {const r = $derived(ratio(u.used_bytes, u.quota_bytes))}
            <tr data-testid="user-row" data-email={u.email ?? ''} class={{ dim: u.disabled }}>
              <td>
                <div class="who">
                  <span class="av" aria-hidden="true">{label(u).slice(0, 1).toUpperCase()}</span>
                  <div class="wt">
                    <b>{label(u)}</b>
                    {#if u.is_admin}<span class="badge admin">Admin</span>{/if}
                    {#if u.disabled}<span class="badge">Disabled</span>{/if}
                    {#if u.email && u.display_name}<div class="muted small">{u.email}</div>{/if}
                  </div>
                </div>
              </td>
              <td class="c-usage">
                <div class={["bar", { warn: r >= 0.8 && r < 0.95, full: r >= 0.95 }]}><i style:width="{r * 100}%"></i></div>
                <div class="muted small num" data-testid="user-usage">{bytes(u.used_bytes)} of {bytes(u.quota_bytes)}</div>
              </td>
              <td class="h muted num">{when(u.last_login_at)}</td>
              <td class="r">
                <button type="button" class="btn sm" onclick={() => edit(u)} aria-label="Edit quota of {label(u)}">Edit quota</button>
                {#if u.id !== session.me?.id}
                  <button type="button" class={["btn sm ghost", { danger: !u.disabled }]} onclick={() => toggleDisabled(u)}>
                    {u.disabled ? 'Enable' : 'Disable'}
                  </button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </div>
{/if}

<Modal bind:open={editOpen} title={editing ? `Quota for ${label(editing)}` : 'Quota'}>
  <form id="quota-form" onsubmit={saveQuota}>
    <label class="field">
      <span>Storage quota</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={quotaText} placeholder="e.g. 50 GB" autofocus aria-label="Quota" />
    </label>
    <p class="muted small">
      {#if parsed === null}Enter a size such as <code>500 MB</code>, <code>20 GB</code> or <code>1 TB</code>.
      {:else}= {parsed.toLocaleString()} bytes{#if editing && parsed < editing.used_bytes} — below current usage; new uploads will be rejected{/if}{/if}
    </p>
  </form>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (editOpen = false)}>Cancel</button>
    <button type="submit" form="quota-form" class="btn primary" disabled={parsed === null}>Save quota</button>
  {/snippet}
</Modal>

<style>
  .summary {
    font-size: 13px;
  }
  .c-usage {
    width: 34%;
  }
  .c-usage .bar {
    margin-bottom: 5px;
    max-width: 260px;
  }
  .who {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .av {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border-radius: 50%;
    background: var(--accent-soft);
    color: var(--accent);
    font-weight: 700;
    flex: none;
  }
  .wt {
    min-width: 0;
  }
  .small {
    font-size: 12px;
  }
  .badge {
    margin-left: 6px;
    font-size: 11px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    background: var(--sunken);
    color: var(--muted);
  }
  .badge.admin {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .dim .who {
    opacity: 0.6;
  }
  .r {
    text-align: right;
    white-space: nowrap;
  }
  code {
    font-family: var(--mono);
  }
  @media (max-width: 720px) {
    .h {
      display: none;
    }
    .r .btn.ghost {
      display: none;
    }
  }
</style>
