// Resumable upload sessions (plan §3.7): POST /uploads → PATCH 8 MiB chunks (XHR for progress) → POST complete
// (202) → poll GET /uploads/{id} until committed. After a network error the durable offset is re-read with HEAD
// and the upload continues from there; transient failures retry with exponential backoff.

import { API, ApiError, baseHeaders, errorFrom, handleUnauthorized, request } from './api';
import type { CreateUpload, UploadStatus } from './types';

export const CHUNK_SIZE = 8 * 1024 * 1024;
/** Consecutive failed attempts (without any durable progress) before giving up. */
export const MAX_ATTEMPTS = 8;
const OFFSET_HEADER = 'Upload-Offset';

/** Byte range `[start, end)` of the next PATCH starting at `offset`. */
export function nextChunk(offset: number, size: number, chunk = CHUNK_SIZE): { start: number; end: number } {
  if (offset < 0 || offset > size) throw new RangeError(`offset ${offset} outside 0..${size}`);
  return { start: offset, end: Math.min(size, offset + chunk) };
}

/** Delay before retry `attempt` (1-based): 0.5 s, 1 s, 2 s … capped at 15 s, ±20 % jitter. */
export function backoff(attempt: number, random: () => number = Math.random): number {
  const base = Math.min(15_000, 500 * 2 ** Math.max(0, attempt - 1));
  return Math.round(base * (0.8 + 0.4 * random()));
}

/** Whether a failed request may be retried (after re-syncing the offset). */
export function isRetryable(e: unknown): boolean {
  if (!(e instanceof ApiError)) return false;
  if (e.status === 0 || e.status === 408 || e.status === 429) return true;
  // 507 (quota) and 501 are permanent; other 5xx are transient.
  if (e.status >= 500) return e.status !== 501 && e.status !== 507;
  return e.status === 409 && (e.code === 'upload_busy' || e.code === 'offset_mismatch');
}

/** Server-side primitives; [`xhrTransport`] in the browser, mocks in tests. */
export interface Transport {
  create(req: CreateUpload): Promise<UploadStatus>;
  /** Sends `body` at `offset`; resolves with the new durable offset. `onProgress` gets bytes of `body` sent. */
  patch(id: string, offset: number, body: Blob, onProgress: (sent: number) => void, signal: AbortSignal): Promise<number>;
  /** Durable offset (`received_bytes`). */
  head(id: string): Promise<number>;
  complete(id: string): Promise<UploadStatus>;
  status(id: string): Promise<UploadStatus>;
  abort(id: string): Promise<void>;
}

export type UploadPhase = 'queued' | 'uploading' | 'retrying' | 'processing' | 'done' | 'error' | 'cancelled';

/** Observable state of one upload (the UI passes a reactive object). */
export interface UploadView {
  name: string;
  size: number;
  /** Bytes confirmed or in flight (drives the progress bar). */
  sent: number;
  phase: UploadPhase;
  error: string | null;
  sessionId: string | null;
  nodeId: string | null;
}

export interface UploadOptions {
  transport?: Transport;
  chunkSize?: number;
  sleep?: (ms: number) => Promise<void>;
  random?: () => number;
  /** Poll interval while the server processes the upload. */
  pollMs?: number;
}

const realSleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

const ERROR_TEXT: Record<string, string> = {
  quota_exceeded: 'Not enough storage left',
  name_conflict: 'A file with this name already exists',
  parent_trashed: 'The folder was moved to the trash',
  expired: 'Upload expired',
  invalid_name: 'Invalid file name',
};

/** One resumable upload of `file` into `parentId`. */
export class Upload {
  readonly view: UploadView;
  private readonly t: Transport;
  private readonly chunk: number;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly random: () => number;
  private readonly pollMs: number;
  private readonly ctl = new AbortController();

  constructor(
    readonly file: Blob & { name?: string; lastModified?: number },
    readonly parentId: string,
    view?: UploadView,
    opts: UploadOptions = {},
  ) {
    this.view = view ?? {
      name: file.name ?? 'upload',
      size: file.size,
      sent: 0,
      phase: 'queued',
      error: null,
      sessionId: null,
      nodeId: null,
    };
    this.t = opts.transport ?? xhrTransport;
    this.chunk = opts.chunkSize ?? CHUNK_SIZE;
    this.sleep = opts.sleep ?? realSleep;
    this.random = opts.random ?? Math.random;
    this.pollMs = opts.pollMs ?? 400;
  }

  get cancelled(): boolean {
    return this.ctl.signal.aborted;
  }

  /** Cancels the upload (aborts the session server-side, best effort). */
  cancel(): void {
    if (this.view.phase === 'done' || this.cancelled) return;
    this.ctl.abort();
    this.view.phase = 'cancelled';
    const id = this.view.sessionId;
    if (id) void this.t.abort(id).catch(() => undefined);
  }

  /** Runs to completion; resolves with the committed status (rejects on failure or cancel). */
  async run(): Promise<UploadStatus> {
    const v = this.view;
    try {
      const size = this.file.size;
      const created = await this.retry(() =>
        this.t.create({
          parent_id: this.parentId,
          name: v.name,
          size,
          on_conflict: 'rename',
          client_mtime: this.file.lastModified,
        }),
      );
      v.sessionId = created.id;
      let offset = created.received_bytes;
      v.sent = offset;
      v.phase = 'uploading';
      offset = await this.send(created.id, offset, size);
      v.sent = size;
      v.phase = 'processing';
      let s = await this.retry(() => this.t.complete(created.id));
      while (!isTerminal(s)) {
        await this.sleep(this.pollMs);
        this.checkCancelled();
        s = await this.retry(() => this.t.status(created.id));
      }
      if (s.status !== 'committed') {
        throw new ApiError(409, s.error ?? s.status, ERROR_TEXT[s.error ?? ''] ?? `Upload ${s.status}`);
      }
      v.nodeId = s.result_node_id;
      v.phase = 'done';
      return s;
    } catch (e) {
      if (!this.cancelled) {
        v.phase = 'error';
        v.error = e instanceof ApiError ? (ERROR_TEXT[e.code] ?? e.message) : String(e);
      }
      throw e;
    }
  }

  /** PATCH loop from `offset` to `size`; resynchronises the offset via HEAD after a failure. */
  async send(id: string, offset: number, size: number): Promise<number> {
    const v = this.view;
    let failures = 0;
    while (offset < size) {
      this.checkCancelled();
      const { start, end } = nextChunk(offset, size, this.chunk);
      try {
        const next = await this.t.patch(
          id,
          start,
          this.file.slice(start, end),
          (n) => {
            v.sent = start + Math.min(n, end - start);
          },
          this.ctl.signal,
        );
        if (next < start || next > size) throw new ApiError(500, 'bad_offset', `server returned offset ${next}`);
        if (next > offset) failures = 0;
        offset = next;
        v.sent = offset;
        v.phase = 'uploading';
      } catch (e) {
        this.checkCancelled();
        if (!isRetryable(e)) throw e;
        failures += 1;
        if (failures >= MAX_ATTEMPTS) throw e;
        v.phase = 'retrying';
        const hinted = offsetHint(e);
        if (hinted !== null) {
          offset = hinted;
        } else {
          await this.sleep(backoff(failures, this.random));
          this.checkCancelled();
          offset = await this.retry(() => this.t.head(id));
        }
        v.sent = offset;
      }
    }
    return offset;
  }

  /** Runs `op`, retrying retryable failures with backoff. */
  private async retry<T>(op: () => Promise<T>): Promise<T> {
    for (let attempt = 1; ; attempt++) {
      this.checkCancelled();
      try {
        return await op();
      } catch (e) {
        if (!isRetryable(e) || attempt >= MAX_ATTEMPTS) throw e;
        await this.sleep(backoff(attempt, this.random));
      }
    }
  }

  private checkCancelled(): void {
    if (this.cancelled) throw new DOMException('Upload cancelled', 'AbortError');
  }
}

function isTerminal(s: UploadStatus): boolean {
  return s.status === 'committed' || s.status === 'failed' || s.status === 'aborted';
}

/** `409 offset_mismatch` carries the durable offset in `details.received_bytes`. */
export function offsetHint(e: unknown): number | null {
  if (e instanceof ApiError && e.code === 'offset_mismatch') {
    const r = e.details?.['received_bytes'];
    if (typeof r === 'number' && Number.isSafeInteger(r) && r >= 0) return r;
  }
  return null;
}

/** Browser transport: JSON calls via fetch, PATCH via XMLHttpRequest for upload progress. */
export const xhrTransport: Transport = {
  create: (req) => request<UploadStatus>('POST', '/uploads', { json: req }),
  status: (id) => request<UploadStatus>('GET', `/uploads/${encodeURIComponent(id)}`),
  complete: (id) => request<UploadStatus>('POST', `/uploads/${encodeURIComponent(id)}/complete`),
  abort: (id) => request<void>('DELETE', `/uploads/${encodeURIComponent(id)}`),
  async head(id) {
    let res: Response;
    try {
      res = await fetch(`${API}/uploads/${encodeURIComponent(id)}`, {
        method: 'HEAD',
        headers: baseHeaders(),
        credentials: 'same-origin',
        cache: 'no-store',
      });
    } catch {
      throw new ApiError(0, 'network', 'Network error');
    }
    if (res.status === 401) handleUnauthorized();
    if (!res.ok) throw new ApiError(res.status, `http_${res.status}`, `HEAD failed (${res.status})`);
    const off = Number(res.headers.get(OFFSET_HEADER));
    if (!Number.isSafeInteger(off) || off < 0) throw new ApiError(500, 'bad_offset', 'missing Upload-Offset');
    return off;
  },
  patch(id, offset, body, onProgress, signal) {
    return new Promise<number>((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('PATCH', `${API}/uploads/${encodeURIComponent(id)}`);
      xhr.withCredentials = true;
      for (const [k, v] of Object.entries(baseHeaders())) xhr.setRequestHeader(k, v);
      xhr.setRequestHeader(OFFSET_HEADER, String(offset));
      xhr.setRequestHeader('Content-Type', 'application/offset+octet-stream');
      xhr.upload.onprogress = (ev) => onProgress(ev.loaded);
      const onAbort = () => xhr.abort();
      signal.addEventListener('abort', onAbort, { once: true });
      const done = () => signal.removeEventListener('abort', onAbort);
      xhr.onerror = () => {
        done();
        reject(new ApiError(0, 'network', 'Network error'));
      };
      xhr.ontimeout = xhr.onerror;
      xhr.onabort = () => {
        done();
        reject(new DOMException('Upload cancelled', 'AbortError'));
      };
      xhr.onload = () => {
        done();
        if (xhr.status === 401) {
          try {
            handleUnauthorized();
          } catch (e) {
            reject(e);
          }
          return;
        }
        if (xhr.status >= 200 && xhr.status < 300) {
          const off = Number(xhr.getResponseHeader(OFFSET_HEADER));
          resolve(Number.isSafeInteger(off) && off >= 0 ? off : offset + body.size);
          return;
        }
        const res = new Response(xhr.responseText || null, { status: xhr.status, statusText: xhr.statusText });
        void errorFrom(res).then(reject);
      };
      xhr.send(body);
    });
  },
};
