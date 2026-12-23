import { describe, expect, it } from 'vitest';
import { clampQuery, locationOf, MAX_Q_BYTES, modifiedAfter, parseSearch, searchHref, type Ancestor } from './search';

describe('search query', () => {
  it('parses and validates URL params', () => {
    expect(parseSearch('?q=a%20b&type=image&modified=7d&labels=l1,l2,l1&sort=modified')).toEqual({
      q: 'a b',
      type: 'image',
      modified: '7d',
      labels: ['l1', 'l2'],
      sort: 'modified',
    });
    expect(parseSearch('?type=exe&modified=ages&sort=size')).toEqual({
      q: '',
      type: null,
      modified: null,
      labels: [],
      sort: 'name',
    });
  });

  it('builds canonical hrefs that round-trip', () => {
    expect(searchHref({ q: 'x' })).toBe('/search?q=x');
    expect(searchHref({})).toBe('/search');
    const q = { q: 'Straße & co', type: 'file', modified: 'year', labels: ['a', 'b'], sort: 'modified' } as const;
    const href = searchHref({ ...q, labels: [...q.labels] });
    expect(href).toBe('/search?q=Stra%C3%9Fe+%26+co&type=file&modified=year&labels=a%2Cb&sort=modified');
    expect(parseSearch(href.slice('/search'.length))).toEqual({ ...q, labels: ['a', 'b'] });
  });

  it('computes local-time lower bounds for modified filters', () => {
    const now = new Date(2026, 4, 20, 15, 30); // 20 May 2026, 15:30 local
    expect(modifiedAfter(null, now)).toBeUndefined();
    expect(modifiedAfter('today', now)).toBe(new Date(2026, 4, 20).getTime());
    expect(modifiedAfter('7d', now)).toBe(new Date(2026, 4, 14).getTime());
    expect(modifiedAfter('30d', now)).toBe(new Date(2026, 3, 21).getTime());
    expect(modifiedAfter('year', now)).toBe(new Date(2026, 0, 1).getTime());
  });

  it('clamps q to the server byte limit without splitting characters', () => {
    expect(clampQuery('abc')).toBe('abc');
    const long = 'ä'.repeat(200); // 400 bytes
    const out = clampQuery(long);
    expect(new TextEncoder().encode(out).length).toBeLessThanOrEqual(MAX_Q_BYTES);
    expect(out).toBe('ä'.repeat(127));
  });
});

describe('locationOf', () => {
  const anc = new Map<string, Ancestor>(
    [
      { id: 'root', parent_id: null, name: '' },
      { id: 'p', parent_id: 'root', name: 'Projects' },
      { id: 'q', parent_id: 'p', name: '2026' },
    ].map((a) => [a.id, a]),
  );

  it('walks up to the root', () => {
    expect(locationOf('q', anc)).toEqual({ folder: 'q', names: ['My Drive', 'Projects', '2026'] });
    expect(locationOf('root', anc)).toEqual({ folder: null, names: ['My Drive'] });
  });

  it('gives up on incomplete or cyclic chains', () => {
    expect(locationOf(null, anc)).toBeNull();
    expect(locationOf('missing', anc)).toBeNull();
    const cyc = new Map<string, Ancestor>([
      ['x', { id: 'x', parent_id: 'y', name: 'x' }],
      ['y', { id: 'y', parent_id: 'x', name: 'y' }],
    ]);
    expect(locationOf('x', cyc)).toBeNull();
  });
});
