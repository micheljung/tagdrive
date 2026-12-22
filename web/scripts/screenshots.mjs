// Dev helper: seeds a drive and captures UI screenshots into .omc/artifacts (not part of CI).
import { chromium } from '@playwright/test';
import globalSetup from '../e2e/global-setup.ts';

const out = new URL('../../.omc/artifacts/', import.meta.url).pathname;
const base = 'http://127.0.0.1:18480';
const exe = process.env.PW_CHROMIUM;
const teardown = await globalSetup();
const browser = await chromium.launch({ executablePath: exe });
try {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 780 }, deviceScaleFactor: 1, colorScheme: 'light' });
  const page = await ctx.newPage();
  await page.goto(`${base}/auth/login?login_hint=user&return_to=/`);
  await page.getByRole('button', { name: 'User menu' }).waitFor();
  const seeded = await page.evaluate(async () => {
    const H = { 'X-TagDrive-Request': '1', 'Content-Type': 'application/json' };
    const j = async (m, p, b) => {
      const r = await fetch(`/api/v1${p}`, { method: m, headers: H, body: b ? JSON.stringify(b) : undefined });
      return r.status === 204 ? null : r.json();
    };
    const root = await j('GET', '/nodes/root');
    const f = {};
    for (const n of ['Design', 'Finance', 'Photos 2026', 'Taxes']) f[n] = await j('POST', '/folders', { parent_id: root.id, name: n });
    const L = {};
    for (const [n, c] of [['Important', '#e5484d'], ['Invoices', '#0090ff'], ['Travel', '#46a758'], ['Q4 review', '#8e4ec6']])
      L[n] = await j('POST', '/labels', { name: n, color: c });
    await j('POST', `/nodes/${f['Finance'].id}/labels/${L['Invoices'].id}`);
    await j('POST', `/nodes/${f['Photos 2026'].id}/labels/${L['Travel'].id}`);
    await j('POST', `/nodes/${f['Taxes'].id}/labels/${L['Important'].id}`);
    return { root: root.id, labels: L };
  });
  const mk = (n, kb) => ({ name: n, mimeType: 'application/octet-stream', buffer: Buffer.alloc(kb * 1000, 7) });
  await page.reload();
  await page.getByTestId('file-input').setInputFiles([mk('Quarterly report.pdf', 2400), mk('budget-2027.xlsx', 180), mk('team-offsite.key', 5200), mk('notes.md', 4)]);
  await page.locator('[data-testid="upload-item"][data-phase="done"]').nth(3).waitFor({ timeout: 30000 });
  await page.evaluate(async (L) => {
    const H = { 'X-TagDrive-Request': '1' };
    const root = await (await fetch('/api/v1/nodes/root')).json();
    const kids = (await (await fetch(`/api/v1/nodes/${root.id}/children`)).json()).items;
    const by = Object.fromEntries(kids.map((k) => [k.name, k.id]));
    const as = (n, l) => fetch(`/api/v1/nodes/${by[n]}/labels/${L[l].id}`, { method: 'POST', headers: H });
    await as('Quarterly report.pdf', 'Important');
    await as('Quarterly report.pdf', 'Q4 review');
    await as('budget-2027.xlsx', 'Invoices');
    await as('team-offsite.key', 'Travel');
  }, seeded.labels);
  await page.reload();
  await page.locator('[data-testid="node-row"]').nth(7).waitFor();
  await page.waitForTimeout(300);
  await page.screenshot({ path: `${out}ui-drive-light.png` });

  const dark = await browser.newContext({ viewport: { width: 1280, height: 780 }, deviceScaleFactor: 1, colorScheme: 'dark', storageState: await ctx.storageState() });
  const dp = await dark.newPage();
  await dp.goto(`${base}/labels?ids=${seeded.labels['Important'].id},${seeded.labels['Invoices'].id}&mode=any`);
  await dp.locator('[data-testid="node-row"]').nth(2).waitFor();
  await dp.locator('[data-testid="node-row"]').first().getByRole('button', { name: /^Labels for/ }).click();
  await dp.waitForTimeout(300);
  await dp.screenshot({ path: `${out}ui-labels-dark.png` });

  const phone = await browser.newContext({ viewport: { width: 390, height: 780 }, deviceScaleFactor: 1, colorScheme: 'light', isMobile: true, hasTouch: true, storageState: await ctx.storageState() });
  const pp = await phone.newPage();
  await pp.goto(`${base}/`);
  await pp.locator('[data-testid="node-row"]').nth(7).waitFor();
  await pp.waitForTimeout(300);
  await pp.screenshot({ path: `${out}ui-drive-phone.png` });
  await pp.getByRole('button', { name: 'Menu', exact: true }).click();
  await pp.waitForTimeout(350);
  await pp.screenshot({ path: `${out}ui-nav-phone.png` });

  // Admin view
  const adm = await browser.newContext({ viewport: { width: 1280, height: 600 }, deviceScaleFactor: 1, colorScheme: 'light' });
  const ap = await adm.newPage();
  await ap.goto(`${base}/auth/login?login_hint=admin&return_to=/admin`);
  await ap.locator('[data-testid="user-row"]').nth(1).waitFor();
  await ap.waitForTimeout(300);
  await ap.screenshot({ path: `${out}ui-admin-light.png` });
} finally {
  await browser.close();
  await teardown();
}
