import { expect, test, type Page } from '@playwright/test';
import { createHash } from 'node:crypto';

/** Logs in through the IdP redirect chain (`login_hint` selects the mock IdP persona). */
export async function login(page: Page, sub: 'admin' | 'user', returnTo = '/'): Promise<void> {
  test.skip(!!process.env['KEYCLOAK_URL'], 'mock-IdP personas are not available against Keycloak');
  await page.goto(`/auth/login?login_hint=${sub}&return_to=${encodeURIComponent(returnTo)}`);
  await expect(page.getByRole('button', { name: 'User menu' })).toBeVisible();
}

/** Deterministic pseudo-random bytes. */
export function bytesOf(size: number, seed = 1): Buffer {
  const b = Buffer.alloc(size);
  let x = seed >>> 0 || 1;
  for (let i = 0; i < size; i++) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    b[i] = x & 0xff;
  }
  return b;
}

export const sha256 = (b: Buffer) => createHash('sha256').update(b).digest('hex');

/** Simulates dropping files from the OS onto `selector` (a real DataTransfer with File objects). */
export async function dropFiles(page: Page, selector: string, files: { name: string; data: Buffer; type?: string }[]) {
  const payload = files.map((f) => ({ name: f.name, type: f.type ?? 'application/octet-stream', b64: f.data.toString('base64') }));
  const dt = await page.evaluateHandle((items) => {
    const dt = new DataTransfer();
    for (const it of items) {
      const bin = atob(it.b64);
      const arr = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
      dt.items.add(new File([arr], it.name, { type: it.type }));
    }
    return dt;
  }, payload);
  await page.dispatchEvent(selector, 'dragenter', { dataTransfer: dt });
  await page.dispatchEvent(selector, 'dragover', { dataTransfer: dt });
  await page.dispatchEvent(selector, 'drop', { dataTransfer: dt });
}

export const row = (page: Page, name: string) => page.locator(`[data-testid="node-row"][data-name="${name}"]`);

export async function rowAction(page: Page, name: string, action: string | RegExp) {
  await row(page, name).getByRole('button', { name: `Actions for ${name}` }).click();
  await page.getByRole('menuitem', { name: action }).click();
}
