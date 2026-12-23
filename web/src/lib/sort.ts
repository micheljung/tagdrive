// Client-side ordering of folder/label listings: folders first, then by the chosen column.

import type { NodeSnapshot } from './types';

export type SortKey = 'name' | 'size' | 'modified';
export type SortDir = 'asc' | 'desc';
export interface SortSpec {
  key: SortKey;
  dir: SortDir;
}

export const DEFAULT_SORT: SortSpec = { key: 'name', dir: 'asc' };

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

export function compareNodes(a: NodeSnapshot, b: NodeSnapshot, s: SortSpec): number {
  if (a.kind !== b.kind) return a.kind === 'folder' ? -1 : 1;
  let c = 0;
  if (s.key === 'size') c = a.size - b.size;
  else if (s.key === 'modified') c = a.updated_at - b.updated_at;
  // Ties (and folders, which have no size) fall back to the name, then the id for a stable order.
  if (c === 0 || (s.key === 'size' && a.kind === 'folder')) c = collator.compare(a.name, b.name) || cmp(a.id, b.id);
  return s.dir === 'asc' ? c : -c;
}

export function sortNodes(nodes: readonly NodeSnapshot[], s: SortSpec): NodeSnapshot[] {
  return [...nodes].sort((a, b) => compareNodes(a, b, s));
}

/** Clicking a header: same column flips the direction; a new column starts ascending (dates: newest first). */
export function nextSort(cur: SortSpec, key: SortKey): SortSpec {
  if (cur.key === key) return { key, dir: cur.dir === 'asc' ? 'desc' : 'asc' };
  return { key, dir: key === 'modified' ? 'desc' : 'asc' };
}

/** Parses a persisted spec; anything unexpected yields the default. */
export function parseSort(raw: string | null): SortSpec {
  try {
    const v = JSON.parse(raw ?? '') as Partial<SortSpec>;
    if ((v.key === 'name' || v.key === 'size' || v.key === 'modified') && (v.dir === 'asc' || v.dir === 'desc')) {
      return { key: v.key, dir: v.dir };
    }
  } catch {
    // fall through
  }
  return DEFAULT_SORT;
}

function cmp(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Folders, then files, each keeping its order (the grid shows them as two sections; server-ordered results
 * interleave them, and shift-ranges must follow what is on screen). */
export function foldersFirst(nodes: readonly NodeSnapshot[]): NodeSnapshot[] {
  return [...nodes.filter((n) => n.kind === 'folder'), ...nodes.filter((n) => n.kind !== 'folder')];
}
