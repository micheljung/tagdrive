<script lang="ts">
  import { untrack } from 'svelte';
  import { api, ApiError } from '../lib/api';
  import { canDropOn, dnd, DND_TYPE, isNodeDrag } from '../lib/dnd.svelte';
  import { live } from '../lib/live.svelte';
  import { moveNodes } from '../lib/ops';
  import { dropHasDirectory, fromDrop, fromInput } from '../lib/tree';
  import { folderHref } from '../lib/router.svelte';
  import { toasts, uploads } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from '../components/Icon.svelte';
  import Modal from '../components/Modal.svelte';
  import NodeList from '../components/NodeList.svelte';

  let { folder }: { folder: string | null } = $props();

  let current = $state<NodeSnapshot | null>(null);
  let trail = $state<NodeSnapshot[]>([]);
  let nodes = $state<NodeSnapshot[]>([]);
  let loading = $state(true);
  let failed = $state<string | null>(null);
  let dragDepth = $state(0);
  let newOpen = $state(false);
  let newName = $state('');
  let picker: HTMLInputElement | undefined = $state();
  let folderPicker: HTMLInputElement | undefined = $state();
  let seq = 0;
  // Another client may trash this folder or an ancestor: GET still returns it, with `trashed_at` set.
  const trashed = $derived(trail.some((t) => t.trashed_at !== null) || (current?.trashed_at ?? null) !== null);

  /** `quiet`: background refetch (live refresh) — keep the shown list, no loading state. */
  async function load(id: string | null, quiet = false) {
    if (quiet && loading) quiet = false; // taking over a normal load: keep its loading/error handling
    const mine = ++seq;
    if (!quiet) {
      loading = true;
      failed = null;
    }
    try {
      const node = id ? await api.node(id) : await api.root();
      const [path, kids] = await Promise.all([id ? api.path(node.id) : Promise.resolve([node]), api.children(node.id)]);
      if (mine !== seq) return;
      current = node;
      trail = path;
      nodes = kids;
      failed = null;
    } catch (e) {
      if (mine !== seq) return;
      if (!quiet) failed = e instanceof Error ? e.message : String(e);
      else if (e instanceof ApiError && e.status === 404) failed = 'This folder no longer exists.';
    } finally {
      if (mine === seq) loading = false;
    }
  }

  const reload = () => void load(folder);

  $effect(() => {
    void load(folder);
  });

  // Refresh when an upload into this folder commits.
  let lastCommitted = uploads.committed;
  $effect(() => {
    const c = uploads.committed;
    if (c !== lastCommitted) {
      lastCommitted = c;
      reload();
    }
  });

  // Refetch quietly when the change feed reports something.
  let lastLive = live.version;
  $effect(() => {
    const v = live.version;
    if (v !== lastLive) {
      lastLive = v;
      untrack(() => void load(folder, true));
    }
  });

  async function createFolder(e: Event) {
    e.preventDefault();
    const name = newName.trim();
    if (!name || !current) return;
    const at = current;
    try {
      const f = await api.createFolder(at.id, name);
      if (current === at && !loading) {
        seq++; // an older in-flight quiet load would drop the new folder
        nodes = [...nodes, f];
      }
      newOpen = false;
      newName = '';
    } catch (err) {
      toasts.error(err);
    }
  }

  function addFiles(list: FileList | null | undefined) {
    if (!list || list.length === 0 || !current || trashed) return;
    uploads.add(Array.from(list), current.id);
  }

  function addFolder(list: FileList | null | undefined) {
    if (!list || list.length === 0 || !current || trashed) return;
    void uploads.addTree(fromInput(Array.from(list)), current.id);
  }

  function onDrop(e: DragEvent) {
    const dt = e.dataTransfer;
    if (!dt || !current || trashed) return;
    // Directories need the entries API, which is only readable during the event: decide before any await.
    // The target is fixed now: walking a big tree takes a while and the user may navigate meanwhile.
    const target = current.id;
    if (dropHasDirectory(dt)) fromDrop(dt).then((t) => uploads.addTree(t, target), (err) => toasts.error(err));
    else addFiles(dt.files);
  }

  /** OS file drags only (moving our own items must not show the upload overlay). */
  function hasFiles(e: DragEvent) {
    const types = Array.from(e.dataTransfer?.types ?? []);
    return types.includes('Files') && !types.includes(DND_TYPE);
  }

  // Breadcrumbs accept dragged items (move into that folder).
  let crumbDrop = $state<string | null>(null);
  function crumbOver(e: DragEvent, t: NodeSnapshot) {
    if (!isNodeDrag(e) || !canDropOn(t)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    crumbDrop = t.id;
  }
  function crumbDropOn(e: DragEvent, t: NodeSnapshot) {
    if (!isNodeDrag(e) || !canDropOn(t)) return;
    e.preventDefault();
    e.stopPropagation();
    const list = dnd.nodes ?? [];
    dnd.nodes = null;
    crumbDrop = null;
    void moveNodes(list, t, reload);
  }
</script>

<div
  class={["drive", { dragging: dragDepth > 0 }]}
  role="region"
  aria-label="Folder contents"
  ondragenter={(e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dragDepth++;
  }}
  ondragover={(e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
  }}
  ondragleave={() => {
    if (dragDepth > 0) dragDepth--;
  }}
  ondrop={(e) => {
    e.preventDefault();
    dragDepth = 0;
    onDrop(e);
  }}
  data-testid="dropzone"
>
  <div class="page-head">
    <nav class="crumbs" aria-label="Breadcrumb">
      {#each trail as t, i (t.id)}
        {#if i > 0}<Icon name="chevron" size={16} class="sep" />{/if}
        {#if i === trail.length - 1}
          <h1 aria-current="page">{t.parent_id === null ? 'My Drive' : t.name}</h1>
        {:else}
          <a
            href={folderHref(t.parent_id === null ? null : t.id)}
            class={{ drop: crumbDrop === t.id }}
            draggable="false"
            ondragover={(e) => crumbOver(e, t)}
            ondragleave={() => (crumbDrop = null)}
            ondrop={(e) => crumbDropOn(e, t)}>{t.parent_id === null ? 'My Drive' : t.name}</a
          >
        {/if}
      {:else}
        <h1>My Drive</h1>
      {/each}
    </nav>
    <span class="spacer"></span>
    <button type="button" class="btn" onclick={() => (newOpen = true)} disabled={!current || trashed}>
      <Icon name="folderPlus" size={17} /> New folder
    </button>
    <button type="button" class="btn primary" onclick={() => picker?.click()} disabled={!current || trashed}>
      <Icon name="upload" size={17} /> Upload
    </button>
    <button type="button" class="btn" onclick={() => folderPicker?.click()} disabled={!current || trashed}>
      <Icon name="folderPlus" size={17} /> Upload folder
    </button>
    <input
      bind:this={folderPicker}
      type="file"
      webkitdirectory
      hidden
      data-testid="folder-input"
      onchange={(e) => {
        addFolder(e.currentTarget.files);
        e.currentTarget.value = '';
      }}
    />
    <input
      bind:this={picker}
      type="file"
      multiple
      hidden
      data-testid="file-input"
      onchange={(e) => {
        addFiles(e.currentTarget.files);
        e.currentTarget.value = '';
      }}
    />
  </div>

  <div class="card list">
    {#if failed}
      <div class="empty"><Icon name="alert" size={28} /><strong>Couldn’t load this folder</strong>{failed}</div>
    {:else if trashed}
      <div class="empty" data-testid="folder-trashed">
        <Icon name="trash" size={28} /><strong>This folder is in the trash</strong><a href="/">Back to My Drive</a>
      </div>
    {:else if loading && nodes.length === 0}
      <div class="empty">Loading…</div>
    {:else}
      <NodeList bind:nodes {reload}>
        {#snippet empty()}
          <div class="empty drop-hint">
            <span class="big"><Icon name="upload" size={26} /></span>
            <strong>This folder is empty</strong>
            Drop files here, or use <em>Upload</em>.
          </div>
        {/snippet}
      </NodeList>
    {/if}
  </div>

  {#if dragDepth > 0}
    <div class="overlay" aria-hidden="true">
      <div><Icon name="upload" size={30} /><b>Drop to upload into “{current?.parent_id === null ? 'My Drive' : current?.name}”</b></div>
    </div>
  {/if}
</div>

<Modal bind:open={newOpen} title="New folder">
  <form id="new-folder" onsubmit={createFolder}>
    <label class="field">
      <span>Folder name</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={newName} placeholder="Untitled folder" autofocus aria-label="Folder name" />
    </label>
  </form>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (newOpen = false)}>Cancel</button>
    <button type="submit" form="new-folder" class="btn primary" disabled={!newName.trim()}>Create</button>
  {/snippet}
</Modal>

<style>
  .drive {
    position: relative;
    min-height: calc(100vh - var(--header) - 56px);
  }
  .crumbs {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    flex-wrap: wrap;
  }
  .crumbs a {
    font-size: 22px;
    font-weight: 600;
    letter-spacing: -0.015em;
    color: var(--muted);
    text-decoration: none;
    padding: 0 4px;
    border-radius: 6px;
  }
  .crumbs a:hover {
    color: var(--ink);
    background: var(--sunken);
  }
  .crumbs a.drop {
    color: var(--accent);
    background: var(--drop);
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .crumbs h1 {
    padding: 0 4px;
    overflow-wrap: anywhere;
  }
  .crumbs :global(.sep) {
    color: var(--line-strong);
  }
  .list {
    overflow: visible;
  }
  .big {
    display: inline-grid;
    place-items: center;
    width: 56px;
    height: 56px;
    border-radius: 16px;
    background: var(--accent-soft);
    color: var(--accent);
  }
  .drop-hint em {
    font-style: normal;
    font-weight: 600;
    color: var(--ink-2);
  }
  .overlay {
    position: absolute;
    inset: -8px;
    z-index: 30;
    display: grid;
    place-items: center;
    border: 2px dashed var(--accent);
    border-radius: 16px;
    background: color-mix(in srgb, var(--drop) 88%, transparent);
    pointer-events: none;
    animation: fade 0.12s;
  }
  .overlay div {
    display: grid;
    justify-items: center;
    gap: 10px;
    color: var(--accent);
    font-size: 15px;
  }
  @media (max-width: 520px) {
    .page-head .btn {
      flex: 1;
      justify-content: center;
    }
    .page-head .spacer {
      flex-basis: 100%;
    }
  }
</style>
