import { expect, test } from '@playwright/test';
import { bytesOf, dropFiles, login, row, rowAction, sha256 } from './helpers';

// AC23 / AC16: the main drive flow in a real browser against the binary + mock IdP.
test('drive: folders, upload, rename, labels, move, download, trash, usage', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => {
    if (m.type() === 'error' && !/status of 40[49]/.test(m.text())) errors.push(m.text());
  });

  await login(page, 'user');
  await expect(page.getByRole('heading', { name: 'My Drive' })).toBeVisible();
  const usage = page.locator('.top [data-testid="usage-text"]');
  await expect(usage).toContainText(/^0 B of [\d.]+ [MGT]B used$/);
  const quotaText = (await usage.textContent())!.replace(/^0 B of /, '').replace(/ used$/, '');

  // Create a folder and open it.
  await page.getByRole('button', { name: 'New folder' }).click();
  await page.getByLabel('Folder name').fill('Projects');
  await page.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(row(page, 'Projects')).toBeVisible();
  await row(page, 'Projects').getByRole('link', { name: 'Projects' }).click();
  await expect(page.getByRole('heading', { name: 'Projects' })).toBeVisible();
  await expect(page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: 'My Drive' })).toBeVisible();

  // Drag & drop upload (3 MB, crosses no chunk boundary) with progress to 100 %, plus a file-picker upload.
  const report = bytesOf(3_000_000, 7);
  await dropFiles(page, '[data-testid="dropzone"]', [{ name: 'report.bin', data: report }]);
  const item = page.locator('[data-testid="upload-item"][data-name="report.bin"]');
  await expect(item).toBeVisible();
  await expect(item).toHaveAttribute('data-phase', 'done', { timeout: 30_000 });
  await expect(item.getByTestId('upload-pct')).toHaveText('100%');
  await expect(item).toContainText('Uploaded');

  const notes = Buffer.from('meeting notes\n'.repeat(100));
  await page.getByTestId('file-input').setInputFiles({ name: 'notes.txt', mimeType: 'text/plain', buffer: notes });
  await expect(page.locator('[data-testid="upload-item"][data-name="notes.txt"]')).toHaveAttribute('data-phase', 'done');
  await expect(row(page, 'report.bin')).toBeVisible();
  await expect(row(page, 'notes.txt')).toBeVisible();
  await expect(row(page, 'report.bin')).toContainText('3.00 MB');

  // Usage bar reflects the upload (AC16).
  await expect(usage).toContainText(`3.00 MB of ${quotaText} used`);

  // Rename.
  await rowAction(page, 'report.bin', 'Rename');
  await page.getByLabel('New name').fill('report-final.bin');
  await page.getByRole('button', { name: 'Rename', exact: true }).click();
  await expect(row(page, 'report-final.bin')).toBeVisible();
  await expect(row(page, 'report.bin')).toHaveCount(0);

  // Create + assign labels from the row label menu.
  await row(page, 'report-final.bin').getByRole('button', { name: 'Labels for report-final.bin' }).click();
  await page.getByLabel('Find or create label').fill('Important');
  await page.keyboard.press('Enter');
  await expect(row(page, 'report-final.bin').locator('td.c-labels .chip', { hasText: 'Important' }).first()).toBeVisible();
  await page.keyboard.press('Escape');
  await row(page, 'notes.txt').getByRole('button', { name: 'Labels for notes.txt' }).click();
  await page.getByLabel('Find or create label').fill('Q4');
  await page.keyboard.press('Enter');
  await expect(row(page, 'notes.txt').locator('td.c-labels .chip', { hasText: 'Q4' }).first()).toBeVisible();
  await page.getByRole('menuitemcheckbox', { name: 'Important' }).click();
  await expect(row(page, 'notes.txt').locator('td.c-labels .chip', { hasText: 'Important' }).first()).toBeVisible();
  await page.keyboard.press('Escape');

  // Label view: one label, then two with all/any.
  await page.locator('[data-testid="sidebar-label"][data-name="Important"]').click();
  await expect(page.getByRole('heading', { name: 'Labels' })).toBeVisible();
  await expect(row(page, 'report-final.bin')).toBeVisible();
  await expect(row(page, 'notes.txt')).toBeVisible();
  await page.getByRole('button', { name: 'Q4', exact: true }).click();
  await expect(row(page, 'report-final.bin')).toHaveCount(0);
  await expect(row(page, 'notes.txt')).toBeVisible();
  await page.getByRole('button', { name: 'Match any' }).click();
  await expect(row(page, 'report-final.bin')).toBeVisible();
  await expect(page).toHaveURL(/mode=any/);

  // Unassign from the label view: "Q4" off notes.txt; in "all" mode for Q4 alone nothing remains.
  await page.getByRole('button', { name: 'Important', exact: true }).click(); // deselect → only Q4
  await expect(row(page, 'report-final.bin')).toHaveCount(0);
  await row(page, 'notes.txt').getByRole('button', { name: 'Labels for notes.txt' }).click();
  await page.getByRole('menuitemcheckbox', { name: 'Q4' }).click();
  await page.keyboard.press('Escape');
  await expect(row(page, 'notes.txt').locator('td.c-labels .chip', { hasText: 'Q4' })).toHaveCount(0);

  // Download from the drive: clicking a file opens the preview (none for .bin), its Download is byte-identical.
  await page.getByTestId('nav-drive').click();
  await row(page, 'Projects').getByRole('link', { name: 'Projects' }).click();
  await row(page, 'report-final.bin').getByRole('link', { name: 'report-final.bin' }).click();
  const preview = page.getByRole('dialog', { name: 'report-final.bin' });
  await expect(preview.getByTestId('no-preview')).toBeVisible();
  const [dl] = await Promise.all([page.waitForEvent('download'), preview.getByTestId('preview-download').click()]);
  await page.keyboard.press('Escape');
  await expect(preview).toBeHidden();
  expect(dl.suggestedFilename()).toBe('report-final.bin');
  const path = await dl.path();
  const { readFileSync } = await import('node:fs');
  expect(sha256(readFileSync(path))).toBe(sha256(report));

  // Move notes.txt to My Drive via the folder picker.
  await rowAction(page, 'notes.txt', 'Move to…');
  const dialog = page.getByRole('dialog', { name: 'Move “notes.txt”' });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Projects' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Move here' }).click();
  await expect(row(page, 'notes.txt')).toHaveCount(0);
  await page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: 'My Drive' }).click();
  await expect(row(page, 'notes.txt')).toBeVisible();

  // Trash + restore (back into Projects with its labels), then trash and empty.
  await row(page, 'Projects').getByRole('link', { name: 'Projects' }).click();
  await rowAction(page, 'report-final.bin', 'Move to trash');
  await expect(row(page, 'report-final.bin')).toHaveCount(0);
  await page.getByTestId('nav-trash').click();
  const trashRow = page.locator('[data-testid="trash-row"][data-name="report-final.bin"]');
  await expect(trashRow).toBeVisible();
  await trashRow.getByRole('button', { name: 'Restore report-final.bin' }).click();
  await expect(trashRow).toHaveCount(0);
  await page.getByTestId('nav-drive').click();
  await row(page, 'Projects').getByRole('link', { name: 'Projects' }).click();
  await expect(row(page, 'report-final.bin').locator('td.c-labels .chip', { hasText: 'Important' }).first()).toBeVisible();

  await rowAction(page, 'report-final.bin', 'Move to trash');
  await expect(row(page, 'report-final.bin')).toHaveCount(0);
  // Trashed files still count (AC16).
  await expect(usage).toContainText(`3.00 MB of ${quotaText} used`);
  await page.getByTestId('nav-trash').click();
  await expect(trashRow).toBeVisible();
  await page.getByRole('button', { name: 'Empty trash' }).click();
  await page.getByRole('dialog', { name: 'Empty trash?' }).getByRole('button', { name: 'Empty trash' }).click();
  await expect(page.getByText('Trash is empty')).toBeVisible();
  await expect(usage).toContainText(`1.40 KB of ${quotaText} used`);

  expect(errors).toEqual([]);
});

test('deep links load the SPA and unauthenticated visits go through login', async ({ page }) => {
  test.skip(!!process.env['KEYCLOAK_URL'], 'mock IdP only');
  await page.goto('/trash');
  // Not logged in → /api/v1/me 401 → redirect to the IdP and back to /trash.
  await expect(page).toHaveURL(/\/trash$/);
  await expect(page.getByRole('heading', { name: 'Trash' })).toBeVisible();
});

test('upload resumes at the durable offset after a network error', async ({ page }) => {
  await login(page, 'user');
  const data = bytesOf(9 * 1024 * 1024 + 123, 11); // two PATCH chunks
  let patches = 0;
  let heads = 0;
  await page.route('**/api/v1/uploads/*', async (route) => {
    const m = route.request().method();
    if (m === 'HEAD') heads++;
    if (m === 'PATCH' && ++patches === 2) {
      await route.abort('connectionreset'); // second chunk: connection drops
      return;
    }
    await route.continue();
  });
  await page.getByTestId('file-input').setInputFiles({ name: 'big.bin', mimeType: 'application/octet-stream', buffer: data });
  const item = page.locator('[data-testid="upload-item"][data-name="big.bin"]');
  await expect(item).toHaveAttribute('data-phase', 'done', { timeout: 30_000 });
  expect(heads).toBe(1);
  expect(patches).toBe(3);
  await expect(row(page, 'big.bin')).toBeVisible();
  await row(page, 'big.bin').getByRole('link', { name: 'big.bin' }).click();
  const preview = page.getByRole('dialog', { name: 'big.bin' });
  const [dl] = await Promise.all([page.waitForEvent('download'), preview.getByTestId('preview-download').click()]);
  await page.keyboard.press('Escape');
  const { readFileSync } = await import('node:fs');
  expect(sha256(readFileSync(await dl.path()))).toBe(sha256(data));
  // Clean up so the drive test's usage expectations hold regardless of order.
  await rowAction(page, 'big.bin', 'Move to trash');
  await page.request.delete('/api/v1/trash', { headers: { 'X-TagDrive-Request': '1', Origin: new URL(page.url()).origin } });
});

test('live refresh: changes from another client show up without reload', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => {
    if (m.type() === 'error' && !/status of 40[49]/.test(m.text())) errors.push(m.text());
  });
  await login(page, 'user');
  await expect(page.getByRole('heading', { name: 'My Drive' })).toBeVisible();
  const headers = { 'X-TagDrive-Request': '1', 'X-TagDrive-Client-Id': 'e2e-other', Origin: new URL(page.url()).origin };
  const root = await (await page.request.get('/api/v1/nodes/root', { headers })).json();
  const name = `live-${Math.random().toString(36).slice(2, 10)}`;
  const res = await page.request.post('/api/v1/folders', { headers, data: { parent_id: root.id, name } });
  expect(res.status()).toBe(201);
  const folder = await res.json();
  await expect(row(page, name)).toBeVisible({ timeout: 10_000 });

  expect((await page.request.delete(`/api/v1/nodes/${folder.id}`, { headers })).ok()).toBe(true);
  await expect(row(page, name)).toHaveCount(0, { timeout: 10_000 });
  expect((await page.request.delete(`/api/v1/trash/${folder.id}`, { headers })).ok()).toBe(true);

  // The open folder is trashed elsewhere: the view says so instead of showing a stale listing.
  const inner = await (await page.request.post('/api/v1/folders', { headers, data: { parent_id: root.id, name: `${name}-open` } })).json();
  await row(page, inner.name).getByRole('link', { name: inner.name }).click();
  await expect(page.getByRole('heading', { name: inner.name })).toBeVisible();
  expect((await page.request.delete(`/api/v1/nodes/${inner.id}`, { headers })).ok()).toBe(true);
  await expect(page.getByTestId('folder-trashed')).toBeVisible({ timeout: 10_000 });
  expect((await page.request.delete(`/api/v1/trash/${inner.id}`, { headers })).ok()).toBe(true);
  expect(errors).toEqual([]);
});
