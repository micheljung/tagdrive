import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError, buildUrl, clientId, loginUrl, nav, request } from './api';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function stubFetch(res: Response) {
  const f = vi.fn(async (..._args: unknown[]) => res);
  vi.stubGlobal('fetch', f);
  return f;
}

describe('request', () => {
  it('sends CSRF header, client id and JSON body', async () => {
    const f = stubFetch(new Response(JSON.stringify({ id: 'x' }), { status: 201 }));
    const out = await request<{ id: string }>('POST', '/folders', { json: { name: 'a' } });
    expect(out).toEqual({ id: 'x' });
    const [url, init] = f.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/v1/folders');
    const h = init.headers as Record<string, string>;
    expect(h['X-TagDrive-Request']).toBe('1');
    expect(h['X-TagDrive-Client-Id']).toBe(clientId());
    expect(h['Content-Type']).toBe('application/json');
    expect(init.credentials).toBe('same-origin');
    expect(init.body).toBe('{"name":"a"}');
  });

  it('maps error bodies to ApiError', async () => {
    stubFetch(
      new Response(JSON.stringify({ error: 'name_conflict', message: 'taken', details: { existing_id: 'n' } }), {
        status: 409,
      }),
    );
    const e = await request('POST', '/folders').catch((e: unknown) => e);
    expect(e).toBeInstanceOf(ApiError);
    expect(e).toMatchObject({ status: 409, code: 'name_conflict', message: 'taken', details: { existing_id: 'n' } });
  });

  it('handles non-JSON errors and 204', async () => {
    stubFetch(new Response('oops', { status: 502, statusText: 'Bad Gateway' }));
    await expect(request('GET', '/me')).rejects.toMatchObject({ status: 502, code: 'http_502' });
    stubFetch(new Response(null, { status: 204 }));
    await expect(request('DELETE', '/labels/x')).resolves.toBeUndefined();
  });

  it('redirects to login on 401 with return_to', async () => {
    stubFetch(new Response('{}', { status: 401 }));
    vi.stubGlobal('window', { location: { pathname: '/labels', search: '?ids=a,b' } });
    const redirect = vi.spyOn(nav, 'redirect').mockImplementation(() => {});
    await expect(request('GET', '/me')).rejects.toMatchObject({ status: 401 });
    expect(redirect).toHaveBeenCalledWith('/auth/login?return_to=%2Flabels%3Fids%3Da%2Cb');
  });

  it('reports network failures as status 0', async () => {
    vi.stubGlobal('fetch', async () => {
      throw new TypeError('Failed to fetch');
    });
    await expect(request('GET', '/me')).rejects.toMatchObject({ status: 0, code: 'network' });
  });
});

describe('helpers', () => {
  it('builds query strings, skipping empty values', () => {
    expect(buildUrl('/trash', { cursor: null, limit: 5, x: '' })).toBe('/api/v1/trash?limit=5');
    expect(buildUrl('/labels/view', { labels: 'a,b', mode: 'all' })).toBe('/api/v1/labels/view?labels=a%2Cb&mode=all');
  });

  it('only returns relative return_to', () => {
    expect(loginUrl({ pathname: '/', search: '' })).toBe('/auth/login?return_to=%2F');
    expect(loginUrl({ pathname: '//evil', search: '' })).toBe('/auth/login?return_to=%2F');
  });

  it('client id is stable', () => {
    expect(clientId()).toMatch(/^web-[0-9a-f-]{36}$/);
    expect(clientId()).toBe(clientId());
  });
});
