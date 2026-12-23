// Global keyboard shortcuts: when they may fire and which action a key maps to.

export type Shortcut = 'search' | 'help' | 'trash' | 'rename' | 'open' | 'selectAll' | 'clear';

/** Minimal event shape (tests pass plain objects). */
export interface KeyLike {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  target: EventTarget | null;
  defaultPrevented?: boolean;
  /** Auto-repeat of a held key: never a shortcut (holding Delete must not trash twice). */
  repeat?: boolean;
}

const TYPING = new Set(['INPUT', 'TEXTAREA', 'SELECT']);
const NON_TEXT = new Set(['checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'range', 'color']);
/** Elements whose own Enter/Space handling must win. */
const ACTIVATES = new Set(['BUTTON', 'A', 'SUMMARY']);

interface ElLike {
  tagName?: string;
  type?: string;
  isContentEditable?: boolean;
  closest?: (sel: string) => unknown;
}

/** Maps a keydown to a shortcut, or `null` while typing in a field, while a dialog or menu is open, or for other
 * keys. `dialogOpen` is passed in so the check stays pure. */
export function shortcutFor(e: KeyLike, dialogOpen: boolean): Shortcut | null {
  if (e.defaultPrevented || e.repeat || dialogOpen || e.altKey) return null;
  const t = e.target as ElLike | null;
  if (t && (isTyping(t) || t.isContentEditable)) return null;
  if (t?.closest?.('[role="menu"]')) return null;
  const mod = e.ctrlKey || e.metaKey;
  if (mod) return e.key === 'a' || e.key === 'A' ? 'selectAll' : null;
  switch (e.key) {
    case '/':
      return 'search';
    case '?':
      return 'help';
    case 'Delete':
      return 'trash';
    case 'F2':
      return 'rename';
    case 'Enter':
      return ACTIVATES.has(t?.tagName ?? '') || t?.tagName === 'INPUT' ? null : 'open';
    case 'Escape':
      return 'clear';
    default:
      return null;
  }
}

/** Text fields swallow keys; checkboxes and buttons do not (Delete on a focused row checkbox still trashes). */
function isTyping(t: ElLike): boolean {
  if (!TYPING.has(t.tagName ?? '')) return false;
  return t.tagName !== 'INPUT' || !NON_TEXT.has(t.type ?? 'text');
}

/** True when a modal dialog or an open menu is on screen (shortcuts pause). */
export function overlayOpen(doc: Document = document): boolean {
  return doc.querySelector('dialog[open], [role="menu"]') !== null;
}

export const SHORTCUTS: { keys: string[]; join?: '+' | '/'; what: string }[] = [
  { keys: ['/'], what: 'Search' },
  { keys: ['?'], what: 'Show keyboard shortcuts' },
  { keys: ['Enter'], what: 'Open the selected item' },
  { keys: ['F2'], what: 'Rename the selected item' },
  { keys: ['Delete'], what: 'Move the selection to the trash' },
  { keys: ['Ctrl', 'A'], join: '+', what: 'Select all' },
  { keys: ['Esc'], what: 'Clear the selection / close' },
  { keys: ['←', '→'], join: '/', what: 'Previous / next file in the preview' },
];
