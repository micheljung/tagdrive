import { describe, expect, it } from 'vitest';
import { decodePreview, extension, fileKind, hasThumbnail, previewMode, THUMB_MAX_BYTES } from './filekind';

const file = (name: string, size = 10) => ({ kind: 'file' as const, name, size });

describe('filekind', () => {
  it('extracts extensions', () => {
    expect(extension('a.PNG')).toBe('png');
    expect(extension('archive.tar.gz')).toBe('gz');
    expect(extension('.bashrc')).toBe('');
    expect(extension('noext')).toBe('');
    expect(extension('trailing.')).toBe('');
  });

  it('classifies by extension', () => {
    expect(fileKind({ kind: 'folder', name: 'x.png' })).toBe('folder');
    expect(fileKind(file('Photo.JPG'))).toBe('image');
    expect(fileKind(file('clip.mp4'))).toBe('video');
    expect(fileKind(file('song.flac'))).toBe('audio');
    expect(fileKind(file('report.pdf'))).toBe('document');
    expect(fileKind(file('backup.zip'))).toBe('archive');
    expect(fileKind(file('main.rs'))).toBe('code');
    expect(fileKind(file('notes.txt'))).toBe('text');
    expect(fileKind(file('README'))).toBe('text');
    expect(fileKind(file('blob.bin'))).toBe('other');
  });

  it('picks a preview mode', () => {
    expect(previewMode(file('a.webp'))).toBe('image');
    expect(previewMode(file('a.svg'))).toBe('none'); // SVG is never rendered from user content
    expect(previewMode(file('a.webm'))).toBe('video');
    expect(previewMode(file('a.mp3'))).toBe('audio');
    expect(previewMode(file('a.json'))).toBe('text');
    expect(previewMode(file('a.html'))).toBe('text'); // shown as source text
    expect(previewMode(file('a.pdf'))).toBe('none');
    expect(previewMode({ kind: 'folder', name: 'x' })).toBe('none');
  });

  it('limits thumbnails to small raster images', () => {
    expect(hasThumbnail(file('a.png', 1000))).toBe(true);
    expect(hasThumbnail(file('a.avif', THUMB_MAX_BYTES))).toBe(true);
    expect(hasThumbnail(file('a.png', THUMB_MAX_BYTES + 1))).toBe(false);
    expect(hasThumbnail(file('a.png', 0))).toBe(false);
    expect(hasThumbnail(file('a.svg', 10))).toBe(false);
    expect(hasThumbnail(file('a.bmp', 10))).toBe(false);
    expect(hasThumbnail({ kind: 'folder', name: 'a.png', size: 10 })).toBe(false);
  });

  it('decodes text previews', () => {
    const enc = new TextEncoder();
    expect(decodePreview(enc.encode('héllo'), 6)).toEqual({ text: 'héllo', truncated: false });
    expect(decodePreview(new Uint8Array([0xef, 0xbb, 0xbf, 0x61]), 4)).toEqual({ text: 'a', truncated: false });
    // "é" cut in half by the range end: dropped, not shown as U+FFFD.
    const cut = enc.encode('abé').subarray(0, 3);
    expect(decodePreview(cut, 100)).toEqual({ text: 'ab', truncated: true });
    expect(decodePreview(new Uint8Array([0x50, 0x4b, 0x03, 0x00]), 4)).toBeNull();
  });
});
