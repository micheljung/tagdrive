// Fetch wrapper for /api/v1: session cookie, CSRF header, client id, JSON errors, 401 → login redirect.

import type {
  AdminOverview,
  AdminUserPage,
  ChangesPage,
  AdminUserView,
  CreatedToken,
  Items,
  LabelSnapshot,
  Me,
  NodeSnapshot,
  OnConflict,
  Page,
  SearchPage,
  SearchParams,
  TokenInfo,
} from './types';

export const API = '/api/v1';
export const CSRF_HEADER = 'X-TagDrive-Request';
export const CLIENT_ID_HEADER = 'X-TagDrive-Client-Id';
const CLIENT_ID_KEY = 'tagdrive.client_id';

/** Error body `{error, message, details}` plus the HTTP status (0 = network failure). */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly details: Record<string, unknown> | null = null,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

let cachedClientId: string | null = null;

/** Random per-browser id sent as `X-TagDrive-Client-Id` (recorded as `origin` in the change feed). */
export function clientId(): string {
  if (cachedClientId) return cachedClientId;
  let id: string | null = null;
  try {
    id = localStorage.getItem(CLIENT_ID_KEY);
  } catch {
    // storage unavailable (private mode): fall back to a per-tab id
  }
  if (!id || !/^[\x21-\x7e]{1,128}$/.test(id)) {
    id = `web-${crypto.randomUUID()}`;
    try {
      localStorage.setItem(CLIENT_ID_KEY, id);
    } catch {
      // ignore
    }
  }
  cachedClientId = id;
  return id;
}

/** Headers every API request carries. */
export function baseHeaders(): Record<string, string> {
  return { [CSRF_HEADER]: '1', [CLIENT_ID_HEADER]: clientId() };
}

/** `/auth/login?return_to=<current path>`; only relative paths are sent (server re-validates). */
export function loginUrl(loc: { pathname: string; search: string } = window.location): string {
  const rt = `${loc.pathname}${loc.search}` || '/';
  return `/auth/login?return_to=${encodeURIComponent(rt.startsWith('/') && !rt.startsWith('//') ? rt : '/')}`;
}

/** Overridable for tests. */
export const nav = {
  redirect(url: string): void {
    window.location.assign(url);
  },
};

/** Parses an error response into an [`ApiError`]. */
export async function errorFrom(res: Response): Promise<ApiError> {
  let code = `http_${res.status}`;
  let message = res.statusText || `HTTP ${res.status}`;
  let details: Record<string, unknown> | null = null;
  try {
    const body = (await res.json()) as { error?: string; message?: string; details?: unknown };
    if (typeof body.error === 'string') code = body.error;
    if (typeof body.message === 'string') message = body.message;
    if (body.details && typeof body.details === 'object') details = body.details as Record<string, unknown>;
  } catch {
    // not JSON
  }
  return new ApiError(res.status, code, message, details);
}

export function handleUnauthorized(): never {
  nav.redirect(loginUrl());
  throw new ApiError(401, 'unauthorized', 'Signing in…');
}

export interface RequestOptions {
  json?: unknown;
  query?: Record<string, string | number | undefined | null>;
  headers?: Record<string, string>;
  signal?: AbortSignal;
}

export function buildUrl(path: string, query?: RequestOptions['query']): string {
  const qs = new URLSearchParams();
  for (const [k, v] of Object.entries(query ?? {})) {
    if (v !== undefined && v !== null && v !== '') qs.set(k, String(v));
  }
  const s = qs.toString();
  return `${API}${path}${s ? `?${s}` : ''}`;
}

/** Performs a request; resolves with the parsed JSON body (`undefined` for 204). */
export async function request<T>(method: string, path: string, opts: RequestOptions = {}): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json', ...baseHeaders(), ...opts.headers };
  let body: BodyInit | undefined;
  if (opts.json !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(opts.json);
  }
  let res: Response;
  try {
    res = await fetch(buildUrl(path, opts.query), {
      method,
      headers,
      body,
      credentials: 'same-origin',
      signal: opts.signal,
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', 'Network error — check your connection.');
  }
  if (res.status === 401) handleUnauthorized();
  if (!res.ok) throw await errorFrom(res);
  if (res.status === 204) return undefined as T;
  const text = await res.text();
  return (text ? JSON.parse(text) : undefined) as T;
}

/** Fetches every page of a `{items, next}` listing. */
export async function all<T>(path: string, query: RequestOptions['query'] = {}): Promise<T[]> {
  const out: T[] = [];
  let cursor: string | null = null;
  do {
    const page: Page<T> = await request<Page<T>>('GET', path, { query: { ...query, cursor, limit: 500 } });
    out.push(...page.items);
    cursor = page.next;
  } while (cursor);
  return out;
}

const enc = encodeURIComponent;

export const api = {
  me: () => request<Me>('GET', '/me'),
  logout: async () => {
    const res = await fetch('/auth/logout', { method: 'POST', headers: baseHeaders(), credentials: 'same-origin' });
    if (!res.ok && res.status !== 401) throw await errorFrom(res);
  },

  root: () => request<NodeSnapshot>('GET', '/nodes/root'),
  node: (id: string) => request<NodeSnapshot>('GET', `/nodes/${enc(id)}`),
  children: (id: string) => all<NodeSnapshot>(`/nodes/${enc(id)}/children`),
  path: async (id: string) => (await request<Items<NodeSnapshot>>('GET', `/nodes/${enc(id)}/path`)).items,
  createFolder: (parent_id: string, name: string, on_conflict: OnConflict = 'reject') =>
    request<NodeSnapshot>('POST', '/folders', { json: { parent_id, name, on_conflict } }),
  updateNode: (n: NodeSnapshot, patch: { name?: string; parent_id?: string }) =>
    request<NodeSnapshot>('PATCH', `/nodes/${enc(n.id)}`, {
      json: patch,
      headers: { 'If-Match': `"${n.version}"` },
    }),
  trashNode: (id: string) => request<NodeSnapshot>('DELETE', `/nodes/${enc(id)}`),
  archiveUrl: (id: string) => `${API}/nodes/${enc(id)}/archive`,
  contentUrl: (id: string) => `${API}/files/${enc(id)}/content`,
  /** The whole file as a `Blob` of the given media type (the server serves `octet-stream`, which no viewer opens). */
  contentBlob: async (id: string, type: string, signal?: AbortSignal): Promise<Blob> => {
    let res: Response;
    try {
      res = await fetch(`${API}/files/${enc(id)}/content`, { headers: baseHeaders(), credentials: 'same-origin', signal });
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') throw e;
      throw new ApiError(0, 'network', 'Network error — check your connection.');
    }
    if (res.status === 401) handleUnauthorized();
    if (!res.ok) throw await errorFrom(res);
    return new Blob([await res.arrayBuffer()], { type });
  },
  /** First `bytes` of a file (Range request; the server may answer 200 with the whole small file). */
  contentHead: async (id: string, bytes: number, signal?: AbortSignal): Promise<Uint8Array> => {
    let res: Response;
    try {
      res = await fetch(`${API}/files/${enc(id)}/content`, {
        headers: { ...baseHeaders(), Range: `bytes=0-${bytes - 1}` },
        credentials: 'same-origin',
        signal,
      });
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') throw e;
      throw new ApiError(0, 'network', 'Network error — check your connection.');
    }
    if (res.status === 401) handleUnauthorized();
    if (!res.ok) throw await errorFrom(res);
    // Stream and stop: a 200 (Range ignored by a proxy) must not buffer the whole file.
    const reader = res.body?.getReader();
    const out = new Uint8Array(bytes);
    let n = 0;
    while (reader && n < bytes) {
      const { done, value } = await reader.read();
      if (done) break;
      const part = value.subarray(0, bytes - n);
      out.set(part, n);
      n += part.length;
    }
    void reader?.cancel();
    return out.subarray(0, n);
  },

  labels: async () => (await request<Items<LabelSnapshot>>('GET', '/labels')).items,
  createLabel: (name: string, color: string | null) =>
    request<LabelSnapshot>('POST', '/labels', { json: { name, color } }),
  updateLabel: (id: string, patch: { name?: string; color?: string | null }) =>
    request<LabelSnapshot>('PATCH', `/labels/${enc(id)}`, { json: patch }),
  deleteLabel: (id: string) => request<void>('DELETE', `/labels/${enc(id)}`),
  assignLabel: (node: string, label: string) =>
    request<NodeSnapshot>('POST', `/nodes/${enc(node)}/labels/${enc(label)}`),
  unassignLabel: (node: string, label: string) =>
    request<NodeSnapshot>('DELETE', `/nodes/${enc(node)}/labels/${enc(label)}`),
  labelView: (labels: string[], mode: 'all' | 'any') =>
    all<NodeSnapshot>('/labels/view', { labels: labels.join(','), mode }),

  search: (p: SearchParams, signal?: AbortSignal) =>
    request<SearchPage>('GET', '/search', {
      query: {
        q: p.q,
        type: p.type,
        labels: p.labels?.length ? p.labels.join(',') : undefined,
        modified_after: p.modified_after,
        sort: p.sort,
        cursor: p.cursor,
        limit: p.limit,
      },
      signal,
    }),

  trash: () => all<NodeSnapshot>('/trash'),
  restore: (id: string) => request<NodeSnapshot>('POST', `/trash/${enc(id)}/restore`),
  purge: (id: string) => request<{ deleted: number }>('DELETE', `/trash/${enc(id)}`),
  emptyTrash: () => request<{ deleted: number }>('DELETE', '/trash'),

  tokens: async () => (await request<{ tokens: TokenInfo[] }>('GET', '/tokens')).tokens,
  createToken: (name: string, expires_in_days?: number) =>
    request<CreatedToken>('POST', '/tokens', { json: { name, expires_in_days } }),
  revokeToken: (id: string) => request<void>('DELETE', `/tokens/${enc(id)}`),

  changesCursor: async (signal?: AbortSignal) =>
    (await request<{ cursor: string }>('GET', '/changes/cursor', { signal })).cursor,
  changes: (cursor: string, wait: number, signal?: AbortSignal) =>
    request<ChangesPage>('GET', '/changes', { query: { cursor, wait }, signal }),

  adminOverview: () => request<AdminOverview>('GET', '/admin/overview'),
  adminUsers: async () => {
    const out: AdminUserView[] = [];
    let after: string | null = null;
    do {
      const page: AdminUserPage = await request<AdminUserPage>('GET', '/admin/users', {
        query: { after, limit: 200 },
      });
      out.push(...page.users);
      after = page.next_after;
    } while (after);
    return out;
  },
  updateUser: (id: string, patch: { quota_bytes?: number; disabled?: boolean }) =>
    request<AdminUserView>('PATCH', `/admin/users/${enc(id)}`, { json: patch }),
};

/** Human-readable message for an error. */
export function describe(e: unknown): string {
  if (e instanceof ApiError) {
    switch (e.code) {
      case 'name_conflict':
        return 'An item with that name already exists here.';
      case 'invalid_name':
        return 'That name is not allowed.';
      case 'quota_exceeded':
        return 'Not enough storage left for this.';
      case 'cycle':
        return 'A folder cannot be moved into itself.';
      case 'parent_trashed':
        return 'The destination folder is in the trash.';
      case 'precondition_failed':
        return 'This item changed in the meantime — refresh and try again.';
      case 'forbidden':
        return 'You are not allowed to do this.';
      default:
        return e.message;
    }
  }
  return e instanceof Error ? e.message : String(e);
}
