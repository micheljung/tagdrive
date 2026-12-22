<script lang="ts">
  import type { Snippet } from 'svelte';
  import { api } from '../lib/api';
  import { bytes, fullDate, when } from '../lib/format';
  import { folderHref } from '../lib/router.svelte';
  import { labels, toasts } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import FolderPicker from './FolderPicker.svelte';
  import Icon from './Icon.svelte';
  import LabelChip from './LabelChip.svelte';
  import LabelMenu from './LabelMenu.svelte';
  import Modal from './Modal.svelte';
  import Popover from './Popover.svelte';

  // File/folder table shared by the Drive and label views: name, labels, size, modified + row actions.
  let {
    nodes = $bindable(),
    reload,
    empty,
  }: { nodes: NodeSnapshot[]; reload: () => void; empty?: Snippet } = $props();

  let renaming = $state<NodeSnapshot | null>(null);
  let renameOpen = $state(false);
  let newName = $state('');
  let moving = $state<NodeSnapshot | null>(null);
  let moveOpen = $state(false);

  function replace(n: NodeSnapshot) {
    nodes = nodes.map((x) => (x.id === n.id ? n : x));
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

  async function doMove(dest: NodeSnapshot) {
    const n = moving;
    if (!n) return;
    try {
      await api.updateNode(n, { parent_id: dest.id });
      toasts.push(`Moved “${n.name}” to ${dest.parent_id === null ? 'My Drive' : `“${dest.name}”`}`);
      reload();
    } catch (err) {
      toasts.error(err);
    }
  }

  async function doTrash(n: NodeSnapshot) {
    try {
      await api.trashNode(n.id);
      nodes = nodes.filter((x) => x.id !== n.id);
      toasts.push(`“${n.name}” moved to trash`);
    } catch (err) {
      toasts.error(err);
    }
  }

  const sorted = $derived(
    [...nodes].sort(
      (a, b) =>
        (a.kind === b.kind ? 0 : a.kind === 'folder' ? -1 : 1) ||
        a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }),
    ),
  );
</script>

{#if nodes.length === 0}
  {@render empty?.()}
{:else}
  <table class="table nodes">
    <thead>
      <tr>
        <th>Name</th>
        <th class="c-labels">Labels</th>
        <th class="c-size">Size</th>
        <th class="c-mod">Modified</th>
        <th class="c-act"><span class="sr-only">Actions</span></th>
      </tr>
    </thead>
    <tbody>
      {#each sorted as n (n.id)}
        <tr data-testid="node-row" data-name={n.name} data-kind={n.kind}>
          <td class="c-name">
            {#if n.kind === 'folder'}
              <a class="name" href={folderHref(n.id)}>
                <span class="ico folder"><Icon name="folder" size={18} /></span>
                <span class="text">{n.name}</span>
              </a>
            {:else}
              <a class="name" href={api.contentUrl(n.id)} download={n.name} title="Download {n.name}">
                <span class="ico"><Icon name="file" size={18} /></span>
                <span class="text">{n.name}</span>
              </a>
            {/if}
            <span class="m-meta muted num">{n.kind === 'file' ? `${bytes(n.size)} · ` : ''}{when(n.updated_at)}</span>
            {#if n.labels.length}
              <div class="chips m-chips">
                {#each n.labels as id (id)}
                  {const l = $derived(labels.byId.get(id))}
                  {#if l}<LabelChip label={l} />{/if}
                {/each}
              </div>
            {/if}
          </td>
          <td class="c-labels">
            <div class="chips">
              {#each n.labels as id (id)}
                {const l = $derived(labels.byId.get(id))}
                {#if l}<LabelChip label={l} />{/if}
              {/each}
            </div>
          </td>
          <td class="c-size num muted">{n.kind === 'file' ? bytes(n.size) : '—'}</td>
          <td class="c-mod num muted" title={fullDate(n.updated_at)}>{when(n.updated_at)}</td>
          <td class="c-act">
            <div class="acts">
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
                  <LabelMenu node={n} onchange={replace} />
                {/snippet}
              </Popover>
              <Popover>
                {#snippet trigger({ toggle, open })}
                  <button
                    type="button"
                    class="btn ghost icon sm"
                    aria-label="Actions for {n.name}"
                    aria-expanded={open}
                    onclick={toggle}><Icon name="more" size={18} /></button
                  >
                {/snippet}
                {#snippet children({ close })}
                  {#if n.kind === 'file'}
                    <a role="menuitem" href={api.contentUrl(n.id)} download={n.name} onclick={close}>
                      <Icon name="download" size={16} /> Download
                    </a>
                  {/if}
                  <button type="button" role="menuitem" onclick={() => (close(), startRename(n))}>
                    <Icon name="edit" size={16} /> Rename
                  </button>
                  <button type="button" role="menuitem" onclick={() => (close(), (moving = n), (moveOpen = true))}>
                    <Icon name="move" size={16} /> Move to…
                  </button>
                  <hr />
                  <button type="button" role="menuitem" class="danger" onclick={() => (close(), doTrash(n))}>
                    <Icon name="trash" size={16} /> Move to trash
                  </button>
                {/snippet}
              </Popover>
            </div>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
{/if}

<Modal bind:open={renameOpen} title="Rename">
  <form id="rename-form" onsubmit={doRename}>
    <label class="field">
      <span>Name</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input" bind:value={newName} autofocus aria-label="New name" />
    </label>
  </form>
  {#snippet actions()}
    <button type="button" class="btn" onclick={() => (renameOpen = false)}>Cancel</button>
    <button type="submit" form="rename-form" class="btn primary">Rename</button>
  {/snippet}
</Modal>

<FolderPicker bind:open={moveOpen} {moving} onpick={doMove} />

<style>
  .nodes {
    table-layout: fixed;
  }
  .c-labels {
    width: 32%;
  }
  .c-size {
    width: 96px;
  }
  .c-mod {
    width: 120px;
  }
  .c-act {
    width: 84px;
    text-align: right;
  }
  .name {
    display: inline-flex;
    align-items: center;
    gap: 11px;
    max-width: 100%;
    text-decoration: none;
    font-weight: 560;
    color: var(--ink);
  }
  .name:hover .text {
    text-decoration: underline;
    text-underline-offset: 3px;
    text-decoration-color: var(--line-strong);
  }
  .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ico {
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    border-radius: 8px;
    background: var(--sunken);
    color: var(--muted);
    flex: none;
  }
  .ico.folder {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .acts {
    display: inline-flex;
    gap: 2px;
    opacity: 0.55;
    transition: opacity 0.12s;
  }
  tr:hover .acts,
  .acts:focus-within {
    opacity: 1;
  }
  .m-chips {
    display: none;
    margin: 6px 0 0 41px;
  }
  .m-meta {
    display: none;
    font-size: 12px;
    margin: 2px 0 0 41px;
  }

  @media (max-width: 720px) {
    .c-size,
    .c-mod,
    th.c-labels {
      display: none;
    }
    td.c-labels {
      display: none;
    }
    .m-meta {
      display: block;
    }
    .m-chips {
      display: flex;
    }
    .acts {
      opacity: 1;
    }
    .c-act {
      width: 76px;
    }
  }
</style>
