<script lang="ts">
  import { overlayOpen, shortcutFor } from '../lib/keys';
  import { router } from '../lib/router.svelte';
  import { clampQuery, MAX_Q_BYTES, searchHref } from '../lib/search';
  import Icon from './Icon.svelte';

  // Header search: typing (debounced) or Enter opens /search; while on /search the URL is replaced, not pushed.
  // Clearing the box goes back to My Drive. `/` focuses it from anywhere.
  const DEBOUNCE_MS = 250;

  let input: HTMLInputElement | undefined = $state();
  let value = $state('');
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** The q this box last navigated to; route changes to anything else (back button, links) overwrite the box. */
  let sent: string | null = null;

  const routeQ = $derived(router.route.name === 'search' ? router.route.query.q : null);
  $effect(() => {
    const q = routeQ;
    if (q === sent) return;
    sent = q;
    cancel();
    value = q ?? '';
  });

  // Any navigation (a link, the back button, our own commit) drops a pending debounce: it must not pull the user back
  // to /search after they went elsewhere.
  $effect(() => {
    void router.route;
    cancel();
  });

  function cancel() {
    if (timer) clearTimeout(timer);
    timer = null;
  }

  function commit() {
    cancel();
    const q = clampQuery(value.trim() ? value : '');
    const route = router.route;
    const inSearch = route.name === 'search';
    if (!q) {
      if (inSearch && route.query.q) {
        sent = null;
        router.go('/', true);
      }
      return;
    }
    if (inSearch && route.query.q === q) return;
    sent = q;
    router.go(searchHref(inSearch ? { ...route.query, q } : { q }), inSearch);
  }

  function oninput() {
    cancel();
    timer = setTimeout(commit, DEBOUNCE_MS);
  }

  function clear() {
    value = '';
    commit();
    input?.focus();
  }
</script>

<svelte:window
  onkeydown={(e) => {
    if (shortcutFor(e, overlayOpen()) !== 'search') return;
    e.preventDefault();
    input?.focus();
    input?.select();
  }}
/>

<form class="search" role="search" onsubmit={(e) => (e.preventDefault(), commit())}>
  <Icon name="search" size={18} class="lead" />
  <input
    bind:this={input}
    bind:value
    {oninput}
    onkeydown={(e) => {
      if (e.key === 'Escape') {
        if (value) {
          e.preventDefault();
          clear();
        } else input?.blur();
      }
    }}
    type="search"
    class="q"
    placeholder="Search in Drive"
    aria-label="Search in Drive"
    aria-keyshortcuts="/"
    autocomplete="off"
    spellcheck="false"
    maxlength={MAX_Q_BYTES}
    enterkeyhint="search"
    data-testid="search-input"
  />
  {#if value}
    <button type="button" class="clear" aria-label="Clear search" onclick={clear}><Icon name="x" size={16} /></button>
  {:else}
    <kbd class="hint" aria-hidden="true">/</kbd>
  {/if}
</form>

<style>
  .search {
    position: relative;
    display: flex;
    align-items: center;
    flex: 1;
    min-width: 0;
    max-width: 640px;
    height: 42px;
    border-radius: 12px;
    background: var(--sunken);
    border: 1px solid transparent;
    transition:
      background 0.12s,
      border-color 0.12s,
      box-shadow 0.12s;
  }
  .search:hover {
    border-color: var(--line);
  }
  .search:focus-within {
    background: var(--surface);
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }
  .search :global(.lead) {
    position: absolute;
    left: 13px;
    color: var(--muted);
    pointer-events: none;
  }
  .q {
    flex: 1;
    min-width: 0;
    height: 100%;
    padding: 0 8px 0 42px;
    border: 0;
    background: none;
    outline: none;
    font-size: 15px;
  }
  .q::placeholder {
    color: var(--muted);
  }
  .q::-webkit-search-cancel-button {
    display: none;
  }
  .clear {
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    margin-right: 6px;
    border: 0;
    border-radius: 8px;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .clear:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  .hint {
    display: grid;
    place-items: center;
    min-width: 22px;
    height: 22px;
    margin-right: 10px;
    padding: 0 6px;
    border-radius: 5px;
    border: 1px solid var(--line-strong);
    background: var(--surface);
    color: var(--muted);
    font: 600 12px var(--font);
  }
  .search:focus-within .hint {
    display: none;
  }
  @media (max-width: 860px) {
    .hint {
      display: none;
    }
    .search {
      height: 40px;
    }
  }
</style>
