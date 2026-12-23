// Contract between NodeList (state, actions) and its two renderings, NodeTable and NodeGrid.

import type { Location } from './search';
import type { NodeSnapshot } from './types';

export interface ItemHandlers {
  /** Click on the row/tile background (selection). */
  click: (e: MouseEvent, n: NodeSnapshot) => void;
  /** Checkbox toggled (`range` = shift held). */
  check: (n: NodeSnapshot, range: boolean) => void;
  /** Click on the name: folders navigate (plain link), files open the preview. */
  openFile: (e: MouseEvent, n: NodeSnapshot) => void;
  context: (e: MouseEvent, n: NodeSnapshot) => void;
  dragstart: (e: DragEvent, n: NodeSnapshot) => void;
  dragend: () => void;
  dragover: (e: DragEvent, n: NodeSnapshot) => void;
  dragleave: (e: DragEvent, n: NodeSnapshot) => void;
  drop: (e: DragEvent, n: NodeSnapshot) => void;
}

export type Locate = (n: NodeSnapshot) => Location | null;

/** Whether a click landed on something with its own behaviour (links, buttons, inputs, menus). */
export function onControl(e: Event): boolean {
  const t = e.target as Element | null;
  return !!t?.closest?.('a, button, input, label, [role="menu"], .pop');
}
