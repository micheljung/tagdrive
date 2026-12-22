import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import { backoff, isRetryable, nextChunk, offsetHint, Upload, type Transport } from './upload';
import type { CreateUpload, UploadStatus } from './types';

const MiB = 1024 * 1024;

describe('nextChunk', () => {
  it('splits into fixed chunks with a short tail', () => {
    const size = 20 * MiB + 5;
    const ranges = [];
    let off = 0;
    while (off < size) {
      const r = nextChunk(off, size);
      ranges.push(r);
      off = r.end;
    }
    expect(ranges).toEqual([
      { start: 0, end: 8 * MiB },
      { start: 8 * MiB, end: 16 * MiB },
      { start: 16 * MiB, end: 20 * MiB + 5 },
    ]);
  });

  it('resumes from an arbitrary durable offset', () => {
    expect(nextChunk(3 * MiB + 7, 9 * MiB)).toEqual({ start: 3 * MiB + 7, end: 9 * MiB });
    expect(nextChunk(9 * MiB, 9 * MiB)).toEqual({ start: 9 * MiB, end: 9 * MiB });
  });

  it('rejects offsets outside the file', () => {
    expect(() => nextChunk(-1, 10)).toThrow(RangeError);
    expect(() => nextChunk(11, 10)).toThrow(RangeError);
  });
});

describe('backoff / retry classification', () => {
  it('grows exponentially and caps', () => {
    const mid = () => 0.5;
    expect([1, 2, 3, 4, 10].map((a) => backoff(a, mid))).toEqual([500, 1000, 2000, 4000, 15000]);
    expect(backoff(1, () => 0)).toBe(400);
    expect(backoff(1, () => 1)).toBe(600);
  });

  it('retries network, 5xx, busy and offset mismatch only', () => {
    expect(isRetryable(new ApiError(0, 'network', ''))).toBe(true);
    expect(isRetryable(new ApiError(503, 'unavailable', ''))).toBe(true);
    expect(isRetryable(new ApiError(409, 'upload_busy', ''))).toBe(true);
    expect(isRetryable(new ApiError(409, 'offset_mismatch', ''))).toBe(true);
    expect(isRetryable(new ApiError(409, 'name_conflict', ''))).toBe(false);
    expect(isRetryable(new ApiError(507, 'quota_exceeded', ''))).toBe(false);
    expect(isRetryable(new ApiError(413, 'payload_too_large', ''))).toBe(false);
    expect(isRetryable(new Error('x'))).toBe(false);
  });

  it('reads the durable offset from offset_mismatch details', () => {
    expect(offsetHint(new ApiError(409, 'offset_mismatch', '', { received_bytes: 42 }))).toBe(42);
    expect(offsetHint(new ApiError(409, 'offset_mismatch', '', { received_bytes: -1 }))).toBeNull();
    expect(offsetHint(new ApiError(409, 'upload_busy', '', { received_bytes: 42 }))).toBeNull();
  });
});

/** In-memory upload-session server mirroring §3.7 semantics. */
class FakeServer implements Transport {
  received = 0;
  size = 0;
  bytes: Uint8Array = new Uint8Array();
  status_: UploadStatus['status'] = 'receiving';
  patches: { offset: number; len: number }[] = [];
  heads = 0;
  polls = 0;
  /** Called before each PATCH; may throw or return the number of bytes to accept durably before failing. */
  failPatch: ((n: number, offset: number) => number | null) | null = null;
  processingPolls = 2;
  finalStatus: UploadStatus['status'] = 'committed';

  private st(): UploadStatus {
    return {
      id: 'u1',
      status: this.status_,
      parent_id: 'p',
      name: 'f.bin',
      target_node_id: null,
      declared_size: this.size,
      received_bytes: this.received,
      result_node_id: this.status_ === 'committed' ? 'n1' : null,
      result_revision_id: this.status_ === 'committed' ? 'r1' : null,
      error: this.status_ === 'failed' ? 'quota_exceeded' : null,
      expires_at: 0,
    };
  }

  async create(req: CreateUpload) {
    this.size = req.size;
    this.bytes = new Uint8Array(req.size);
    return this.st();
  }

  async patch(_id: string, offset: number, body: Blob, onProgress: (n: number) => void) {
    const n = this.patches.length;
    this.patches.push({ offset, len: body.size });
    if (offset !== this.received) {
      throw new ApiError(409, 'offset_mismatch', 'mismatch', { received_bytes: this.received });
    }
    const data = new Uint8Array(await body.arrayBuffer());
    const partial = this.failPatch?.(n, offset) ?? null;
    if (partial !== null) {
      // Connection drops after `partial` bytes became durable.
      this.bytes.set(data.subarray(0, partial), offset);
      this.received += partial;
      onProgress(Math.min(data.length, partial + 1000));
      throw new ApiError(0, 'network', 'Network error');
    }
    onProgress(data.length / 2);
    onProgress(data.length);
    this.bytes.set(data, offset);
    this.received += data.length;
    return this.received;
  }

  async head() {
    this.heads++;
    return this.received;
  }

  async complete() {
    if (this.received !== this.size) throw new ApiError(409, 'upload_incomplete', 'incomplete');
    this.status_ = 'processing';
    return this.st();
  }

  async status() {
    this.polls++;
    if (this.polls >= this.processingPolls) this.status_ = this.finalStatus;
    return this.st();
  }

  async abort() {
    this.status_ = 'aborted';
  }
}

function fileOf(size: number): Blob {
  const a = new Uint8Array(size);
  for (let i = 0; i < size; i++) a[i] = (i * 31 + 7) & 0xff;
  return new Blob([a]);
}

const noSleep = async () => {};

describe('Upload', () => {
  it('uploads in chunks, completes and polls until committed', async () => {
    const srv = new FakeServer();
    const file = fileOf(2500);
    const up = new Upload(file, 'p', undefined, { transport: srv, chunkSize: 1000, sleep: noSleep });
    const st = await up.run();
    expect(st.status).toBe('committed');
    expect(srv.patches).toEqual([
      { offset: 0, len: 1000 },
      { offset: 1000, len: 1000 },
      { offset: 2000, len: 500 },
    ]);
    expect(srv.bytes).toEqual(new Uint8Array(await file.arrayBuffer()));
    expect(up.view).toMatchObject({ phase: 'done', sent: 2500, nodeId: 'n1', sessionId: 'u1' });
    expect(srv.polls).toBe(2);
  });

  it('resumes at the durable offset (HEAD) after a network error mid-chunk', async () => {
    const srv = new FakeServer();
    srv.failPatch = (n) => (n === 1 ? 300 : null); // second PATCH: 300 bytes durable, then connection lost
    const file = fileOf(2500);
    const sleeps: number[] = [];
    const up = new Upload(file, 'p', undefined, {
      transport: srv,
      chunkSize: 1000,
      sleep: async (ms) => {
        sleeps.push(ms);
      },
      random: () => 0.5,
    });
    await up.run();
    expect(srv.heads).toBe(1);
    expect(srv.patches.map((p) => p.offset)).toEqual([0, 1000, 1300, 2300]);
    expect(srv.bytes).toEqual(new Uint8Array(await file.arrayBuffer()));
    expect(sleeps[0]).toBe(500);
  });

  it('follows the offset hint of 409 offset_mismatch without HEAD', async () => {
    const srv = new FakeServer();
    const file = fileOf(1500);
    const up = new Upload(file, 'p', undefined, { transport: srv, chunkSize: 1000, sleep: noSleep });
    await srv.create({ size: 1500 });
    srv.received = 1000; // e.g. an earlier attempt landed but its response was lost
    srv.bytes.set(new Uint8Array(await file.slice(0, 1000).arrayBuffer()), 0);
    const off = await up.send('u1', 0, 1500);
    expect(off).toBe(1500);
    expect(srv.heads).toBe(0);
    expect(srv.patches.map((p) => p.offset)).toEqual([0, 1000]);
  });

  it('gives up after repeated failures without progress', async () => {
    const srv = new FakeServer();
    srv.failPatch = () => 0;
    const up = new Upload(fileOf(10), 'p', undefined, { transport: srv, chunkSize: 4, sleep: noSleep });
    await expect(up.run()).rejects.toMatchObject({ code: 'network' });
    expect(up.view.phase).toBe('error');
    expect(srv.patches.length).toBe(8);
  });

  it('reports a failed commit', async () => {
    const srv = new FakeServer();
    srv.finalStatus = 'failed';
    const up = new Upload(fileOf(10), 'p', undefined, { transport: srv, sleep: noSleep });
    await expect(up.run()).rejects.toMatchObject({ code: 'quota_exceeded' });
    expect(up.view).toMatchObject({ phase: 'error', error: 'Not enough storage left' });
  });

  it('retries transient create failures but not permanent ones', async () => {
    const srv = new FakeServer();
    let calls = 0;
    const orig = srv.create.bind(srv);
    srv.create = async (r) => {
      calls++;
      if (calls < 3) throw new ApiError(503, 'unavailable', 'later');
      return orig(r);
    };
    await new Upload(fileOf(10), 'p', undefined, { transport: srv, sleep: noSleep }).run();
    expect(calls).toBe(3);

    const srv2 = new FakeServer();
    let calls2 = 0;
    srv2.create = async () => {
      calls2++;
      throw new ApiError(507, 'quota_exceeded', 'quota');
    };
    const up2 = new Upload(fileOf(10), 'p', undefined, { transport: srv2, sleep: noSleep });
    await expect(up2.run()).rejects.toMatchObject({ code: 'quota_exceeded' });
    expect(calls2).toBe(1);
    expect(up2.view.error).toBe('Not enough storage left');
  });

  it('progress never exceeds the chunk being sent', async () => {
    const srv = new FakeServer();
    const seen: number[] = [];
    const view = { name: 'f', size: 2000, sent: 0, phase: 'queued' as const, error: null, sessionId: null, nodeId: null };
    const proxy = new Proxy(view, {
      set(t, k, v) {
        if (k === 'sent') seen.push(v as number);
        (t as Record<string, unknown>)[k as string] = v;
        return true;
      },
    });
    await new Upload(fileOf(2000), 'p', proxy, { transport: srv, chunkSize: 1000, sleep: noSleep }).run();
    expect(seen.every((s, i) => i === 0 || s >= seen[i - 1]!)).toBe(true);
    expect(Math.max(...seen)).toBe(2000);
  });
});
