// Internal drag & drop of nodes (move). `dataTransfer` data is unreadable during dragover, so the dragged nodes
// live here; the custom type marks the drag as internal so the drive's file-upload overlay ignores it.

import type { NodeSnapshot } from './types';

export const DND_TYPE = 'application/x-tagdrive-nodes';

class Dnd {
  nodes = $state<NodeSnapshot[] | null>(null);
}
export const dnd = new Dnd();

// A dragged row removed mid-drag (moved, live refresh) never gets its dragend: clear on any drop/dragend reaching the
// window, and on the first pointer move after a drag (browsers send no pointer events while dragging).
if (typeof window !== 'undefined') {
  const clear = () => {
    if (dnd.nodes) dnd.nodes = null;
  };
  window.addEventListener('dragend', clear, true);
  window.addEventListener('drop', clear); // bubble: drop targets read `dnd.nodes` first
  window.addEventListener('pointermove', clear, { passive: true });
}

/** True for drags of our own nodes. */
export function isNodeDrag(e: DragEvent): boolean {
  return dnd.nodes !== null && Array.from(e.dataTransfer?.types ?? []).includes(DND_TYPE);
}

/** Whether `folder` may receive the current drag (not one of the dragged nodes, not their current parent only). */
export function canDropOn(folder: Pick<NodeSnapshot, 'id'>): boolean {
  const ns = dnd.nodes;
  return !!ns && ns.length > 0 && !ns.some((n) => n.id === folder.id) && ns.some((n) => n.parent_id !== folder.id);
}
