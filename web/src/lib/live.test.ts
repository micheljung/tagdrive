import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import { DEBOUNCE_MS, Live, retryDelay, WAIT_S, type LiveDeps } from './live.svelte';
import { labels } from './stores.svelte';
import type { ChangeEvent, ChangesPage, LabelSnapshot, NodeSnapshot } from './types';

type Call = { cursor: string; wait: number; signal: AbortSignal };

/** Scripted feed: every `changes` call waits until the test answers it. */
function harness(overrides: Partial<LiveDeps> = {}) {
  const calls: Call[] = [];
  const pending: { resolve: (p: ChangesPage) => void; reject: (e: unknown) => void }[] = [];
  let cursors = 0;
  const deps: LiveDeps = {
    cursor: vi.fn(async () => `c${cursors++}`),
    changes: vi.fn(
      (cursor: string, wait: number, signal: AbortSignal) =>
        new Promise<ChangesPage>((resolve, reject) => {
          calls.push({ cursor, wait, signal });
          pending.push({ resolve, reject });
          signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
        }),
    ),
    upsertLabel: vi.fn(),
    removeLabel: vi.fn(),
    resync: vi.fn(),
    refreshSession: vi.fn(),
    random: () => 1,
    ...overrides,
  };
  const live = new Live(deps);
  const answer = async (p: Partial<ChangesPage> & { cursor: string }) => {
    pending.shift()!.resolve({ events: [], has_more: false, ...p });
    await vi.advanceTimersByTimeAsync(0);
  };
  const fail = async (e: unknown) => {
    pending.shift()!.reject(e);
    await vi.advanceTimersByTimeAsync(0);
  };
  return { live, deps, calls, answer, fail };
}

const node = { id: 'n1', name: 'x' } as NodeSnapshot;
const ev = (kind: ChangeEvent['kind'], extra: Partial<ChangeEvent> = {}): ChangeEvent => ({
  seq: 1,
  kind,
  origin: null,
  at: 0,
  ...(kind.startsWith('node.') ? { node } : {}),
  ...extra,
});

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('Live', () => {
  it('takes a cursor, long-polls and continues with the returned cursor', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.deps.cursor).toHaveBeenCalledTimes(1);
    expect(h.calls[0]).toMatchObject({ cursor: 'c0', wait: WAIT_S });
    await h.answer({ cursor: 'c0' });
    expect(h.calls[1]).toMatchObject({ cursor: 'c0', wait: WAIT_S });
    await h.answer({ cursor: 'k1', events: [ev('node.updated')] });
    expect(h.calls[2]).toMatchObject({ cursor: 'k1', wait: WAIT_S });
    expect(h.deps.cursor).toHaveBeenCalledTimes(1);
    h.live.stop();
  });

  it('re-polls immediately without waiting while has_more', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1', events: [ev('node.created')], has_more: true });
    expect(h.calls[1]).toMatchObject({ cursor: 'k1', wait: 0 });
    await h.answer({ cursor: 'k2', events: [ev('node.created')] });
    expect(h.calls[2]).toMatchObject({ cursor: 'k2', wait: WAIT_S });
    h.live.stop();
  });

  it.each([
    new ApiError(410, 'cursor_expired', 'gone'),
    new ApiError(400, 'invalid_cursor', 'bad'),
  ])('takes a fresh cursor and resyncs on $status $code', async (err) => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    const v = h.live.version;
    await h.fail(err);
    expect(h.deps.cursor).toHaveBeenCalledTimes(2);
    expect(h.calls[1]).toMatchObject({ cursor: 'c1' });
    expect(h.live.version).toBe(v + 1);
    expect(h.deps.resync).toHaveBeenCalledTimes(1);
    h.live.stop();
  });

  it('backs off on network and server errors, keeping the cursor', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1' });
    await h.fail(new ApiError(0, 'network', 'offline'));
    expect(h.calls).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(999);
    expect(h.calls).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.calls[2]).toMatchObject({ cursor: 'k1' });
    await h.fail(new ApiError(503, 'http_503', 'busy'));
    await vi.advanceTimersByTimeAsync(1999);
    expect(h.calls).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.calls[3]).toMatchObject({ cursor: 'k1' });
    await h.answer({ cursor: 'k2' });
    await h.fail(new ApiError(0, 'network', 'offline'));
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.calls).toHaveLength(6);
    expect(h.calls[5]).toMatchObject({ cursor: 'k2' });
    expect(h.deps.cursor).toHaveBeenCalledTimes(1);
    expect(h.deps.resync).not.toHaveBeenCalled();
    h.live.stop();
  });

  it('caps and jitters the retry delay', () => {
    expect(retryDelay(0, () => 1)).toBe(1000);
    expect(retryDelay(3, () => 1)).toBe(8000);
    expect(retryDelay(10, () => 1)).toBe(30_000);
    expect(retryDelay(10, () => 0)).toBe(15_000);
  });

  it('coalesces bursts into one debounced bump and session refresh', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1', events: [ev('node.created'), ev('node.updated')], has_more: true });
    await h.answer({ cursor: 'k2', events: [ev('node.trashed')] });
    expect(h.live.version).toBe(1);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(h.live.version).toBe(2);
    expect(h.deps.refreshSession).toHaveBeenCalledTimes(1);
    await h.answer({ cursor: 'k3', events: [ev('node.labels')] });
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(h.live.version).toBe(3);
    expect(h.deps.refreshSession).toHaveBeenCalledTimes(1);
    h.live.stop();
  });

  it('pauses (aborting the poll) and resumes from the stored cursor', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1' });
    h.live.pause();
    expect(h.calls[1]!.signal.aborted).toBe(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(h.calls).toHaveLength(2);
    h.live.resume();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.calls[2]).toMatchObject({ cursor: 'k1' });
    expect(h.deps.cursor).toHaveBeenCalledTimes(1);
    h.live.stop();
  });

  it('applies label events to the labels store', async () => {
    const h = harness({
      upsertLabel: (l) => labels.upsert(l),
      removeLabel: (id) => labels.remove(id),
    });
    labels.list = [];
    const a: LabelSnapshot = { id: 'a', name: 'Beta', color: null, created_at: 1 };
    const b: LabelSnapshot = { id: 'b', name: 'Alpha', color: '#f00', created_at: 2 };
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1', events: [ev('label.created', { label: a }), ev('label.created', { label: b })] });
    expect(labels.list.map((l) => l.name)).toEqual(['Alpha', 'Beta']);
    await h.answer({ cursor: 'k2', events: [ev('label.updated', { label: { ...a, name: 'Aardvark' } })] });
    expect(labels.list.map((l) => l.name)).toEqual(['Aardvark', 'Alpha']);
    await h.answer({ cursor: 'k3', events: [ev('label.deleted', { label: b })] });
    expect(labels.list.map((l) => l.id)).toEqual(['a']);
    expect(h.live.version).toBe(1);
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS);
    expect(h.live.version).toBe(2);
    h.live.stop();
  });

  it('bumps version once after the first cursor without a full resync', async () => {
    const h = harness();
    h.live.start();
    expect(h.live.version).toBe(0);
    await vi.advanceTimersByTimeAsync(0);
    expect(h.live.version).toBe(1);
    expect(h.deps.resync).not.toHaveBeenCalled();
    await h.answer({ cursor: 'k1' });
    expect(h.live.version).toBe(1);
    h.live.stop();
  });

  it('started while hidden takes the first cursor (and bumps) only once visible', async () => {
    const doc = Object.assign(new EventTarget(), { hidden: true });
    vi.stubGlobal('document', doc);
    try {
      const h = harness();
      h.live.start();
      await vi.advanceTimersByTimeAsync(0);
      expect(h.deps.cursor).not.toHaveBeenCalled();
      expect(h.live.version).toBe(0);
      doc.hidden = false;
      doc.dispatchEvent(new Event('visibilitychange'));
      await vi.advanceTimersByTimeAsync(0);
      expect(h.deps.cursor).toHaveBeenCalledTimes(1);
      expect(h.live.version).toBe(1);
      expect(h.deps.resync).not.toHaveBeenCalled();
      doc.hidden = true;
      doc.dispatchEvent(new Event('visibilitychange'));
      expect(h.calls[0]!.signal.aborted).toBe(true);
      h.live.stop();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('keeps a pending resync across a pause during the cursor fetch', async () => {
    let release: (c: string) => void = () => undefined;
    let n = 0;
    const h = harness({
      cursor: vi.fn((signal: AbortSignal) =>
        n++ === 0
          ? Promise.resolve('c0')
          : new Promise<string>((resolve, reject) => {
              release = resolve;
              signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
            }),
      ),
    });
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.fail(new ApiError(410, 'cursor_expired', 'gone'));
    expect(h.deps.cursor).toHaveBeenCalledTimes(2);
    h.live.pause();
    await vi.advanceTimersByTimeAsync(0);
    h.live.resume();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.deps.cursor).toHaveBeenCalledTimes(3);
    release('c9');
    await vi.advanceTimersByTimeAsync(0);
    expect(h.deps.resync).toHaveBeenCalledTimes(1);
    expect(h.calls.at(-1)).toMatchObject({ cursor: 'c9' });
    h.live.stop();
  });

  it('backs off on repeated 410s until a page succeeds', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.fail(new ApiError(410, 'cursor_expired', 'gone'));
    expect(h.deps.cursor).toHaveBeenCalledTimes(2); // first one: immediate
    await h.fail(new ApiError(410, 'cursor_expired', 'gone'));
    expect(h.deps.cursor).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1000);
    expect(h.deps.cursor).toHaveBeenCalledTimes(3);
    await h.fail(new ApiError(410, 'cursor_expired', 'gone'));
    await vi.advanceTimersByTimeAsync(1999);
    expect(h.deps.cursor).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.deps.cursor).toHaveBeenCalledTimes(4);
    await h.answer({ cursor: 'k1' });
    await h.fail(new ApiError(410, 'cursor_expired', 'gone'));
    expect(h.deps.cursor).toHaveBeenCalledTimes(5);
    h.live.stop();
  });

  it('stops on 401', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.fail(new ApiError(401, 'unauthorized', 'Signing in…'));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(h.calls).toHaveLength(1);
    h.live.resume();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.calls).toHaveLength(1);
  });

  it('runs one loop when started twice', async () => {
    const h = harness();
    h.live.start();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.deps.cursor).toHaveBeenCalledTimes(1);
    expect(h.calls).toHaveLength(1);
    h.live.stop();
  });

  it('pausing during the backoff sleep and resuming runs a single loop', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.fail(new ApiError(0, 'network', 'offline'));
    h.live.pause();
    h.live.resume();
    await vi.advanceTimersByTimeAsync(0);
    expect(h.calls).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(h.calls).toHaveLength(2);
    expect(h.calls[1]).toMatchObject({ cursor: 'c0' });
    h.live.stop();
  });

  it('stop() cancels a pending debounced bump', async () => {
    const h = harness();
    h.live.start();
    await vi.advanceTimersByTimeAsync(0);
    await h.answer({ cursor: 'k1', events: [ev('node.created')] });
    h.live.stop();
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS * 4);
    expect(h.live.version).toBe(1);
    expect(h.deps.refreshSession).not.toHaveBeenCalled();
  });
});
