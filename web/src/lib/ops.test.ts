import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import type { NodeSnapshot } from './types';

const calls: string[] = [];
const fail = new Map<string, ApiError>();

vi.mock('./api', async (orig) => {
  const real = await orig<typeof import('./api')>();
  const step = async (what: string, n: { id: string }) => {
    calls.push(`${what} ${n.id}`);
    const e = fail.get(`${what} ${n.id}`);
    if (e) throw e;
  };
  return {
    ...real,
    api: {
      trashNode: async (id: string) => (await step('trash', { id }), node(id)),
      restore: async (id: string) => (await step('restore', { id }), node(id)),
      node: async (id: string) => (await step('get', { id }), { ...node(id), version: 9 }),
      updateNode: async (n: NodeSnapshot, patch: { parent_id?: string }) => {
        await step(`move@v${n.version}->${patch.parent_id}`, n);
        return { ...n, parent_id: patch.parent_id ?? n.parent_id, version: n.version + 1 };
      },
    },
  };
});
vi.mock('./stores.svelte', () => ({
  toasts: { items: [] as unknown[], push: vi.fn(), error: vi.fn() },
  session: { refresh: vi.fn(async () => undefined) },
}));

const { forEach, moveNodes, trashNodes } = await import('./ops');
const { toasts } = await import('./stores.svelte');

function node(id: string, parent_id: string | null = 'root', kind: 'file' | 'folder' = 'file'): NodeSnapshot {
  return {
    id,
    parent_id,
    kind,
    name: id,
    size: 1,
    current_revision_id: null,
    version: 1,
    created_at: 0,
    updated_at: 0,
    trashed_at: null,
    trash_root_id: null,
    original_parent_id: null,
    labels: [],
  };
}

type Push = ReturnType<typeof vi.fn<(text: string, kind?: string, action?: { label: string; run: () => Promise<void> }) => void>>;
const push = () => toasts.push as unknown as Push;
const lastAction = () => push().mock.calls.at(-1)![2]!;

beforeEach(() => {
  calls.length = 0;
  fail.clear();
  vi.clearAllMocks();
});
afterEach(() => vi.clearAllMocks());

describe('forEach', () => {
  it('tries every item and reports failures once', async () => {
    const out = await forEach(['a', 'b', 'c'], async (x) => {
      if (x !== 'b') throw new Error(`no ${x}`);
      return x.toUpperCase();
    });
    expect(out.ok).toEqual([['b', 'B']]);
    expect(out.failed).toBe(2);
    expect(toasts.push).toHaveBeenCalledWith('2 of 3 items failed', 'error');
    expect(toasts.error).toHaveBeenCalledTimes(1);
  });
});

describe('trashNodes', () => {
  it('treats an item trashed along with its selected folder as gone, not failed; Undo restores only the folder', async () => {
    fail.set('trash child', new ApiError(409, 'node_trashed', 'in trash'));
    const gone = await trashNodes([node('dir', 'root', 'folder'), node('child', 'dir')]);
    expect([...gone].sort()).toEqual(['child', 'dir']);
    expect(toasts.error).not.toHaveBeenCalled();
    expect(push().mock.calls[0]![0]).toBe('2 items moved to trash');
    calls.length = 0;
    await lastAction().run();
    expect(calls).toEqual(['restore dir']);
  });

  it('restores separately trashed descendants after their ancestor (newest first)', async () => {
    const onundo = vi.fn();
    await trashNodes([node('child', 'dir'), node('dir', 'root', 'folder')], onundo);
    calls.length = 0;
    await lastAction().run();
    expect(calls).toEqual(['restore dir', 'restore child']);
    expect(onundo).toHaveBeenCalledOnce();
  });

  it('still reports real failures', async () => {
    fail.set('trash a', new ApiError(403, 'forbidden', 'no'));
    const gone = await trashNodes([node('a'), node('b')]);
    expect([...gone]).toEqual(['b']);
    expect(toasts.error).toHaveBeenCalledOnce();
  });
});

describe('moveNodes', () => {
  it('skips items already in the destination; Undo re-fetches the version and moves back', async () => {
    const dest = node('dest', 'root', 'folder');
    const moved = await moveNodes([node('a'), node('b', 'dest')], dest);
    expect(moved.map((n) => n.id)).toEqual(['a']);
    expect(calls).toEqual(['move@v1->dest a']);
    calls.length = 0;
    await lastAction().run();
    expect(calls).toEqual(['get a', 'move@v9->root a']);
  });
});
