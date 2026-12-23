import { describe, expect, it, vi } from 'vitest';
import { folderResolver, fromInput } from './tree';

describe('fromInput', () => {
  it('splits webkitRelativePath into the directory path', () => {
    const f = (p: string) => Object.assign(new File(['x'], p.split('/').pop()!), { webkitRelativePath: p });
    const t = fromInput([f('Photos/2024/a.jpg'), f('Photos/b.jpg'), new File(['x'], 'loose.txt')]);
    expect(t.files.map((p) => p.dir)).toEqual([['Photos', '2024'], ['Photos'], []]);
  });
});

describe('folderResolver', () => {
  it('creates each folder once, parents first', async () => {
    const ensure = vi.fn(async (parent: string, name: string) => `${parent}/${name}`);
    const resolve = folderResolver('root', ensure);
    const [a, b, c, d] = await Promise.all([
      resolve(['P', 'x']),
      resolve(['P', 'x']),
      resolve(['P', 'y']),
      resolve([]),
    ]);
    expect([a, b, c, d]).toEqual(['root/P/x', 'root/P/x', 'root/P/y', 'root']);
    expect(ensure.mock.calls).toEqual([['root', 'P'], ['root/P', 'x'], ['root/P', 'y']]);
  });

  it('retries after a failure', async () => {
    const ensure = vi.fn().mockRejectedValueOnce(new Error('boom')).mockResolvedValue('id');
    const resolve = folderResolver('root', ensure);
    await expect(resolve(['P'])).rejects.toThrow('boom');
    await expect(resolve(['P'])).resolves.toBe('id');
  });
});
