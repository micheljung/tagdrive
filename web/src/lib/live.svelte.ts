// Live refresh: follows the per-user change feed (long-poll) and tells views to refetch.

import { api, ApiError } from './api';
import { labels, session } from './stores.svelte';
import type { ChangeEvent, ChangesPage } from './types';

export interface LiveDeps {
  cursor: (signal: AbortSignal) => Promise<string>;
  changes: (cursor: string, wait: number, signal: AbortSignal) => Promise<ChangesPage>;
  /** Label snapshots from `label.*` events. */
  upsertLabel: (l: NonNullable<ChangeEvent['label']>) => void;
  removeLabel: (id: string) => void;
  /** Full refetch of side data (labels, usage) after a resync. */
  resync: () => void;
  /** Usage may have changed. */
  refreshSession: () => void;
  random: () => number;
}

const defaultDeps: LiveDeps = {
  cursor: (signal) => api.changesCursor(signal),
  changes: (cursor, wait, signal) => api.changes(cursor, wait, signal),
  upsertLabel: (l) => labels.upsert(l),
  removeLabel: (id) => labels.remove(id),
  resync: () => {
    labels.refresh().catch(() => undefined);
    void session.refresh();
  },
  refreshSession: () => void session.refresh(),
  random: Math.random,
};

export const WAIT_S = 25;
export const DEBOUNCE_MS = 250;
const BACKOFF_MIN_MS = 1000;
const BACKOFF_MAX_MS = 30_000;
const USAGE_KINDS = new Set(['node.created', 'node.revision', 'node.trashed', 'node.restored', 'node.deleted']);

/** Delay before retry `n` (0-based): 1 s doubling to 30 s, jittered down by up to half. */
export function retryDelay(n: number, random: () => number = Math.random): number {
  const d = Math.min(BACKOFF_MAX_MS, BACKOFF_MIN_MS * 2 ** n);
  return Math.round(d * (0.5 + random() / 2));
}

export class Live {
  /** Bumped (debounced) whenever listed nodes may have changed; views refetch quietly. */
  version = $state(0);
  cursor: string | null = null;
  private started = false;
  private ctrl: AbortController | null = null;
  private failures = 0;
  /** 410/400s since the last successful page: repeated ones back off instead of hot-looping. */
  private expiries = 0;
  /** What to do once a cursor is taken: the first one bumps `version` (views listed before it may have missed
   * events), a re-taken one after 410/400 resyncs fully. Survives pause/resume. */
  private needResync: 'initial' | 'full' | null = 'initial';
  private debounce: ReturnType<typeof setTimeout> | null = null;
  private needSession = false;
  private onVisibility = () => (document.hidden ? this.pause() : this.resume());

  constructor(private readonly deps: LiveDeps = defaultDeps) {}

  start(): void {
    if (this.started) return;
    this.started = true;
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', this.onVisibility);
      if (document.hidden) return;
    }
    this.resume();
  }

  stop(): void {
    this.started = false;
    if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', this.onVisibility);
    this.pause();
    if (this.debounce) clearTimeout(this.debounce);
    this.debounce = null;
    this.needSession = false;
    this.failures = 0;
    this.expiries = 0;
  }

  /** Aborts the in-flight poll (or pending retry); the cursor is kept for catch-up. */
  pause(): void {
    this.ctrl?.abort();
    this.ctrl = null;
  }

  resume(): void {
    if (!this.started || this.ctrl) return;
    const ctrl = new AbortController();
    this.ctrl = ctrl;
    void this.loop(ctrl);
  }

  private async loop(ctrl: AbortController): Promise<void> {
    let wait = WAIT_S;
    while (this.ctrl === ctrl) {
      try {
        if (!this.cursor) {
          const cursor = await this.deps.cursor(ctrl.signal);
          if (this.ctrl !== ctrl) return;
          this.cursor = cursor;
          this.failures = 0;
          if (this.needResync === 'full') this.resync();
          else if (this.needResync === 'initial') this.version++;
          this.needResync = null;
        }
        const page = await this.deps.changes(this.cursor, wait, ctrl.signal);
        if (this.ctrl !== ctrl) return;
        this.failures = 0;
        this.expiries = 0;
        this.cursor = page.cursor;
        this.apply(page.events);
        wait = page.has_more ? 0 : WAIT_S;
      } catch (e) {
        if (this.ctrl !== ctrl) return;
        if (e instanceof ApiError && (e.status === 410 || (e.status === 400 && e.code === 'invalid_cursor'))) {
          this.cursor = null;
          this.needResync = 'full';
          if (this.expiries++ > 0) await sleep(retryDelay(this.expiries - 2, this.deps.random), ctrl.signal);
          continue;
        }
        if (e instanceof ApiError && e.status === 401) {
          this.stop();
          return;
        }
        await sleep(retryDelay(this.failures++, this.deps.random), ctrl.signal);
      }
    }
  }

  private apply(events: ChangeEvent[]): void {
    let nodes = false;
    for (const ev of events) {
      if (ev.kind === 'label.created' || ev.kind === 'label.updated') {
        if (ev.label) this.deps.upsertLabel(ev.label);
      } else if (ev.kind === 'label.deleted') {
        if (ev.label) this.deps.removeLabel(ev.label.id);
        nodes = true;
      } else {
        nodes = true;
        if (USAGE_KINDS.has(ev.kind)) this.needSession = true;
      }
    }
    if (nodes) this.schedule();
  }

  private schedule(): void {
    if (this.debounce) return;
    this.debounce = setTimeout(() => {
      this.debounce = null;
      this.version++;
      if (this.needSession) this.deps.refreshSession();
      this.needSession = false;
    }, DEBOUNCE_MS);
  }

  private resync(): void {
    this.version++;
    this.deps.resync();
  }
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const t = setTimeout(done, ms);
    signal.addEventListener('abort', done, { once: true });
    function done() {
      clearTimeout(t);
      signal.removeEventListener('abort', done);
      resolve();
    }
  });
}

export const live = new Live();
