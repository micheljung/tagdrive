<script lang="ts">
  import { api } from '../lib/api';
  import { fullDate, when } from '../lib/format';
  import { toasts } from '../lib/stores.svelte';
  import type { CreatedToken, TokenInfo } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';

  let tokens = $state<TokenInfo[]>([]);
  let loading = $state(true);
  let createOpen = $state(false);
  let name = $state('');
  let days = $state(90);
  let created = $state<CreatedToken | null>(null);
  let copied = $state(false);
  let revoking = $state<TokenInfo | null>(null);
  let revokeOpen = $state(false);

  async function load() {
    loading = true;
    try {
      tokens = await api.tokens();
    } catch (e) {
      toasts.error(e);
    } finally {
      loading = false;
    }
  }
  $effect(() => {
    void load();
  });

  async function create(e: Event) {
    e.preventDefault();
    if (!name.trim()) return;
    try {
      created = await api.createToken(name.trim(), days);
      createOpen = false;
      name = '';
      copied = false;
      await load();
    } catch (err) {
      toasts.error(err);
    }
  }

  async function copy() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created.token);
      copied = true;
    } catch {
      toasts.push('Copy failed — select the token and copy it manually', 'error');
    }
  }

  async function revoke() {
    const t = revoking;
    revokeOpen = false;
    if (!t) return;
    try {
      await api.revokeToken(t.id);
      toasts.push(`Token “${t.name}” revoked`);
      await load();
    } catch (e) {
      toasts.error(e);
    }
  }

  const now = Date.now();
  function tokenState(t: TokenInfo): 'revoked' | 'expired' | 'active' {
    if (t.revoked_at) return 'revoked';
    if (t.expires_at && t.expires_at < now) return 'expired';
    return 'active';
  }
</script>

<div class="page-head">
  <h1>Access tokens</h1>
  <span class="spacer"></span>
  <button type="button" class="btn primary" onclick={() => (createOpen = true)}><Icon name="plus" size={16} /> New token</button>
</div>
<p class="muted note">
  Personal access tokens let the <code>tagdrive-cli</code> and other clients use your drive. They cannot change
  tokens or use admin functions.
</p>

{#if created}
  <div class="card secret" role="alert">
    <div class="sh"><Icon name="key" size={18} /><b>Copy your new token now — it won’t be shown again.</b></div>
    <div class="row">
      <code data-testid="token-secret">{created.token}</code>
      <button type="button" class="btn" onclick={copy}><Icon name={copied ? 'check' : 'copy'} size={16} /> {copied ? 'Copied' : 'Copy'}</button>
      <button type="button" class="btn ghost icon" aria-label="Dismiss" onclick={() => (created = null)}><Icon name="x" size={16} /></button>
    </div>
    <p class="muted hint">Use it with <code>tagdrive-cli login --token &lt;token&gt;</code></p>
  </div>
{/if}

<div class="card">
  {#if loading && tokens.length === 0}
    <div class="empty">Loading…</div>
  {:else if tokens.length === 0}
    <div class="empty"><Icon name="key" size={28} /><strong>No tokens yet</strong>Create one to connect the CLI.</div>
  {:else}
    <table class="table">
      <thead><tr><th>Name</th><th>Token</th><th class="h">Created</th><th class="h">Last used</th><th class="h">Expires</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
      <tbody>
        {#each tokens as t (t.id)}
          {const st = $derived(tokenState(t))}
          <tr data-testid="token-row" data-name={t.name} class={{ dim: st !== 'active' }}>
            <td><b>{t.name}</b> {#if st !== 'active'}<span class="badge">{st}</span>{/if}</td>
            <td><code class="muted">{t.prefix}…</code></td>
            <td class="h num muted" title={fullDate(t.created_at)}>{when(t.created_at)}</td>
            <td class="h num muted">{t.last_used_at ? when(t.last_used_at) : 'Never'}</td>
            <td class="h num muted">{t.expires_at ? when(t.expires_at) : 'Never'}</td>
            <td class="r">
              {#if st === 'active'}
                <button type="button" class="btn sm danger" onclick={() => ((revoking = t), (revokeOpen = true))}>Revoke</button>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</div>

<Modal bind:open={createOpen} title="New access token">
  <form id="token-form" onsubmit={create}>
    <label class="field">
      <span>Name</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={name} placeholder="e.g. laptop CLI" maxlength="100" autofocus aria-label="Token name" />
    </label>
    <label class="field">
      <span>Expires after</span>
      <select class="input" bind:value={days} aria-label="Expiry">
        <option value={7}>7 days</option>
        <option value={30}>30 days</option>
        <option value={90}>90 days</option>
        <option value={365}>1 year</option>
      </select>
    </label>
  </form>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (createOpen = false)}>Cancel</button>
    <button type="submit" form="token-form" class="btn primary" disabled={!name.trim()}>Create token</button>
  {/snippet}
</Modal>

<Modal bind:open={revokeOpen} title="Revoke token?">
  <p>Clients using “{revoking?.name}” will stop working immediately.</p>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (revokeOpen = false)}>Cancel</button>
    <button type="button" class="btn danger solid" onclick={revoke}>Revoke</button>
  {/snippet}
</Modal>

<style>
  .note {
    margin: -8px 0 16px;
    font-size: 13px;
    max-width: 70ch;
  }
  code {
    font-family: var(--mono);
    font-size: 12.5px;
  }
  .secret {
    padding: 14px 16px;
    margin-bottom: 16px;
    border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
    background: color-mix(in srgb, var(--accent-soft) 60%, var(--surface));
    animation: rise 0.2s ease-out;
  }
  .sh {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--accent);
    margin-bottom: 10px;
  }
  .sh b {
    color: var(--ink);
  }
  .row {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .row code {
    flex: 1;
    min-width: 0;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--surface);
    border: 1px solid var(--line);
    overflow-wrap: anywhere;
    user-select: all;
  }
  .hint {
    margin: 10px 0 0;
    font-size: 12.5px;
  }
  .badge {
    margin-left: 6px;
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding: 1px 6px;
    border-radius: 4px;
    background: var(--sunken);
    color: var(--muted);
  }
  .dim td {
    opacity: 0.7;
  }
  .r {
    text-align: right;
  }
  @media (max-width: 720px) {
    .h {
      display: none;
    }
  }
</style>
