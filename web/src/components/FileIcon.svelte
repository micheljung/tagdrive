<script lang="ts" module>
  import type { FileKind } from '../lib/filekind';
  import type { IconName } from './Icon.svelte';

  const ICON: Record<FileKind, IconName> = {
    folder: 'folder',
    image: 'image',
    video: 'video',
    audio: 'audio',
    document: 'document',
    archive: 'archive',
    code: 'code',
    text: 'text',
    other: 'file',
  };
</script>

<script lang="ts">
  import { fileKind, KIND_LABEL } from '../lib/filekind';
  import type { NodeSnapshot } from '../lib/types';
  import Icon from './Icon.svelte';

  // Type-colored tile icon for a node (folders use the accent; other kinds a muted hue of their own).
  let { node, size = 18, box = 30 }: { node: Pick<NodeSnapshot, 'kind' | 'name'>; size?: number; box?: number } =
    $props();
  const kind = $derived(fileKind(node));
</script>

<span class="fi k-{kind}" style:--box="{box}px" title={KIND_LABEL[kind]} data-kind={kind}>
  <Icon name={ICON[kind]} {size} />
</span>

<style>
  .fi {
    --k: var(--muted);
    display: grid;
    place-items: center;
    width: var(--box);
    height: var(--box);
    border-radius: calc(var(--box) * 0.27);
    background: color-mix(in srgb, var(--k) 13%, var(--surface));
    color: color-mix(in srgb, var(--k) 82%, var(--ink));
    flex: none;
  }
  .k-other {
    background: var(--sunken);
    color: var(--muted);
  }
  .k-folder {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .k-image {
    --k: #8e4ec6;
  }
  .k-video {
    --k: #e5484d;
  }
  .k-audio {
    --k: #d6409f;
  }
  .k-document {
    --k: #0090ff;
  }
  .k-archive {
    --k: #c98a1c;
  }
  .k-code {
    --k: #12a594;
  }
  .k-text {
    --k: #5b6b82;
  }
</style>
