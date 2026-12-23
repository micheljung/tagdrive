<script lang="ts">
  import { api } from '../lib/api';
  import { folderHref } from '../lib/router.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';

  // Item actions: rendered in the row "…" menu and in the right-click menu (same entries in both).
  let {
    node,
    close,
    onpreview,
    onrename,
    onmove,
    ontrash,
  }: {
    node: NodeSnapshot;
    close: () => void;
    onpreview: (n: NodeSnapshot) => void;
    onrename: (n: NodeSnapshot) => void;
    onmove: (n: NodeSnapshot) => void;
    ontrash: (n: NodeSnapshot) => void;
  } = $props();
</script>

{#if node.kind === 'folder'}
  <a role="menuitem" href={folderHref(node.id)} onclick={close}><Icon name="open" size={16} /> Open</a>
  <a role="menuitem" href={api.archiveUrl(node.id)} download="{node.name}.zip" onclick={close}>
    <Icon name="download" size={16} /> Download as .zip
  </a>
{:else}
  <button type="button" role="menuitem" onclick={() => (close(), onpreview(node))}><Icon name="eye" size={16} /> Preview</button>
  <a role="menuitem" href={api.contentUrl(node.id)} download={node.name} onclick={close}>
    <Icon name="download" size={16} /> Download
  </a>
{/if}
<button type="button" role="menuitem" onclick={() => (close(), onrename(node))}><Icon name="edit" size={16} /> Rename</button>
<button type="button" role="menuitem" onclick={() => (close(), onmove(node))}><Icon name="move" size={16} /> Move to…</button>
<hr />
<button type="button" role="menuitem" class="danger" onclick={() => (close(), ontrash(node))}>
  <Icon name="trash" size={16} /> Move to trash
</button>
