// File kinds from name extensions: icons/colors, preview mode and grid thumbnails. Names only (the server stores
// no media types and serves every file as `application/octet-stream`).

import type { NodeSnapshot } from './types';

export type FileKind = 'folder' | 'image' | 'video' | 'audio' | 'document' | 'archive' | 'code' | 'text' | 'other';
export type PreviewMode = 'image' | 'video' | 'audio' | 'pdf' | 'text' | 'none';

const TABLE: Record<Exclude<FileKind, 'folder' | 'other'>, string[]> = {
  image: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif', 'bmp', 'svg', 'ico', 'tif', 'tiff', 'heic', 'heif'],
  video: ['mp4', 'm4v', 'webm', 'mov', 'mkv', 'avi', 'ogv', 'wmv', 'mpg', 'mpeg'],
  audio: ['mp3', 'wav', 'ogg', 'oga', 'opus', 'flac', 'm4a', 'aac', 'wma', 'aiff'],
  document: ['pdf', 'doc', 'docx', 'odt', 'rtf', 'xls', 'xlsx', 'ods', 'ppt', 'pptx', 'odp', 'pages', 'numbers', 'key', 'epub'],
  archive: ['zip', 'tar', 'gz', 'tgz', 'bz2', 'xz', 'zst', '7z', 'rar', 'iso', 'dmg'],
  code: [
    'js', 'mjs', 'cjs', 'ts', 'tsx', 'jsx', 'svelte', 'vue', 'py', 'rb', 'rs', 'go', 'java', 'kt', 'swift', 'c', 'h',
    'cc', 'cpp', 'hpp', 'cs', 'php', 'sh', 'bash', 'zsh', 'ps1', 'sql', 'html', 'htm', 'css', 'scss', 'json', 'xml',
    'yaml', 'yml', 'toml', 'ini', 'lua', 'pl', 'r', 'dart', 'scala', 'ex', 'exs', 'hs', 'zig', 'nix', 'gradle',
  ],
  text: ['txt', 'md', 'markdown', 'csv', 'tsv', 'log', 'conf', 'cfg', 'env', 'rst', 'tex', 'srt', 'vtt', 'diff', 'patch'],
};
const BY_EXT = new Map<string, FileKind>(
  Object.entries(TABLE).flatMap(([k, exts]) => exts.map((e) => [e, k as FileKind] as const)),
);
/** Extension-less names that are text. */
const TEXT_NAMES = new Set(['readme', 'license', 'makefile', 'dockerfile', 'changelog', 'authors', '.gitignore', '.env']);

/** Formats browsers decode in `<img>` (thumbnails are limited to these). */
const THUMB_EXTS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'avif']);
/** Largest file shown as a grid thumbnail (the original is loaded: no server-side thumbnails). */
export const THUMB_MAX_BYTES = 5 * 1024 * 1024;
const PREVIEW_IMAGE = new Set([...THUMB_EXTS, 'bmp', 'ico']);
const PREVIEW_VIDEO = new Set(['mp4', 'm4v', 'webm', 'ogv', 'mov']);
const PREVIEW_AUDIO = new Set(['mp3', 'wav', 'ogg', 'oga', 'opus', 'flac', 'm4a', 'aac']);

/** Lower-case extension without the dot ("" when there is none; a leading dot alone is not one). */
export function extension(name: string): string {
  const i = name.lastIndexOf('.');
  return i > 0 && i < name.length - 1 ? name.slice(i + 1).toLowerCase() : '';
}

export function fileKind(n: Pick<NodeSnapshot, 'kind' | 'name'>): FileKind {
  if (n.kind === 'folder') return 'folder';
  const ext = extension(n.name);
  if (!ext) return TEXT_NAMES.has(n.name.toLowerCase()) ? 'text' : 'other';
  return BY_EXT.get(ext) ?? 'other';
}

export function previewMode(n: Pick<NodeSnapshot, 'kind' | 'name'>): PreviewMode {
  if (n.kind === 'folder') return 'none';
  const ext = extension(n.name);
  if (PREVIEW_IMAGE.has(ext)) return 'image';
  if (PREVIEW_VIDEO.has(ext)) return 'video';
  if (PREVIEW_AUDIO.has(ext)) return 'audio';
  if (ext === 'pdf') return 'pdf';
  const k = fileKind(n);
  return k === 'code' || k === 'text' ? 'text' : 'none';
}

export function hasThumbnail(n: Pick<NodeSnapshot, 'kind' | 'name' | 'size'>): boolean {
  return n.kind === 'file' && n.size > 0 && n.size <= THUMB_MAX_BYTES && THUMB_EXTS.has(extension(n.name));
}

/** Short type name for tooltips / screen readers. */
export const KIND_LABEL: Record<FileKind, string> = {
  folder: 'Folder',
  image: 'Image',
  video: 'Video',
  audio: 'Audio',
  document: 'Document',
  archive: 'Archive',
  code: 'Code',
  text: 'Text',
  other: 'File',
};

/** PDFs larger than this are not previewed (the whole file is buffered in the browser). */
export const PDF_PREVIEW_MAX_BYTES = 64 * 1024 * 1024;

/** Bytes fetched for a text preview (`Range: bytes=0-262143`). */
export const TEXT_PREVIEW_BYTES = 256 * 1024;

/** Decodes the head of a file for a text preview: `null` for binary data (NUL bytes). A character cut by the range
 * end is dropped instead of showing a replacement char. */
export function decodePreview(buf: Uint8Array, total: number): { text: string; truncated: boolean } | null {
  if (buf.subarray(0, 8192).includes(0)) return null;
  const truncated = total > buf.length;
  let text = new TextDecoder('utf-8', { fatal: false }).decode(buf);
  if (truncated) text = text.replace(/\uFFFD$/, '');
  if (text.charCodeAt(0) === 0xfeff) text = text.slice(1);
  return { text, truncated };
}
