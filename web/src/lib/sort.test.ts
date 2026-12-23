import { describe, expect, it } from 'vitest';
import { DEFAULT_SORT, foldersFirst, nextSort, parseSort, sortNodes } from './sort';
import type { NodeSnapshot } from './types';

function node(name: string, kind: 'file' | 'folder', size: number, updated_at: number): NodeSnapshot {
  return {
    id: name,
    parent_id: 'root',
    kind,
    name,
    size,
    current_revision_id: null,
    version: 1,
    created_at: 0,
    updated_at,
    trashed_at: null,
    trash_root_id: null,
    original_parent_id: null,
    labels: [],
  };
}

const list = [
  node('b.txt', 'file', 300, 3),
  node('Zeta', 'folder', 0, 1),
  node('a10.txt', 'file', 100, 5),
  node('a9.txt', 'file', 100, 2),
  node('alpha', 'folder', 0, 9),
];
const names = (s: Parameters<typeof sortNodes>[1]) => sortNodes(list, s).map((n) => n.name);

describe('sort', () => {
  it('puts folders first and sorts names naturally, case-insensitively', () => {
    expect(names({ key: 'name', dir: 'asc' })).toEqual(['alpha', 'Zeta', 'a9.txt', 'a10.txt', 'b.txt']);
    expect(names({ key: 'name', dir: 'desc' })).toEqual(['Zeta', 'alpha', 'b.txt', 'a10.txt', 'a9.txt']);
  });

  it('sorts by size with the name as tie-breaker', () => {
    expect(names({ key: 'size', dir: 'asc' })).toEqual(['alpha', 'Zeta', 'a9.txt', 'a10.txt', 'b.txt']);
    expect(names({ key: 'size', dir: 'desc' })).toEqual(['Zeta', 'alpha', 'b.txt', 'a10.txt', 'a9.txt']);
  });

  it('sorts by modification time', () => {
    expect(names({ key: 'modified', dir: 'desc' })).toEqual(['alpha', 'Zeta', 'a10.txt', 'b.txt', 'a9.txt']);
  });

  it('does not mutate the input', () => {
    const copy = [...list];
    sortNodes(list, DEFAULT_SORT);
    expect(list).toEqual(copy);
  });

  it('cycles header clicks', () => {
    expect(nextSort({ key: 'name', dir: 'asc' }, 'name')).toEqual({ key: 'name', dir: 'desc' });
    expect(nextSort({ key: 'name', dir: 'desc' }, 'size')).toEqual({ key: 'size', dir: 'asc' });
    expect(nextSort({ key: 'name', dir: 'asc' }, 'modified')).toEqual({ key: 'modified', dir: 'desc' });
  });

  it('parses persisted specs defensively', () => {
    expect(parseSort('{"key":"size","dir":"desc"}')).toEqual({ key: 'size', dir: 'desc' });
    expect(parseSort(null)).toEqual(DEFAULT_SORT);
    expect(parseSort('garbage')).toEqual(DEFAULT_SORT);
    expect(parseSort('{"key":"owner","dir":"asc"}')).toEqual(DEFAULT_SORT);
  });

  it('splits server order into folders then files, keeping each order', () => {
    expect(foldersFirst(list).map((n) => n.name)).toEqual(['Zeta', 'alpha', 'b.txt', 'a10.txt', 'a9.txt']);
  });
});
