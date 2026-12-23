// Folder uploads: turns a picked directory (`<input webkitdirectory>`) or a dropped one (`webkitGetAsEntry`) into
// files with their directory path, and creates the missing folders (reusing existing ones of the same name).

import { api, ApiError } from './api';

export interface Picked {
  file: File;
  /** Folder names from the upload target down to the file's parent (empty: directly in the target). */
  dir: string[];
}

export interface PickedTree {
  files: Picked[];
  /** Directories without files (drops only: a directory input lists files alone). */
  emptyDirs: string[][];
}

/** Files of a `webkitdirectory` input: `webkitRelativePath` is `root/sub/name`. */
export function fromInput(list: Iterable<File>): PickedTree {
  const files: Picked[] = [];
  for (const file of list) {
    const parts = (file.webkitRelativePath || file.name).split('/').filter(Boolean);
    files.push({ file, dir: parts.slice(0, -1) });
  }
  return { files, emptyDirs: [] };
}

const entryFile = (e: FileSystemFileEntry) => new Promise<File>((res, rej) => e.file(res, rej));

async function readAll(dir: FileSystemDirectoryEntry): Promise<FileSystemEntry[]> {
  const reader = dir.createReader();
  const out: FileSystemEntry[] = [];
  for (;;) {
    // `readEntries` returns at most ~100 entries per call; an empty batch ends the listing.
    const batch = await new Promise<FileSystemEntry[]>((res, rej) => reader.readEntries(res, rej));
    if (batch.length === 0) return out;
    out.push(...batch);
  }
}

async function walk(entry: FileSystemEntry, dir: string[], into: PickedTree): Promise<void> {
  if (entry.isFile) {
    into.files.push({ file: await entryFile(entry as FileSystemFileEntry), dir });
    return;
  }
  const here = [...dir, entry.name];
  const kids = await readAll(entry as FileSystemDirectoryEntry);
  if (kids.length === 0) into.emptyDirs.push(here);
  for (const k of kids) await walk(k, here, into);
}

/** Everything in a drop, directories expanded. Entries are grabbed synchronously (the DataTransfer is only readable
 * during the event); `loose` are plain files for browsers without the entries API. */
export async function fromDrop(dt: DataTransfer): Promise<PickedTree> {
  const entries: FileSystemEntry[] = [];
  const loose: File[] = [];
  for (const item of Array.from(dt.items ?? [])) {
    if (item.kind !== 'file') continue;
    const entry = item.webkitGetAsEntry?.();
    if (entry) entries.push(entry);
    else {
      const f = item.getAsFile();
      if (f) loose.push(f);
    }
  }
  const out: PickedTree = { files: loose.map((file) => ({ file, dir: [] })), emptyDirs: [] };
  for (const e of entries) await walk(e, [], out);
  return out;
}

/** True when the drop contains a directory (so the plain `files` list would be wrong). */
export function dropHasDirectory(dt: DataTransfer): boolean {
  return Array.from(dt.items ?? []).some((i) => i.kind === 'file' && i.webkitGetAsEntry?.()?.isDirectory);
}

/** Creates (or reuses) the folder `name` under `parent`; returns its id. */
export async function ensureFolder(parent: string, name: string): Promise<string> {
  try {
    return (await api.createFolder(parent, name)).id;
  } catch (e) {
    if (!(e instanceof ApiError) || e.code !== 'name_conflict') throw e;
    const kids = await api.children(parent);
    // The server matches names normalized (NFC) and case-folded; macOS hands out decomposed (NFD) names.
    const key = (s: string) => s.normalize('NFC').toLowerCase();
    const hit = kids.find((n) => n.kind === 'folder' && (n.name === name || key(n.name) === key(name)));
    if (!hit) throw e; // a file of that name is in the way
    return hit.id;
  }
}

/** Resolver for directory paths below `root`; concurrent lookups of one path share a single request. */
export function folderResolver(root: string, ensure: (parent: string, name: string) => Promise<string> = ensureFolder) {
  const cache = new Map<string, Promise<string>>();
  const resolve = (dir: readonly string[]): Promise<string> => {
    if (dir.length === 0) return Promise.resolve(root);
    const key = JSON.stringify(dir);
    let p = cache.get(key);
    if (!p) {
      p = resolve(dir.slice(0, -1)).then((parent) => ensure(parent, dir[dir.length - 1]!));
      p.catch(() => cache.delete(key)); // a failure may be retried by the next file
      cache.set(key, p);
    }
    return p;
  };
  return resolve;
}
