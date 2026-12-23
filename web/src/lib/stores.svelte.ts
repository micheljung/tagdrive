// Shared app state: current user, labels, toasts, uploads.

import { api, describe } from './api';
import { folderResolver, type PickedTree } from './tree';
import { Upload, type UploadView } from './upload';
import type { LabelSnapshot, Me } from './types';

class Session {
  me = $state<Me | null>(null);
  error = $state<string | null>(null);

  async refresh(): Promise<void> {
    try {
      this.me = await api.me();
    } catch (e) {
      this.error = describe(e);
    }
  }
}
export const session = new Session();

class Labels {
  list = $state<LabelSnapshot[]>([]);
  loaded = $state(false);
  byId = $derived(new Map(this.list.map((l) => [l.id, l])));

  async refresh(): Promise<void> {
    this.list = await api.labels();
    this.loaded = true;
  }

  upsert(l: LabelSnapshot): void {
    const i = this.list.findIndex((x) => x.id === l.id);
    const next = i >= 0 ? this.list.map((x) => (x.id === l.id ? l : x)) : [...this.list, l];
    this.list = next.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
  }

  remove(id: string): void {
    this.list = this.list.filter((l) => l.id !== id);
  }
}
export const labels = new Labels();

export interface ToastAction {
  label: string;
  run: () => void;
}
export interface Toast {
  id: number;
  text: string;
  kind: 'info' | 'error';
  action?: ToastAction;
}
class Toasts {
  items = $state<Toast[]>([]);
  private seq = 0;

  /** Toasts with an action (Undo) stay longer so there is time to use it. */
  push(text: string, kind: Toast['kind'] = 'info', action?: ToastAction): void {
    const id = ++this.seq;
    this.items = [...this.items, { id, text, kind, action }];
    setTimeout(() => this.dismiss(id), action ? 8000 : kind === 'error' ? 7000 : 3500);
  }

  error(e: unknown): void {
    this.push(describe(e), 'error');
  }

  dismiss(id: number): void {
    this.items = this.items.filter((t) => t.id !== id);
  }
}
export const toasts = new Toasts();

export interface UploadItem {
  key: number;
  view: UploadView;
  upload: Upload;
  parentId: string;
}

/** Upload queue: at most two uploads run at once (server allows 8 active sessions per user). */
class Uploads {
  items = $state<UploadItem[]>([]);
  /** Bumped whenever an upload commits into a folder (views refresh). */
  committed = $state(0);
  private seq = 0;
  private running = 0;
  private static readonly PARALLEL = 2;

  add(files: Iterable<File>, parentId: string): void {
    for (const f of files) {
      const view = $state<UploadView>({
        name: f.name,
        size: f.size,
        sent: 0,
        phase: 'queued',
        error: null,
        sessionId: null,
        nodeId: null,
      });
      const upload = new Upload(f, parentId, view);
      this.items = [...this.items, { key: ++this.seq, view, upload, parentId }];
    }
    this.pump();
  }

  /** Uploads a picked/dropped directory tree below `parentId`, creating the folders first (empty ones too). */
  async addTree(tree: PickedTree, parentId: string): Promise<void> {
    const resolve = folderResolver(parentId);
    try {
      for (const d of tree.emptyDirs) await resolve(d);
      for (const { file, dir } of tree.files) this.add([file], await resolve(dir));
      if (tree.files.length === 0) this.committed++;
    } catch (e) {
      toasts.error(e);
    }
    this.committed++; // new folders show up in the listing
  }

  private pump(): void {
    for (const it of this.items) {
      if (this.running >= Uploads.PARALLEL) return;
      if (it.view.phase !== 'queued') continue;
      this.running++;
      it.view.phase = 'uploading';
      it.upload
        .run()
        .then(() => {
          this.committed++;
          void session.refresh();
        })
        .catch(() => undefined)
        .finally(() => {
          this.running--;
          this.pump();
        });
    }
  }

  get active(): boolean {
    return this.items.some((i) => !['done', 'error', 'cancelled'].includes(i.view.phase));
  }

  clearFinished(): void {
    this.items = this.items.filter((i) => !['done', 'error', 'cancelled'].includes(i.view.phase));
  }
}
export const uploads = new Uploads();
