import { describe, expect, it } from 'vitest';
import { allState, click, EMPTY, prune, range, selectAll, toggle } from './selection';

const order = ['a', 'b', 'c', 'd', 'e'];
const ids = (s: { ids: ReadonlySet<string> }) => [...s.ids].sort();
const plain = { toggle: false, range: false };

describe('selection', () => {
  it('plain click selects only the item', () => {
    let s = click(EMPTY, order, 'b', plain);
    s = click(s, order, 'd', plain);
    expect(ids(s)).toEqual(['d']);
    expect(s.anchor).toBe('d');
  });

  it('ctrl/cmd click toggles', () => {
    let s = click(EMPTY, order, 'b', { toggle: true, range: false });
    s = click(s, order, 'd', { toggle: true, range: false });
    expect(ids(s)).toEqual(['b', 'd']);
    s = click(s, order, 'b', { toggle: true, range: false });
    expect(ids(s)).toEqual(['d']);
  });

  it('shift click selects a range from the anchor, in both directions', () => {
    let s = click(EMPTY, order, 'b', plain);
    s = click(s, order, 'd', { toggle: false, range: true });
    expect(ids(s)).toEqual(['b', 'c', 'd']);
    s = click(s, order, 'a', { toggle: false, range: true });
    expect(ids(s)).toEqual(['a', 'b']);
    expect(s.anchor).toBe('b');
  });

  it('ctrl+shift adds the range to the selection', () => {
    let s = click(EMPTY, order, 'a', plain);
    s = click(s, order, 'd', { toggle: true, range: false });
    s = click(s, order, 'e', { toggle: true, range: true });
    expect(ids(s)).toEqual(['a', 'd', 'e']);
  });

  it('shift click without an anchor acts as a plain click', () => {
    expect(ids(click(EMPTY, order, 'c', { toggle: false, range: true }))).toEqual(['c']);
  });

  it('range tolerates unknown ids', () => {
    expect(range(order, 'x', 'c')).toEqual(['c']);
    expect(range(order, 'a', 'x')).toEqual([]);
  });

  it('prunes vanished items and keeps identity otherwise', () => {
    const s = selectAll(order);
    expect(prune(s, order)).toBe(s);
    const p = prune(s, ['a', 'c']);
    expect(ids(p)).toEqual(['a', 'c']);
    expect(prune(toggle(EMPTY, 'z'), order).anchor).toBeNull();
  });

  it('reports the select-all state', () => {
    expect(allState(EMPTY, order)).toBe('none');
    expect(allState(toggle(EMPTY, 'a'), order)).toBe('some');
    expect(allState(selectAll(order), order)).toBe('all');
  });
});
