// Per-browser listing preferences (sort column, list/grid), persisted in localStorage.

import { parseSort, type SortSpec } from './sort';

const SORT_KEY = 'tagdrive.sort';
const VIEW_KEY = 'tagdrive.view';

export type ViewMode = 'list' | 'grid';

function read(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null; // storage disabled
  }
}

function write(key: string, v: string): void {
  try {
    localStorage.setItem(key, v);
  } catch {
    // storage disabled: the preference lasts for this tab only
  }
}

class Prefs {
  #sort = $state<SortSpec>(parseSort(read(SORT_KEY)));
  #view = $state<ViewMode>(read(VIEW_KEY) === 'grid' ? 'grid' : 'list');

  get sort(): SortSpec {
    return this.#sort;
  }
  set sort(s: SortSpec) {
    this.#sort = s;
    write(SORT_KEY, JSON.stringify(s));
  }

  get view(): ViewMode {
    return this.#view;
  }
  set view(v: ViewMode) {
    this.#view = v;
    write(VIEW_KEY, v);
  }
}

export const prefs = new Prefs();
