<script lang="ts">
  import type { Snippet } from 'svelte';
  import { api } from '../lib/api';
  import { canDropOn, dnd, DND_TYPE, isNodeDrag } from '../lib/dnd.svelte';
  import { overlayOpen, shortcutFor } from '../lib/keys';
  import { onControl, type ItemHandlers, type Locate } from '../lib/listing';
  import { downloadFiles, itemsText, moveNodes, trashNodes } from '../lib/ops';
  import { prefs } from '../lib/prefs.svelte';
  import { folderHref, router } from '../lib/router.svelte';
  import * as S from '../lib/selection';
  import { foldersFirst, nextSort, sortNodes, type SortKey } from '../lib/sort';
  import { toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import ContextMenu from './ContextMenu.svelte';
  import FolderPicker from './FolderPicker.svelte';
  import Icon from './Icon.svelte';
  import LabelMenu from './LabelMenu.svelte';
  import Modal from './Modal.svelte';
  import NodeGrid from './NodeGrid.svelte';
  import NodeMenuItems from './NodeMenuItems.svelte';
  import NodeTable from './NodeTable.svelte';
  import Popover from './Popover.svelte';
  import PreviewModal from './PreviewModal.svelte';
  import SelectionBar from './SelectionBar.svelte';

  // Listing shared by Drive, labels, search and recent: list/grid, sorting, selection + bulk actions, preview,
  // context menu, keyboard shortcuts and drag-to-move. Renderings live in NodeTable / NodeGrid.
  let {
    nodes = $bindable(),
    reload,
    empty,
    locate,
    order,
  }: {
    nodes: NodeSnapshot[];
    reload: () => void;
    empty?: Snippet;
    /** Shows each item's folder (search results). */
    locate?: Locate;
    /** Server-ordered results (search): keep their order; `set` switches the server sort. */
    order?: { key: 'name' | 'modified'; set?: (k: 'name' | 'modified') => void };
  } = $props();

  const SORT_LABEL: Record<SortKey, string> = { name: 'Name', size: 'Size', modified: 'Modified' };

  // On-screen order: client sort (folders first already), or the server's order — split into folders then files in
  // the grid, which shows them as two sections. Selection ranges and preview prev/next follow it.
  const sorted = $derived(
    order ? (prefs.view === 'grid' ? foldersFirst(nodes) : nodes) : sortNodes(nodes, prefs.sort),
  );
  const ids = $derived(sorted.map((n) => n.id));
  const files = $derived(sorted.filter((n) => n.kind === 'file'));
  const sortSpec = $derived(order ? { key: order.key, dir: order.key === 'name' ? 'asc' : 'desc' } as const : prefs.sort);
  const sortable = $derived<ReadonlySet<SortKey>>(
    order ? new Set(order.set ? ['name', 'modified'] : []) : new Set(['name', 'size', 'modified']),
  );

  let sel = $state<S.Selection>(S.EMPTY);
  const selected = $derived(sorted.filter((n) => sel.ids.has(n.id)));
  const all = $derived(S.allState(sel, ids));

  // Items that disappeared (trashed, moved, filtered out) leave the selection.
  $effect(() => {
    const next = S.prune(sel, ids);
    if (next !== sel) sel = next;
  });

  let renaming = $state<NodeSnapshot | null>(null);
  let renameOpen = $state(false);
  let newName = $state('');
  let moving = $state<NodeSnapshot[]>([]);
  let moveOpen = $state(false);
  let previewOpen = $state(false);
  let previewId = $state<string | null>(null);
  let ctx = $state<{ x: number; y: number } | null>(null);
  let ctxNode = $state<NodeSnapshot | null>(null);
  let dropTarget = $state<string | null>(null);

  function replace(n: NodeSnapshot) {
    nodes = nodes.map((x) => (x.id === n.id ? n : x));
  }

  function setSort(k: SortKey) {
    if (order) order.set?.(k === 'modified' ? 'modified' : 'name');
    else prefs.sort = nextSort(prefs.sort, k);
  }

  function open(n: NodeSnapshot) {
    if (n.kind === 'folder') router.go(folderHref(n.id));
    else {
      previewId = n.id;
      previewOpen = true;
    }
  }

  function startRename(n: NodeSnapshot) {
    renaming = n;
    newName = n.name;
    renameOpen = true;
  }

  async function doRename(e: Event) {
    e.preventDefault();
    const n = renaming;
    const name = newName.trim();
    if (!n || !name || name === n.name) {
      renameOpen = false;
      return;
    }
    try {
      replace(await api.updateNode(n, { name }));
      renameOpen = false;
      reload();
    } catch (err) {
      toasts.error(err);
    }
  }

  function startMove(list: NodeSnapshot[]) {
    moving = list;
    moveOpen = true;
  }

  /** One bulk operation at a time: a double click or a second Delete must not repeat it (and toast errors). */
  let busy = false;
  async function exclusive(fn: () => Promise<unknown>) {
    if (busy) return;
    busy = true;
    try {
      await fn();
    } finally {
      busy = false;
    }
  }

  function doMove(list: NodeSnapshot[], dest: NodeSnapshot) {
    return exclusive(() => moveNodes(list, dest, reload));
  }

  function doTrash(list: NodeSnapshot[]) {
    if (list.length === 0) return;
    return exclusive(async () => {
      const done = await trashNodes(list, reload);
      nodes = nodes.filter((x) => !done.has(x.id));
    });
  }

  // --- Selection & pointer ---------------------------------------------------------------------------------------

  const on: ItemHandlers = {
    click(e, n) {
      if (onControl(e)) return;
      sel = S.click(sel, ids, n.id, { toggle: e.ctrlKey || e.metaKey, range: e.shiftKey });
      if (e.shiftKey) window.getSelection()?.removeAllRanges();
    },
    check(n, range) {
      sel = S.click(sel, ids, n.id, { toggle: true, range });
    },
    openFile(e, n) {
      if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return; // browser default: download
      e.preventDefault();
      open(n);
    },
    context(e, n) {
      if ((e.target as Element | null)?.closest?.('input, [role="menu"]')) return;
      e.preventDefault();
      if (!sel.ids.has(n.id)) sel = S.click(sel, ids, n.id, { toggle: false, range: false });
      ctxNode = n;
      ctx = { x: e.clientX, y: e.clientY };
    },
    dragstart(e, n) {
      const list = sel.ids.has(n.id) ? selected : [n];
      dnd.nodes = list;
      const dt = e.dataTransfer;
      if (!dt) return;
      dt.effectAllowed = 'move';
      dt.setData(DND_TYPE, list.map((x) => x.id).join(','));
      // A labelled ghost ("3 items") instead of a screenshot of the row.
      const ghost = document.createElement('div');
      ghost.className = 'drag-ghost';
      ghost.textContent = list.length === 1 ? list[0]!.name : `${list.length} items`;
      document.body.append(ghost);
      dt.setDragImage(ghost, 14, 14);
      setTimeout(() => ghost.remove(), 0);
    },
    dragend() {
      dnd.nodes = null;
      dropTarget = null;
    },
    dragover(e, n) {
      if (n.kind !== 'folder' || !isNodeDrag(e) || !canDropOn(n)) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
      dropTarget = n.id;
    },
    dragleave(e, n) {
      const to = e.relatedTarget as Node | null;
      if (dropTarget === n.id && !(to && (e.currentTarget as Node).contains(to))) dropTarget = null;
    },
    drop(e, n) {
      if (n.kind !== 'folder' || !isNodeDrag(e) || !canDropOn(n)) return;
      e.preventDefault();
      e.stopPropagation();
      const list = dnd.nodes ?? [];
      dnd.nodes = null;
      dropTarget = null;
      void doMove(list, n);
    },
  };

  // --- Keyboard ----------------------------------------------------------------------------------------------------

  function onkey(e: KeyboardEvent) {
    if (sorted.length === 0) return;
    const s = shortcutFor(e, overlayOpen());
    const one = selected.length === 1 ? selected[0]! : null;
    switch (s) {
      case 'selectAll':
        e.preventDefault();
        sel = S.selectAll(ids);
        break;
      case 'clear':
        if (sel.ids.size) sel = S.EMPTY;
        break;
      case 'trash':
        if (selected.length) {
          e.preventDefault();
          void doTrash(selected);
        }
        break;
      case 'rename':
        if (one) {
          e.preventDefault();
          startRename(one);
        }
        break;
      case 'open':
        if (one) {
          e.preventDefault();
          open(one);
        }
        break;
    }
  }
</script>

<svelte:window onkeydown={onkey} />

{#snippet actions(n: NodeSnapshot)}
  <Popover>
    {#snippet trigger({ toggle, open })}
      <button
        type="button"
        class="btn ghost icon sm"
        aria-label="Labels for {n.name}"
        aria-expanded={open}
        title="Labels"
        onclick={toggle}><Icon name="tag" size={16} /></button
      >
    {/snippet}
    {#snippet children()}
      <LabelMenu nodes={[n]} onchange={replace} />
    {/snippet}
  </Popover>
  <Popover>
    {#snippet trigger({ toggle, open })}
      <button type="button" class="btn ghost icon sm" aria-label="Actions for {n.name}" aria-expanded={open} onclick={toggle}>
        <Icon name="more" size={18} />
      </button>
    {/snippet}
    {#snippet children({ close })}
      <NodeMenuItems
        node={n}
        {close}
        onpreview={open}
        onrename={startRename}
        onmove={(x) => startMove([x])}
        ontrash={(x) => doTrash([x])}
      />
    {/snippet}
  </Popover>
{/snippet}

{#if nodes.length === 0}
  {@render empty?.()}
{:else}
  <div class={["bar", { selecting: selected.length > 0 }]}>
    <input
      type="checkbox"
      class="all"
      aria-label="Select all"
      data-testid="select-all"
      checked={all === 'all'}
      {@attach (el: HTMLInputElement) => {
        el.indeterminate = all === 'some';
      }}
      onclick={(e) => {
        const el = e.currentTarget;
        sel = all === 'all' ? S.EMPTY : S.selectAll(ids);
        setTimeout(() => (el.checked = all === 'all'));
      }}
    />
    {#if selected.length}
      <SelectionBar
        {selected}
        onmove={() => startMove(selected)}
        onlabel={replace}
        ondownload={() => downloadFiles(selected)}
        ontrash={() => doTrash(selected)}
        onclear={() => (sel = S.EMPTY)}
      />
    {:else}
      <span class="count muted num">{sorted.length} item{sorted.length === 1 ? '' : 's'}</span>
      <span class="grow"></span>
      {#if sortable.size}
        <Popover class={prefs.view === 'grid' ? 'sortmenu always' : 'sortmenu'}>
          {#snippet trigger({ toggle, open })}
            <button type="button" class="btn sm ghost" aria-expanded={open} onclick={toggle} aria-label="Sort by">
              <Icon name={sortSpec.dir === 'desc' ? 'downArrow' : 'up'} size={15} />{SORT_LABEL[sortSpec.key]}
            </button>
          {/snippet}
          {#snippet children({ close })}
            {#each ['name', 'size', 'modified'] as const as k (k)}
              {#if sortable.has(k)}
                <button type="button" role="menuitemradio" aria-checked={sortSpec.key === k} onclick={() => (close(), setSort(k))}>
                  <span class="tick">{#if sortSpec.key === k}<Icon name="check" size={15} />{/if}</span>
                  {SORT_LABEL[k]}
                  {#if sortSpec.key === k}<span class="dir muted">{sortSpec.dir === 'asc' ? (k === 'name' ? 'A–Z' : k === 'size' ? 'Smallest' : 'Oldest') : k === 'name' ? 'Z–A' : k === 'size' ? 'Largest' : 'Newest'}</span>{/if}
                </button>
              {/if}
            {/each}
          {/snippet}
        </Popover>
      {/if}
      <div class="seg" role="group" aria-label="Layout">
        <button type="button" aria-pressed={prefs.view === 'list'} aria-label="List view" title="List" onclick={() => (prefs.view = 'list')}>
          <Icon name="list" size={16} />
        </button>
        <button type="button" aria-pressed={prefs.view === 'grid'} aria-label="Grid view" title="Grid" onclick={() => (prefs.view = 'grid')}>
          <Icon name="grid" size={16} />
        </button>
      </div>
    {/if}
  </div>

  {#if prefs.view === 'grid'}
    <NodeGrid items={sorted} selected={sel.ids} {dropTarget} {locate} {on} {actions} />
  {:else}
    <NodeTable items={sorted} selected={sel.ids} {dropTarget} sort={sortSpec} {sortable} onsort={setSort} {locate} {on} {actions} />
  {/if}
{/if}

<ContextMenu bind:at={ctx}>
  {#snippet children({ close })}
    {#if ctxNode}
      <NodeMenuItems
        node={ctxNode}
        {close}
        onpreview={open}
        onrename={startRename}
        onmove={(x) => startMove([x])}
        ontrash={(x) => doTrash([x])}
      />
    {/if}
  {/snippet}
</ContextMenu>

<Modal bind:open={renameOpen} title="Rename">
  <form id="rename-form" onsubmit={doRename}>
    <label class="field">
      <span>Name</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input
        class="input"
        bind:value={newName}
        autofocus
        aria-label="New name"
        onfocus={(e) => {
          // Select the base name (without the extension), like file managers do.
          const dot = newName.lastIndexOf('.');
          e.currentTarget.setSelectionRange(0, renaming?.kind === 'file' && dot > 0 ? dot : newName.length);
        }}
      />
    </label>
  </form>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (renameOpen = false)}>Cancel</button>
    <button type="submit" form="rename-form" class="btn primary">Rename</button>
  {/snippet}
</Modal>

<FolderPicker bind:open={moveOpen} {moving} onpick={(dest) => doMove(moving, dest)} />
<PreviewModal bind:open={previewOpen} bind:current={previewId} {files} />

<style>
  .bar {
    position: sticky;
    top: var(--header);
    z-index: 6;
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 48px;
    padding: 6px 10px 6px 16px;
    border-bottom: 1px solid var(--line);
    border-radius: var(--radius) var(--radius) 0 0;
    background: var(--surface);
  }
  .bar.selecting {
    background: color-mix(in srgb, var(--accent) 6%, var(--surface));
  }
  .all {
    width: 16px;
    height: 16px;
    margin: 0 4px 0 2px;
    accent-color: var(--accent);
    cursor: pointer;
    flex: none;
  }
  .count {
    font-size: 13px;
    white-space: nowrap;
  }
  .grow {
    flex: 1;
  }
  .bar :global(.sortmenu:not(.always)) {
    display: none;
  }
  .tick {
    display: grid;
    place-items: center;
    width: 16px;
    color: var(--accent);
  }
  .dir {
    margin-left: auto;
    font-size: 12px;
  }
  .seg {
    display: inline-flex;
    padding: 2px;
    border-radius: 8px;
    background: var(--sunken);
    border: 1px solid var(--line);
  }
  .seg button {
    display: grid;
    place-items: center;
    width: 32px;
    height: 26px;
    border: 0;
    border-radius: 6px;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .seg button:hover {
    color: var(--ink);
  }
  .seg button[aria-pressed='true'] {
    background: var(--surface);
    color: var(--ink);
    box-shadow: var(--shadow-1);
  }
  @media (max-width: 720px) {
    .bar {
      padding-left: 12px;
    }
    .bar :global(.sortmenu:not(.always)) {
      display: inline-block;
    }
  }
</style>
