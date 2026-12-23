// Pure selection model for listings: click / ctrl-click / shift-click over an ordered list of ids.

export interface Selection {
  ids: ReadonlySet<string>;
  /** Where the next shift-click range starts (the last plainly or ctrl-clicked item). */
  anchor: string | null;
}

export const EMPTY: Selection = { ids: new Set(), anchor: null };

export type ClickMods = { toggle: boolean; range: boolean };

/** Applies a click on `id` given the visible `order`. */
export function click(sel: Selection, order: readonly string[], id: string, mods: ClickMods): Selection {
  if (mods.range && sel.anchor !== null && order.includes(sel.anchor)) {
    const r = range(order, sel.anchor, id);
    const ids = mods.toggle ? new Set([...sel.ids, ...r]) : new Set(r);
    return { ids, anchor: sel.anchor };
  }
  if (mods.toggle) return toggle(sel, id);
  return { ids: new Set([id]), anchor: id };
}

export function toggle(sel: Selection, id: string): Selection {
  const ids = new Set(sel.ids);
  if (ids.has(id)) ids.delete(id);
  else ids.add(id);
  return { ids, anchor: id };
}

/** Inclusive range between `a` and `b` in `order` (either direction). */
export function range(order: readonly string[], a: string, b: string): string[] {
  const i = order.indexOf(a);
  const j = order.indexOf(b);
  if (i < 0 || j < 0) return j >= 0 ? [b] : [];
  return order.slice(Math.min(i, j), Math.max(i, j) + 1);
}

export function selectAll(order: readonly string[]): Selection {
  return { ids: new Set(order), anchor: order[0] ?? null };
}

/** Drops ids that are no longer listed; returns `sel` itself when nothing changed (no needless updates). */
export function prune(sel: Selection, present: readonly string[]): Selection {
  const live = new Set(present);
  if ([...sel.ids].every((id) => live.has(id)) && (sel.anchor === null || live.has(sel.anchor))) return sel;
  return {
    ids: new Set([...sel.ids].filter((id) => live.has(id))),
    anchor: sel.anchor !== null && live.has(sel.anchor) ? sel.anchor : null,
  };
}

/** Select-all checkbox state. */
export function allState(sel: Selection, order: readonly string[]): 'none' | 'some' | 'all' {
  const n = order.filter((id) => sel.ids.has(id)).length;
  return n === 0 ? 'none' : n === order.length ? 'all' : 'some';
}
