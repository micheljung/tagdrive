<script lang="ts">
  import type { Snippet } from 'svelte';
  import { api } from '../lib/api';
  import { hasThumbnail } from '../lib/filekind';
  import { bytes, fullDate, when } from '../lib/format';
  import type { ItemHandlers, Locate } from '../lib/listing';
  import { folderHref } from '../lib/router.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import FileIcon from './FileIcon.svelte';
  import Icon from './Icon.svelte';

  // Grid rendering of NodeList: compact folder tiles, then file cards with a thumbnail (small images) or icon.
  let {
    items,
    selected,
    dropTarget,
    locate,
    on,
    actions,
  }: {
    items: NodeSnapshot[];
    selected: ReadonlySet<string>;
    dropTarget: string | null;
    locate?: Locate;
    on: ItemHandlers;
    actions: Snippet<[NodeSnapshot]>;
  } = $props();

  const folders = $derived(items.filter((n) => n.kind === 'folder'));
  const files = $derived(items.filter((n) => n.kind === 'file'));
  /** Thumbnails that failed to load (not an image after all, or unsupported): show the icon. */
  let broken = $state<Record<string, boolean>>({});
</script>

{#snippet check(n: NodeSnapshot)}
  <input
    type="checkbox"
    class="check"
    checked={selected.has(n.id)}
    aria-label="Select {n.name}"
    onclick={(e) => {
      const el = e.currentTarget;
      on.check(n, e.shiftKey);
      setTimeout(() => (el.checked = selected.has(n.id))); // shift-ranges may differ from the native toggle
    }}
  />
{/snippet}

{#snippet tile(n: NodeSnapshot)}
  {const loc = $derived(locate?.(n) ?? null)}
  {const isSel = $derived(selected.has(n.id))}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    class={["tile", n.kind, { sel: isSel, drop: dropTarget === n.id }]}
    data-testid="node-row"
    data-name={n.name}
    data-kind={n.kind}
    data-selected={isSel}
    draggable="true"
    onclick={(e) => on.click(e, n)}
    oncontextmenu={(e) => on.context(e, n)}
    ondragstart={(e) => on.dragstart(e, n)}
    ondragend={on.dragend}
    ondragover={(e) => on.dragover(e, n)}
    ondragleave={(e) => on.dragleave(e, n)}
    ondrop={(e) => on.drop(e, n)}
  >
    {#if n.kind === 'file'}
      <div class="thumb">
        {#if hasThumbnail(n) && !broken[n.id]}
          <img
            src={api.contentUrl(n.id)}
            alt=""
            loading="lazy"
            decoding="async"
            draggable="false"
            onerror={() => (broken = { ...broken, [n.id]: true })}
          />
        {:else}
          <FileIcon node={n} size={34} box={68} />
        {/if}
        {@render check(n)}
      </div>
    {:else}
      {@render check(n)}
    {/if}
    <div class="foot">
      <FileIcon node={n} size={16} box={26} />
      <div class="meta">
        {#if n.kind === 'folder'}
          <a class="name" href={folderHref(n.id)} draggable="false" title={n.name}>{n.name}</a>
        {:else}
          <a
            class="name"
            href={api.contentUrl(n.id)}
            download={n.name}
            draggable="false"
            title="Preview {n.name}"
            onclick={(e) => on.openFile(e, n)}>{n.name}</a
          >
          <span class="sub muted num" title={fullDate(n.updated_at)}>{bytes(n.size)} · {when(n.updated_at)}</span>
        {/if}
        {#if loc}
          <a class="loc muted" href={folderHref(loc.folder)} draggable="false" data-testid="location">
            <Icon name="folder" size={12} /><span>{loc.names.join(' / ')}</span>
          </a>
        {/if}
      </div>
      <div class="acts">{@render actions(n)}</div>
    </div>
  </div>
{/snippet}

<div class="grid-wrap" data-testid="node-grid">
  {#if folders.length}
    {#if files.length}<h2 class="sect">Folders</h2>{/if}
    <div class="grid folders">
      {#each folders as n (n.id)}{@render tile(n)}{/each}
    </div>
  {/if}
  {#if files.length}
    {#if folders.length}<h2 class="sect">Files</h2>{/if}
    <div class="grid files">
      {#each files as n (n.id)}{@render tile(n)}{/each}
    </div>
  {/if}
</div>

<style>
  .grid-wrap {
    padding: 14px;
  }
  .sect {
    margin: 4px 2px 10px;
    font-size: 12px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--muted);
  }
  .grid + .sect {
    margin-top: 20px;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(176px, 1fr));
    gap: 12px;
  }
  .tile {
    position: relative;
    display: flex;
    flex-direction: column;
    min-width: 0;
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--raised);
    transition:
      background 0.1s,
      border-color 0.1s,
      box-shadow 0.1s;
  }
  .tile:hover {
    border-color: var(--line-strong);
    box-shadow: var(--shadow-1);
  }
  .tile.sel {
    background: color-mix(in srgb, var(--accent) 10%, var(--surface));
    border-color: color-mix(in srgb, var(--accent) 55%, transparent);
  }
  .tile.drop {
    background: var(--drop);
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
  }
  .thumb {
    position: relative;
    display: grid;
    place-items: center;
    aspect-ratio: 4 / 3;
    margin: 6px 6px 0;
    border-radius: 7px;
    background: var(--sunken);
    overflow: hidden;
  }
  .thumb img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
  .check {
    position: absolute;
    top: 8px;
    left: 8px;
    z-index: 1;
    width: 17px;
    height: 17px;
    margin: 0;
    accent-color: var(--accent);
    cursor: pointer;
    opacity: 0;
    transition: opacity 0.1s;
  }
  .folder .check {
    top: 50%;
    translate: 0 -50%;
    left: 12px;
  }
  .tile:hover .check,
  .tile.sel .check,
  .check:focus-visible {
    opacity: 1;
  }
  .folder:hover .foot > :global(.fi),
  .folder.sel .foot > :global(.fi),
  .folder:has(.check:focus-visible) .foot > :global(.fi) {
    visibility: hidden;
  }
  .foot {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
    padding: 8px 10px;
  }
  .folder .foot {
    padding: 8px 10px 8px 8px;
  }
  .meta {
    flex: 1;
    min-width: 0;
    display: grid;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 580;
    text-decoration: none;
    color: var(--ink);
  }
  .name:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
    text-decoration-color: var(--line-strong);
  }
  .sub {
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .loc {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    font-size: 11.5px;
    text-decoration: none;
  }
  .loc span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .loc:hover {
    color: var(--accent);
  }
  /* Item actions float over the tile (top right of the thumbnail; right end of a folder tile) so names get the
     full width; shown on hover, selection, focus or an open menu, and always on touch screens. */
  .acts {
    position: absolute;
    top: 12px;
    right: 12px;
    z-index: 2;
    display: flex;
    gap: 2px;
    padding: 2px;
    border-radius: 9px;
    background: color-mix(in srgb, var(--surface) 94%, transparent);
    box-shadow: var(--shadow-1);
    border: 1px solid var(--line);
    opacity: 0;
    transition: opacity 0.12s;
  }
  .folder .acts {
    top: 50%;
    right: 6px;
    translate: 0 -50%;
  }
  .tile:hover .acts,
  .tile.sel .acts,
  .acts:focus-within,
  .acts:has(:global([aria-expanded='true'])) {
    opacity: 1;
  }
  @media (max-width: 520px) {
    .grid-wrap {
      padding: 10px;
    }
    .grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 8px;
    }
    .foot {
      gap: 6px;
      padding-left: 8px;
    }
  }
  @media (hover: none) {
    .check,
    .acts {
      opacity: 1;
    }
    .folder .acts {
      position: static;
      translate: none;
      box-shadow: none;
      border-color: transparent;
      background: none;
    }
  }
</style>
