// Search route state (`/search?q=&type=&modified=&labels=&sort=`) and result locations.

export const SEARCH_TYPES = ['folder', 'file', 'image', 'video', 'audio', 'document', 'archive'] as const;
export type SearchType = (typeof SEARCH_TYPES)[number];
export const MODIFIED = ['today', '7d', '30d', 'year'] as const;
export type Modified = (typeof MODIFIED)[number];
export type SearchSort = 'name' | 'modified';

export interface SearchQuery {
  q: string;
  type: SearchType | null;
  modified: Modified | null;
  labels: string[];
  sort: SearchSort;
}

export const TYPE_LABEL: Record<SearchType, string> = {
  folder: 'Folders',
  file: 'Files',
  image: 'Images',
  video: 'Videos',
  audio: 'Audio',
  document: 'Documents',
  archive: 'Archives',
};
export const MODIFIED_LABEL: Record<Modified, string> = {
  today: 'Today',
  '7d': 'Last 7 days',
  '30d': 'Last 30 days',
  year: 'This year',
};

/** Server limit on `q` (bytes, UTF-8). */
export const MAX_Q_BYTES = 255;

export function parseSearch(search: string): SearchQuery {
  const p = new URLSearchParams(search);
  const type = p.get('type');
  const modified = p.get('modified');
  return {
    q: p.get('q') ?? '',
    type: (SEARCH_TYPES as readonly string[]).includes(type ?? '') ? (type as SearchType) : null,
    modified: (MODIFIED as readonly string[]).includes(modified ?? '') ? (modified as Modified) : null,
    labels: [...new Set((p.get('labels') ?? '').split(',').filter(Boolean))],
    sort: p.get('sort') === 'modified' ? 'modified' : 'name',
  };
}

/** Canonical `/search?…` href (empty/default values omitted). */
export function searchHref(s: Partial<SearchQuery>): string {
  const p = new URLSearchParams();
  if (s.q) p.set('q', s.q);
  if (s.type) p.set('type', s.type);
  if (s.modified) p.set('modified', s.modified);
  if (s.labels?.length) p.set('labels', s.labels.join(','));
  if (s.sort === 'modified') p.set('sort', 'modified');
  const qs = p.toString();
  return `/search${qs ? `?${qs}` : ''}`;
}

/** Lower bound (unix ms) for a "modified" filter, in local time: start of today, of the day 6/29 days ago, or of
 * the calendar year. */
export function modifiedAfter(m: Modified | null, now: Date = new Date()): number | undefined {
  if (!m) return undefined;
  const d = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  if (m === '7d') d.setDate(d.getDate() - 6);
  else if (m === '30d') d.setDate(d.getDate() - 29);
  else if (m === 'year') d.setMonth(0, 1);
  return d.getTime();
}

/** Trims `q` to at most `MAX_Q_BYTES` UTF-8 bytes without splitting a character. */
export function clampQuery(q: string): string {
  const enc = new TextEncoder();
  if (enc.encode(q).length <= MAX_Q_BYTES) return q;
  let out = '';
  let n = 0;
  for (const ch of q) {
    n += enc.encode(ch).length;
    if (n > MAX_Q_BYTES) break;
    out += ch;
  }
  return out;
}

export interface Ancestor {
  id: string;
  parent_id: string | null;
  name: string;
}

export interface Location {
  /** Folder that contains the item (link target); `null` for the root. */
  folder: string | null;
  /** Display names from the root ("My Drive") down to the containing folder. */
  names: string[];
}

/** Path of the folder `parentId` using the `ancestors` of search pages; `null` if the chain is incomplete. */
export function locationOf(parentId: string | null, ancestors: ReadonlyMap<string, Ancestor>): Location | null {
  if (parentId === null) return null;
  const names: string[] = [];
  let folder: string | null = parentId;
  let cur = ancestors.get(parentId);
  const seen = new Set<string>();
  while (cur && !seen.has(cur.id)) {
    seen.add(cur.id);
    if (cur.parent_id === null) {
      names.unshift('My Drive');
      if (cur.id === parentId) folder = null;
      return { folder, names };
    }
    names.unshift(cur.name);
    cur = ancestors.get(cur.parent_id);
  }
  return null;
}
