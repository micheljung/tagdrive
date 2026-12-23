<script lang="ts">
  import { session } from '../lib/stores.svelte';
  import type { AdminTab } from '../lib/router.svelte';
  import Icon from '../components/Icon.svelte';
  import Overview from './admin/Overview.svelte';
  import Storage from './admin/Storage.svelte';
  import Users from './admin/Users.svelte';

  let { tab }: { tab: AdminTab } = $props();

  const TABS: { id: AdminTab; href: string; text: string }[] = [
    { id: 'overview', href: '/admin', text: 'Overview' },
    { id: 'storage', href: '/admin/storage', text: 'Storage' },
    { id: 'users', href: '/admin/users', text: 'Users' },
  ];
</script>

{#if session.me && !session.me.is_admin}
  <div class="card empty" data-testid="forbidden">
    <Icon name="shield" size={30} />
    <strong>Forbidden</strong>
    This page is only available to administrators.
  </div>
{:else if session.me}
  <nav class="tabs" aria-label="Admin sections">
    {#each TABS as t (t.id)}
      <a href={t.href} aria-current={tab === t.id ? 'page' : undefined}>{t.text}</a>
    {/each}
  </nav>
  {#if tab === 'overview'}
    <Overview />
  {:else if tab === 'storage'}
    <Storage />
  {:else}
    <Users />
  {/if}
{/if}

<style>
  .tabs {
    display: flex;
    gap: 4px;
    border-bottom: 1px solid var(--line);
    margin-bottom: 12px;
  }
  .tabs a {
    padding: 8px 14px;
    color: var(--muted);
    font-weight: 600;
    text-decoration: none;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
  }
  .tabs a[aria-current='page'] {
    color: var(--accent);
    border-bottom-color: var(--accent);
  }
</style>
