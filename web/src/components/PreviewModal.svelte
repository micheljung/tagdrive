<script lang="ts">
  import { untrack } from 'svelte';
  import { api, describe } from '../lib/api';
  import { decodePreview, PDF_PREVIEW_MAX_BYTES, previewMode, TEXT_PREVIEW_BYTES } from '../lib/filekind';
  import { bytes, fullDate } from '../lib/format';
  import { labels } from '../lib/stores.svelte';
  import type { NodeSnapshot } from '../lib/types';
  import FileIcon from './FileIcon.svelte';
  import Icon from './Icon.svelte';
  import LabelChip from './LabelChip.svelte';
  import Modal from './Modal.svelte';

  // File preview: images, audio/video via the content URL, PDFs in the browser's viewer (from a blob: the content
  // response is `octet-stream` + `sandbox`, which no viewer opens), text as plain text (first 256 KiB, never as HTML).
  // The content response keeps its `sandbox` CSP and `nosniff`; nothing here needs them relaxed.
  let {
    open = $bindable(false),
    files,
    current = $bindable(null),
  }: { open?: boolean; files: NodeSnapshot[]; current?: string | null } = $props();

  const index = $derived(files.findIndex((f) => f.id === current));
  const file = $derived(index >= 0 ? files[index]! : null);
  const mode = $derived(file ? previewMode(file) : 'none');

  let text = $state<{ id: string; text: string; truncated: boolean } | null>(null);
  let textError = $state<string | null>(null);
  let mediaFailed = $state<string | null>(null);

  // Text: fetch the head of the file (again only for another file or revision, not on every list refresh); a newer
  // selection aborts the older request.
  const textKey = $derived(open && file && mode === 'text' ? `${file.id}:${file.current_revision_id}` : null);
  $effect(() => {
    text = null;
    textError = null; // never carried over to another file (e.g. "binary" onto the next image)
    if (!textKey) return;
    const f = untrack(() => file)!;
    if (f.size === 0) {
      text = { id: f.id, text: '', truncated: false }; // a Range on an empty file is 416: nothing to fetch
      return;
    }
    const ctrl = new AbortController();
    api
      .contentHead(f.id, TEXT_PREVIEW_BYTES, ctrl.signal)
      .then((buf) => {
        if (ctrl.signal.aborted) return;
        const out = decodePreview(buf, f.size);
        if (out) text = { id: f.id, ...out };
        else textError = 'binary';
      })
      .catch((e: unknown) => {
        if (!ctrl.signal.aborted) textError = describe(e);
      });
    return () => ctrl.abort();
  });

  // PDF: fetched whole into a typed blob that the browser's built-in viewer shows in an iframe (`frame-src blob:`).
  let pdf = $state<{ id: string; url: string } | null>(null);
  let pdfError = $state<string | null>(null);
  const pdfKey = $derived(open && file && mode === 'pdf' ? `${file.id}:${file.current_revision_id}` : null);
  $effect(() => {
    pdf = null;
    pdfError = null;
    if (!pdfKey) return;
    const f = untrack(() => file)!;
    if (f.size > PDF_PREVIEW_MAX_BYTES) {
      pdfError = `This PDF is too large to preview (over ${bytes(PDF_PREVIEW_MAX_BYTES)}).`;
      return;
    }
    const ctrl = new AbortController();
    let url: string | null = null;
    api
      .contentBlob(f.id, 'application/pdf', ctrl.signal)
      .then((blob) => {
        if (ctrl.signal.aborted) return;
        url = URL.createObjectURL(blob);
        pdf = { id: f.id, url };
      })
      .catch((e: unknown) => {
        if (!ctrl.signal.aborted) pdfError = describe(e);
      });
    return () => {
      ctrl.abort();
      if (url) URL.revokeObjectURL(url);
    };
  });

  $effect(() => {
    void current;
    mediaFailed = null;
  });

  // The file vanished (trashed/moved elsewhere): close.
  $effect(() => {
    if (open && current && index < 0) open = false;
  });

  function step(d: number) {
    if (files.length === 0 || index < 0) return;
    const next = files[index + d];
    if (next) current = next.id;
  }

  function onkey(e: KeyboardEvent) {
    if (!open || e.altKey || e.ctrlKey || e.metaKey) return;
    const t = e.target as HTMLElement | null;
    if (t && (t.tagName === 'VIDEO' || t.tagName === 'AUDIO' || t.tagName === 'INPUT')) return;
    if (e.key === 'ArrowLeft') {
      e.preventDefault();
      step(-1);
    } else if (e.key === 'ArrowRight') {
      e.preventDefault();
      step(1);
    }
  }
</script>

<svelte:window onkeydown={onkey} />

<Modal bind:open title={file?.name ?? 'Preview'} xl>
  {#snippet tools()}
    {#if file}
      <a class="btn sm" href={api.contentUrl(file.id)} download={file.name} data-testid="preview-download">
        <Icon name="download" size={15} /> Download
      </a>
    {/if}
    <button type="button" class="btn ghost icon sm" aria-label="Close preview" onclick={() => (open = false)}>
      <Icon name="x" size={17} />
    </button>
  {/snippet}
  {#if file}
    <div class="stage" data-testid="preview" data-mode={mode}>
      {#key file.id}
        {#if mediaFailed || mode === 'none' || (mode === 'text' && textError === 'binary')}
          <div class="none" data-testid="no-preview">
            <FileIcon node={file} size={30} box={64} />
            <strong>No preview available</strong>
            <span class="muted">{mediaFailed ?? 'Download the file to open it.'}</span>
          </div>
        {:else if mode === 'image'}
          <img src={api.contentUrl(file.id)} alt={file.name} onerror={() => (mediaFailed = 'This image could not be displayed.')} />
        {:else if mode === 'video'}
          <!-- svelte-ignore a11y_media_has_caption -->
          <video src={api.contentUrl(file.id)} controls preload="metadata" onerror={() => (mediaFailed = 'This video format is not supported by your browser.')}></video>
        {:else if mode === 'audio'}
          <div class="audio">
            <FileIcon node={file} size={30} box={72} />
            <audio src={api.contentUrl(file.id)} controls preload="metadata" onerror={() => (mediaFailed = 'This audio format is not supported by your browser.')}></audio>
          </div>
        {:else if mode === 'pdf'}
          {#if pdfError}
            <div class="none"><Icon name="alert" size={26} /><strong>Couldn’t load the preview</strong><span class="muted">{pdfError}</span></div>
          {:else if pdf && pdf.id === file.id}
            <iframe class="pdf" src={pdf.url} title={file.name} data-testid="preview-pdf"></iframe>
          {:else}
            <div class="none muted">Loading…</div>
          {/if}
        {:else if mode === 'text' && textError}
          <div class="none"><Icon name="alert" size={26} /><strong>Couldn’t load the preview</strong><span class="muted">{textError}</span></div>
        {:else if text && text.id === file.id && text.text === ''}
          <div class="none muted" data-testid="preview-empty">This file is empty.</div>
        {:else if text && text.id === file.id}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex (scrollable: must be reachable by keyboard) -->
          <pre class="text" data-testid="preview-text" tabindex="0" aria-label="File contents">{text.text}</pre>
          {#if text.truncated}<p class="trunc muted">Showing the first {bytes(TEXT_PREVIEW_BYTES)} — download the file for the rest.</p>{/if}
        {:else}
          <div class="none muted">Loading…</div>
        {/if}
      {/key}
      {#if files.length > 1 && mode !== 'text'}
        <button type="button" class="nav prev" aria-label="Previous file" disabled={index <= 0} onclick={() => step(-1)}>
          <Icon name="left" size={22} />
        </button>
        <button type="button" class="nav next" aria-label="Next file" disabled={index >= files.length - 1} onclick={() => step(1)}>
          <Icon name="chevron" size={22} />
        </button>
      {/if}
    </div>
    <div class="info">
      <span class="num">{bytes(file.size)}</span>
      <span class="sep">·</span>
      <span class="num" title="Modified">Modified {fullDate(file.updated_at)}</span>
      {#if files.length > 1}
        <span class="sep">·</span>
        {#if mode === 'text'}
          <!-- Overlay arrows would cover the text: compact ones here instead. -->
          <span class="pager">
            <button type="button" class="btn ghost icon sm" aria-label="Previous file" disabled={index <= 0} onclick={() => step(-1)}>
              <Icon name="left" size={16} />
            </button>
            <span class="num muted">{index + 1} of {files.length}</span>
            <button type="button" class="btn ghost icon sm" aria-label="Next file" disabled={index >= files.length - 1} onclick={() => step(1)}>
              <Icon name="chevron" size={16} />
            </button>
          </span>
        {:else}
          <span class="num muted">{index + 1} of {files.length}</span>
        {/if}
      {/if}
      {#if file.labels.length}
        <span class="chips">
          {#each file.labels as id (id)}
            {const l = $derived(labels.byId.get(id))}
            {#if l}<LabelChip label={l} />{/if}
          {/each}
        </span>
      {/if}
    </div>
  {/if}
</Modal>

<style>
  .stage {
    position: relative;
    display: grid;
    place-items: center;
    min-height: 240px;
    height: min(68vh, 720px);
    border-radius: 10px;
    background: var(--sunken);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  img,
  video {
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
    display: block;
  }
  video {
    width: 100%;
    height: 100%;
    background: #000;
  }
  .pdf {
    width: 100%;
    height: 100%;
    border: 0;
    background: #fff;
  }
  .audio {
    display: grid;
    justify-items: center;
    gap: 22px;
    width: min(440px, 90%);
  }
  audio {
    width: 100%;
  }
  .text {
    align-self: stretch;
    justify-self: stretch;
    margin: 0;
    padding: 16px 18px;
    overflow: auto;
    font-family: var(--mono);
    font-size: 12.5px;
    line-height: 1.55;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    tab-size: 4;
    background: var(--surface);
    color: var(--ink);
  }
  .trunc {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    margin: 0;
    padding: 6px 14px;
    font-size: 12px;
    background: color-mix(in srgb, var(--raised) 92%, transparent);
    border-top: 1px solid var(--line);
  }
  .none {
    display: grid;
    justify-items: center;
    gap: 6px;
    padding: 24px;
    text-align: center;
  }
  .none strong {
    margin-top: 10px;
    font-size: 15px;
  }
  .nav {
    position: absolute;
    top: 50%;
    translate: 0 -50%;
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border-radius: 50%;
    border: 1px solid var(--line);
    background: color-mix(in srgb, var(--surface) 90%, transparent);
    color: var(--ink);
    box-shadow: var(--shadow-1);
    cursor: pointer;
  }
  .nav:hover:not(:disabled) {
    background: var(--surface);
    border-color: var(--line-strong);
  }
  .nav:disabled {
    opacity: 0;
    pointer-events: none;
  }
  .prev {
    left: 10px;
  }
  .next {
    right: 10px;
  }
  .info {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 8px;
    padding-top: 12px;
    font-size: 13px;
    color: var(--ink-2);
  }
  .sep {
    color: var(--line-strong);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-left: auto;
  }
  .pager {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    margin: -4px 0;
  }
  @media (max-width: 720px) {
    .stage {
      height: min(60vh, 520px);
    }
    .sep {
      display: none;
    }
    .info {
      gap: 4px 12px;
    }
  }
</style>
