// Bulk node operations shared by listings, the selection bar and drag & drop; their toasts offer Undo.

import { api, ApiError } from './api';
import { session, toasts } from './stores.svelte';
import type { NodeSnapshot } from './types';

export function itemsText(nodes: readonly Pick<NodeSnapshot, 'name'>[]): string {
  return nodes.length === 1 ? `“${nodes[0]!.name}”` : `${nodes.length} items`;
}

export function folderText(f: Pick<NodeSnapshot, 'name' | 'parent_id'>): string {
  return f.parent_id === null ? 'My Drive' : `“${f.name}”`;
}

/** Runs `fn` for every item (in order). Failures are reported once (one toast, plus a count when several items
 * were involved); errors for which `skip` returns true are neither failures nor successes. */
export async function forEach<N, T>(
  items: readonly N[],
  fn: (n: N) => Promise<T>,
  skip: (e: unknown) => boolean = () => false,
): Promise<{ ok: [N, T][]; skipped: N[]; failed: number }> {
  const ok: [N, T][] = [];
  const skipped: N[] = [];
  let failure: unknown = null;
  let failed = 0;
  for (const n of items) {
    try {
      ok.push([n, await fn(n)]);
    } catch (e) {
      if (skip(e)) {
        skipped.push(n);
        continue;
      }
      failure ??= e;
      failed++;
    }
  }
  if (failure !== null) {
    if (items.length > 1) toasts.push(`${failed} of ${items.length} items failed`, 'error');
    toasts.error(failure);
  }
  return { ok, skipped, failed };
}

/** `node_trashed`: the item is already in the trash, e.g. it went along with a selected ancestor folder. */
const alreadyTrashed = (e: unknown) => e instanceof ApiError && e.code === 'node_trashed';

/** Moves nodes to the trash; resolves with the ids that left the listing (trashed, or trashed along with a selected
 * ancestor). Undo restores only the items that became trash roots, newest first, so an ancestor is back before a
 * descendant that was trashed separately. `onundo` runs after an Undo. */
export async function trashNodes(nodes: readonly NodeSnapshot[], onundo?: () => void): Promise<Set<string>> {
  const { ok, skipped } = await forEach(nodes, (n) => api.trashNode(n.id), alreadyTrashed);
  const done = ok.map(([n]) => n);
  if (done.length) {
    toasts.push(`${itemsText([...done, ...skipped])} moved to trash`, 'info', {
      label: 'Undo',
      run: async () => {
        const back = await forEach([...done].reverse(), (n) => api.restore(n.id));
        if (back.ok.length) toasts.push(`${itemsText(back.ok.map(([n]) => n))} restored`);
        onundo?.();
      },
    });
    void session.refresh();
  }
  return new Set([...done, ...skipped].map((n) => n.id));
}

/** Moves nodes into `dest` (nodes already there are skipped); Undo moves them back to where they were (with a
 * fresh version: the node may have changed since, e.g. been labelled). */
export async function moveNodes(
  nodes: readonly NodeSnapshot[],
  dest: NodeSnapshot,
  after?: () => void,
): Promise<NodeSnapshot[]> {
  const todo = nodes.filter((n) => n.parent_id !== dest.id && n.id !== dest.id);
  const { ok: moved } = await forEach(todo, (n) => api.updateNode(n, { parent_id: dest.id }));
  if (moved.length) {
    toasts.push(`Moved ${itemsText(moved.map(([n]) => n))} to ${folderText(dest)}`, 'info', {
      label: 'Undo',
      run: async () => {
        const back = await forEach(moved, async ([was]) => api.updateNode(await api.node(was.id), { parent_id: was.parent_id! }));
        if (back.ok.length) toasts.push(`Moved ${itemsText(back.ok.map(([[n]]) => n))} back`);
        after?.();
      },
    });
  }
  after?.();
  return moved.map(([, now]) => now);
}

/** Starts a browser download per item (a temporary `<a download>`; the server sends `attachment`): files as they
 * are, folders as a ZIP. */
export function downloadFiles(nodes: readonly NodeSnapshot[]): void {
  nodes.forEach((n, i) => {
    // Spaced out: browsers drop rapid successive programmatic downloads.
    setTimeout(() => {
      const a = document.createElement('a');
      a.href = n.kind === 'folder' ? api.archiveUrl(n.id) : api.contentUrl(n.id);
      a.download = n.kind === 'folder' ? `${n.name}.zip` : n.name;
      a.rel = 'noopener';
      document.body.append(a);
      a.click();
      a.remove();
    }, i * 250);
  });
}
