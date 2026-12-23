<script lang="ts">
  import { api } from './lib/api';
  import { labelsHref, router } from './lib/router.svelte';
  import { live } from './lib/live.svelte';
  import { labels, session, toasts } from './lib/stores.svelte';
  import Icon, { type IconName } from './components/Icon.svelte';
  import Popover from './components/Popover.svelte';
  import SearchBox from './components/SearchBox.svelte';
  import ShortcutHelp from './components/ShortcutHelp.svelte';
  import Toasts from './components/Toasts.svelte';
  import UploadPanel from './components/UploadPanel.svelte';
  import UsageBar from './components/UsageBar.svelte';
  import Admin from './routes/Admin.svelte';
  import Drive from './routes/Drive.svelte';
  import LabelView from './routes/LabelView.svelte';
  import Recent from './routes/Recent.svelte';
  import Search from './routes/Search.svelte';
  import Tokens from './routes/Tokens.svelte';
  import Trash from './routes/Trash.svelte';

  let navOpen = $state(false);
  let helpOpen = $state(false);
  const route = $derived(router.route);
  const me = $derived(session.me);

  $effect(() => {
    void session.refresh();
    labels.refresh().catch((e: unknown) => toasts.error(e));
  });

  $effect(() => {
    if (me) live.start();
  });

  // Close the phone drawer on navigation; refresh usage when switching pages.
  $effect(() => {
    void route;
    navOpen = false;
  });

  async function logout() {
    try {
      await api.logout();
    } finally {
      window.location.assign('/');
    }
  }

  const who = $derived(me?.display_name || me?.email || 'Account');
  const activeLabels = $derived(route.name === 'labels' ? route.ids : []);

  type NavItem = { href: string; icon: IconName; text: string; on: boolean; test: string };
  const items = $derived<NavItem[]>([
    { href: '/', icon: 'drive', text: 'My Drive', on: route.name === 'drive', test: 'nav-drive' },
    { href: '/recent', icon: 'clock', text: 'Recent', on: route.name === 'recent', test: 'nav-recent' },
    { href: '/labels', icon: 'tag', text: 'Labels', on: route.name === 'labels', test: 'nav-labels' },
    { href: '/trash', icon: 'trash', text: 'Trash', on: route.name === 'trash', test: 'nav-trash' },
    { href: '/tokens', icon: 'key', text: 'Access tokens', on: route.name === 'tokens', test: 'nav-tokens' },
    ...(me?.is_admin
      ? [{ href: '/admin', icon: 'shield' as const, text: 'Admin', on: route.name === 'admin', test: 'nav-admin' }]
      : []),
  ]);
</script>

<div class={["shell", { "nav-open": navOpen }]}>
  <header class="top">
    <button type="button" class="btn ghost icon burger" aria-label="Menu" onclick={() => (navOpen = !navOpen)}>
      <Icon name="menu" size={20} />
    </button>
    <a class="brand" href="/" aria-label="TagDrive home">
      <svg viewBox="0 0 32 32" width="26" height="26" aria-hidden="true">
        <path d="M4 16.6V7a3 3 0 0 1 3-3h9.6L28 15.4 16.4 27Z" fill="var(--accent)" />
        <circle cx="10.5" cy="10.5" r="2.6" fill="var(--surface)" />
      </svg>
      <span class="bname">TagDrive</span>
    </a>
    <div class="top-search"><SearchBox /></div>
    {#if me}
      <div class="top-usage"><UsageBar used={me.used_bytes} quota={me.quota_bytes} /></div>
      <Popover>
        {#snippet trigger({ toggle, open })}
          <button type="button" class="user" aria-label="User menu" aria-expanded={open} onclick={toggle}>
            <span class="av">{who.slice(0, 1).toUpperCase()}</span>
            <span class="uname">{who}</span>
            <Icon name="down" size={15} />
          </button>
        {/snippet}
        {#snippet children({ close })}
          <div class="whois">
            <b>{who}</b>
            {#if me.email && me.email !== who}<span class="muted">{me.email}</span>{/if}
            {#if me.is_admin}<span class="role">Administrator</span>{/if}
          </div>
          <hr />
          <a href="/tokens" role="menuitem" onclick={close}><Icon name="key" size={16} /> Access tokens</a>
          <button type="button" role="menuitem" onclick={() => (close(), (helpOpen = true))}>
            <Icon name="keyboard" size={16} /> Keyboard shortcuts
          </button>
          <button type="button" role="menuitem" onclick={logout}><Icon name="logout" size={16} /> Sign out</button>
        {/snippet}
      </Popover>
    {/if}
  </header>

  <aside class="side" aria-label="Navigation">
    <nav>
      {#each items as it (it.href)}
        <a href={it.href} class={{ on: it.on }} aria-current={it.on ? 'page' : undefined} data-testid={it.test}>
          <Icon name={it.icon} size={18} />{it.text}
        </a>
      {/each}
    </nav>
    <div class="sect">
      <div class="sect-h">Labels</div>
      {#each labels.list as l (l.id)}
        <a
          href={labelsHref([l.id])}
          class={["lbl", { on: activeLabels.includes(l.id) }]}
          data-testid="sidebar-label"
          data-name={l.name}
        >
          <span class="dot" style:--c={l.color ?? 'var(--muted)'}></span>
          <span class="t">{l.name}</span>
        </a>
      {:else}
        <p class="muted none">{labels.loaded ? 'No labels yet' : ''}</p>
      {/each}
    </div>
    {#if me}
      <div class="side-usage"><UsageBar used={me.used_bytes} quota={me.quota_bytes} /></div>
    {/if}
  </aside>
  <button type="button" class="scrim" aria-label="Close menu" tabindex="-1" onclick={() => (navOpen = false)}></button>

  <main class="main">
    {#if route.name === 'drive'}
      {#key route.folder}<Drive folder={route.folder} />{/key}
    {:else if route.name === 'search'}
      <Search query={route.query} />
    {:else if route.name === 'recent'}
      <Recent />
    {:else if route.name === 'labels'}
      <LabelView ids={route.ids} mode={route.mode} />
    {:else if route.name === 'trash'}
      <Trash />
    {:else if route.name === 'tokens'}
      <Tokens />
    {:else if route.name === 'admin'}
      <Admin tab={route.tab} />
    {:else}
      <div class="card empty"><strong>Page not found</strong><a href="/">Back to My Drive</a></div>
    {/if}
  </main>
</div>

<UploadPanel />
<Toasts />
<ShortcutHelp bind:open={helpOpen} />

<style>
  .shell {
    display: grid;
    grid-template-columns: var(--sidebar) minmax(0, 1fr);
    grid-template-rows: var(--header) minmax(0, 1fr);
    grid-template-areas: 'top top' 'side main';
    min-height: 100%;
  }
  .top {
    grid-area: top;
    position: sticky;
    top: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 0 16px 0 18px;
    background: color-mix(in srgb, var(--bg) 88%, transparent);
    backdrop-filter: blur(10px);
    border-bottom: 1px solid var(--line);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 9px;
    text-decoration: none;
    font-weight: 750;
    font-size: 17px;
    letter-spacing: -0.02em;
  }
  .brand {
    flex: none;
  }
  .top-search {
    flex: 1;
    min-width: 0;
    display: flex;
    justify-content: center;
    padding: 0 12px 0 calc(var(--sidebar) - 18px - 132px);
  }
  .burger {
    display: none;
  }
  .top-usage {
    width: 200px;
  }
  .user {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 38px;
    padding: 0 8px 0 4px;
    border-radius: 99px;
    border: 1px solid var(--line);
    background: var(--surface);
    cursor: pointer;
  }
  .user:hover {
    border-color: var(--line-strong);
  }
  .av {
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    border-radius: 50%;
    background: var(--accent);
    color: var(--accent-ink);
    font-weight: 700;
    font-size: 13px;
  }
  .uname {
    max-width: 160px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 560;
  }
  .whois {
    display: grid;
    gap: 2px;
    padding: 8px 10px 4px;
    font-size: 13px;
  }
  .role {
    justify-self: start;
    margin-top: 4px;
    font-size: 11px;
    font-weight: 650;
    padding: 1px 7px;
    border-radius: 4px;
    background: var(--accent-soft);
    color: var(--accent);
  }
  .side {
    grid-area: side;
    position: sticky;
    top: var(--header);
    height: calc(100vh - var(--header));
    display: flex;
    flex-direction: column;
    gap: 18px;
    padding: 16px 12px;
    overflow-y: auto;
  }
  .side nav {
    display: grid;
    gap: 2px;
  }
  .side a {
    display: flex;
    align-items: center;
    gap: 11px;
    padding: 8px 12px;
    border-radius: 8px;
    text-decoration: none;
    color: var(--ink-2);
    font-weight: 560;
  }
  .side a:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  .side a.on {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .sect-h {
    padding: 0 12px 6px;
    font-size: 11.5px;
    font-weight: 650;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
  }
  .side a.lbl {
    padding: 6px 12px;
    font-weight: 520;
  }
  .side a.lbl.on {
    background: var(--sunken);
    color: var(--ink);
  }
  .lbl .t {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .none {
    margin: 0;
    padding: 0 12px;
    font-size: 13px;
  }
  .side-usage {
    display: none;
    margin-top: auto;
    padding: 12px;
  }
  .main {
    grid-area: main;
    padding: 24px 28px 96px;
    min-width: 0;
    max-width: 1280px;
  }
  .scrim {
    display: none;
  }

  @media (max-width: 1000px) {
    .top-usage {
      display: none;
    }
    .side-usage {
      display: block;
    }
  }

  @media (max-width: 860px) {
    .shell {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas: 'top' 'main';
    }
    .burger {
      display: inline-flex;
    }
    .top {
      gap: 8px;
      padding: 0 12px;
    }
    .uname {
      display: none;
    }
    .top-search {
      padding: 0 4px;
    }
    .side {
      position: fixed;
      top: var(--header);
      left: 0;
      bottom: 0;
      z-index: 35;
      width: min(280px, 84vw);
      height: auto;
      background: var(--surface);
      border-right: 1px solid var(--line);
      box-shadow: var(--shadow-2);
      transform: translateX(-105%);
      transition: transform 0.2s cubic-bezier(0.2, 0.8, 0.2, 1);
    }
    .nav-open .side {
      transform: none;
    }
    .nav-open .scrim {
      display: block;
      position: fixed;
      inset: var(--header) 0 0 0;
      z-index: 34;
      border: 0;
      background: rgb(10 14 18 / 35%);
    }
    .main {
      padding: 18px 16px 96px;
    }
  }

  @media (max-width: 520px) {
    .bname {
      display: none;
    }
    .top {
      gap: 6px;
      padding: 0 10px 0 6px;
    }
  }
</style>
