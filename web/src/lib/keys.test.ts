import { describe, expect, it } from 'vitest';
import { shortcutFor, type KeyLike } from './keys';

function el(tagName: string, extra: Record<string, unknown> = {}) {
  return { tagName, closest: () => null, ...extra } as unknown as EventTarget;
}
function ev(key: string, target: EventTarget | null = el('BODY'), mods: Partial<KeyLike> = {}): KeyLike {
  return { key, ctrlKey: false, metaKey: false, altKey: false, target, ...mods };
}

describe('shortcutFor', () => {
  it('maps keys', () => {
    expect(shortcutFor(ev('/'), false)).toBe('search');
    expect(shortcutFor(ev('?'), false)).toBe('help');
    expect(shortcutFor(ev('Delete'), false)).toBe('trash');
    expect(shortcutFor(ev('F2'), false)).toBe('rename');
    expect(shortcutFor(ev('Enter'), false)).toBe('open');
    expect(shortcutFor(ev('Escape'), false)).toBe('clear');
    expect(shortcutFor(ev('a', el('BODY'), { ctrlKey: true }), false)).toBe('selectAll');
    expect(shortcutFor(ev('a', el('BODY'), { metaKey: true }), false)).toBe('selectAll');
    expect(shortcutFor(ev('x'), false)).toBeNull();
    expect(shortcutFor(ev('c', el('BODY'), { ctrlKey: true }), false)).toBeNull();
  });

  it('stays quiet while typing, in dialogs and menus', () => {
    expect(shortcutFor(ev('/', el('INPUT', { type: 'text' })), false)).toBeNull();
    expect(shortcutFor(ev('Delete', el('INPUT', { type: 'search' })), false)).toBeNull();
    expect(shortcutFor(ev('a', el('TEXTAREA'), { ctrlKey: true }), false)).toBeNull();
    expect(shortcutFor(ev('?', el('DIV', { isContentEditable: true })), false)).toBeNull();
    expect(shortcutFor(ev('Delete'), true)).toBeNull();
    expect(shortcutFor(ev('Delete', el('BUTTON', { closest: () => ({}) })), false)).toBeNull();
    expect(shortcutFor(ev('/', el('BODY'), { altKey: true }), false)).toBeNull();
    expect(shortcutFor({ ...ev('/'), defaultPrevented: true }, false)).toBeNull();
    expect(shortcutFor({ ...ev('Delete'), repeat: true }, false)).toBeNull(); // held key: once only
  });

  it('lets focused controls keep Enter but not Delete', () => {
    expect(shortcutFor(ev('Enter', el('BUTTON')), false)).toBeNull();
    expect(shortcutFor(ev('Enter', el('A')), false)).toBeNull();
    expect(shortcutFor(ev('Enter', el('INPUT', { type: 'checkbox' })), false)).toBeNull();
    expect(shortcutFor(ev('Delete', el('INPUT', { type: 'checkbox' })), false)).toBe('trash');
    expect(shortcutFor(ev('Delete', el('BUTTON')), false)).toBe('trash');
  });
});
