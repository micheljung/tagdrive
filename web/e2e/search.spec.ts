import { expect, test, type Page } from '@playwright/test';
import { login, row } from './helpers';

// Search, filters, recent, preview, selection + bulk actions, grid, drag to move, context menu and shortcuts.
// Every test works in its own uniquely named folder and purges it afterwards (drive.spec checks exact usage).

const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGPgzQsHIgYIBQAV3gNJdTC5SgAAAABJRU5ErkJggg==',
  'base64',
);

type Node = { id: string; name: string; parent_id: string | null; kind: string };

function api(page: Page) {
  const headers = () => ({ 'X-TagDrive-Request': '1', Origin: new URL(page.url()).origin });
  return {
    async root(): Promise<Node> {
      return (await page.request.get('/api/v1/nodes/root', { headers: headers() })).json();
    },
    async mkdir(parent: string, name: string): Promise<Node> {
      const res = await page.request.post('/api/v1/folders', { headers: headers(), data: { parent_id: parent, name } });
      expect(res.status()).toBe(201);
      return res.json();
    },
    async search(query: string): Promise<{ items: Node[] }> {
      return (await page.request.get(`/api/v1/search?${query}`, { headers: headers() })).json();
    },
    async label(name: string): Promise<{ id: string }> {
      const res = await page.request.post('/api/v1/labels', { headers: headers(), data: { name, color: '#8e4ec6' } });
      expect(res.ok()).toBe(true);
      return res.json();
    },
    async assign(node: string, label: string) {
      expect((await page.request.post(`/api/v1/nodes/${node}/labels/${label}`, { headers: headers() })).ok()).toBe(true);
    },
    async purge(folder: Node, label?: { id: string }) {
      await page.request.delete(`/api/v1/nodes/${folder.id}`, { headers: headers() });
      await page.request.delete(`/api/v1/trash/${folder.id}`, { headers: headers() });
      if (label) await page.request.delete(`/api/v1/labels/${label.id}`, { headers: headers() });
    },
  };
}

/** Fresh workspace folder `<prefix>-<tag>` in My Drive; returns it and the tag. */
async function workspace(page: Page, prefix: string) {
  await login(page, 'user');
  await expect(page.getByRole('heading', { name: 'My Drive' })).toBeVisible();
  const tag = Math.random().toString(36).slice(2, 8);
  const a = api(page);
  const root = await a.root();
  const ws = await a.mkdir(root.id, `${prefix}-${tag}`);
  return { a, root, ws, tag };
}

async function upload(page: Page, folder: Node, files: { name: string; data: Buffer }[]) {
  await page.goto(`/folders/${folder.id}`);
  await expect(page.getByRole('heading', { name: folder.name })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Upload', exact: true })).toBeEnabled();
  await page.getByTestId('file-input').setInputFiles(files.map((f) => ({ ...f, buffer: f.data, mimeType: 'application/octet-stream' })));
  for (const f of files) {
    await expect(page.locator(`[data-testid="upload-item"][data-name="${f.name}"]`)).toHaveAttribute('data-phase', 'done');
    await expect(row(page, f.name)).toBeVisible();
  }
  await page.getByRole('button', { name: 'Close uploads' }).click(); // the panel would cover rows
}

/** Page errors and console errors. Nothing is filtered: every expected 4xx happens after the final assertion. */
function collectErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text());
  });
  return errors;
}

test('search: header box, history, filters, locations, sorting, load more, clearing', async ({ page }) => {
  const errors = collectErrors(page);
  const { a, ws, tag } = await workspace(page, 'Search');
  const projects = await a.mkdir(ws.id, 'Projects');
  await upload(page, projects, [
    { name: `Straße-${tag}.txt`, data: Buffer.from('plan\n') },
    { name: `photo-${tag}.png`, data: PNG },
  ]);
  await expect(page.getByRole('heading', { name: 'Projects' })).toBeVisible();
  const folderUrl = page.url();

  // Typing searches after the debounce; further typing replaces the history entry.
  const box = page.getByTestId('search-input');
  await box.fill('STRASSE');
  await expect(page).toHaveURL(/\/search\?q=STRASSE$/);
  await box.fill(`STRASSE-${tag.toUpperCase()}`);
  await expect(page).toHaveURL(new RegExp(`/search\\?q=STRASSE-${tag.toUpperCase()}$`));
  await expect(row(page, `Straße-${tag}.txt`)).toBeVisible(); // case folding: ß ~ SS
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(1);
  await page.goBack();
  await expect(page).toHaveURL(folderUrl);
  await expect(box).toHaveValue('');
  await page.goForward();
  await expect(box).toHaveValue(`STRASSE-${tag.toUpperCase()}`);

  // `/` focuses the box; Enter searches immediately. Results show their location as a link.
  await page.locator('body').click({ position: { x: 5, y: 300 } });
  await page.keyboard.press('/');
  await expect(box).toBeFocused();
  await box.fill(tag);
  await box.press('Enter');
  await expect(page).toHaveURL(new RegExp(`/search\\?q=${tag}$`));
  await expect(row(page, ws.name)).toBeVisible();
  await expect(row(page, `photo-${tag}.png`)).toBeVisible();
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(3);
  const loc = row(page, `photo-${tag}.png`).getByTestId('location');
  await expect(loc).toHaveText(`My Drive / ${ws.name} / Projects`);
  await expect(row(page, ws.name).getByTestId('location')).toHaveText('My Drive');

  // Type filter.
  await page.getByTestId('filter-type').click();
  await page.getByRole('menuitemradio', { name: 'Folders' }).click();
  await expect(page).toHaveURL(/type=folder/);
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(1);
  await expect(row(page, ws.name)).toBeVisible();
  await page.getByTestId('filter-type').click();
  await page.getByRole('menuitemradio', { name: 'Images' }).click();
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(1);
  await expect(row(page, `photo-${tag}.png`)).toBeVisible();

  // Modified filter (everything is from today).
  await page.getByTestId('filter-type').click();
  await page.getByRole('menuitemradio', { name: 'Any type' }).click();
  await page.getByTestId('filter-modified').click();
  await page.getByRole('menuitemradio', { name: 'Today' }).click();
  await expect(page).toHaveURL(/modified=today/);
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(3);

  // Label filter.
  const found = await a.search(`q=photo-${tag}`);
  const label = await a.label(`L-${tag}`);
  await a.assign(found.items[0]!.id, label.id);
  await page.getByTestId('filter-labels').click();
  await page.getByRole('menuitemcheckbox', { name: `L-${tag}` }).click();
  await page.keyboard.press('Escape');
  await expect(page).toHaveURL(new RegExp(`labels=${label.id}`));
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(1);
  await expect(row(page, `photo-${tag}.png`)).toBeVisible();
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(3);
  await expect(page).toHaveURL(new RegExp(`/search\\?q=${tag}$`));

  // Sorting is done by the server (name, or newest first) and keeps its order.
  const rowNames = () => page.locator('[data-testid="node-row"]').evaluateAll((rs) => rs.map((r) => r.getAttribute('data-name')));
  await page.getByTestId('sort-modified').click();
  await expect(page).toHaveURL(/sort=modified/);
  const byModified = (await a.search(`q=${tag}&sort=modified`)).items.map((n) => n.name);
  await expect.poll(rowNames).toEqual(byModified);
  await page.getByTestId('sort-name').click();
  await expect(page).not.toHaveURL(/sort=/);
  await expect.poll(rowNames).toEqual([`photo-${tag}.png`, ws.name, `Straße-${tag}.txt`]);

  // The location link opens the folder.
  await loc.click();
  await expect(page.getByRole('heading', { name: 'Projects' })).toBeVisible();

  // Paging: 101 hits → "Load more".
  const bulk = await a.mkdir(ws.id, 'bulk');
  await Promise.all(Array.from({ length: 101 }, (_, i) => a.mkdir(bulk.id, `bulk-${tag}-${String(i).padStart(3, '0')}`)));
  await box.fill(`bulk-${tag}-`);
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(100);
  await page.getByRole('button', { name: 'Load more' }).click();
  await expect(page.locator('[data-testid="node-row"]')).toHaveCount(101);
  await expect(page.getByRole('button', { name: 'Load more' })).toHaveCount(0);

  // Nothing found.
  await box.fill(`nothing-${tag}`);
  await expect(page.getByTestId('no-results')).toBeVisible();

  // Clearing the box returns to My Drive.
  await page.getByRole('button', { name: 'Clear search' }).click();
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole('heading', { name: 'My Drive' })).toBeVisible();

  expect(errors).toEqual([]);
  await a.purge(ws, label);
});

test('recent: latest files across folders', async ({ page }) => {
  const { a, ws, tag } = await workspace(page, 'Recent');
  await upload(page, ws, [{ name: `recent-${tag}.txt`, data: Buffer.from('x') }]);
  await page.getByTestId('nav-recent').click();
  await expect(page.getByRole('heading', { name: 'Recent' })).toBeVisible();
  await expect(page.locator('[data-testid="node-row"]').first()).toHaveAttribute('data-name', `recent-${tag}.txt`);
  await expect(row(page, `recent-${tag}.txt`).getByTestId('location')).toHaveText(`My Drive / ${ws.name}`);
  await expect(row(page, ws.name)).toHaveCount(0); // files only
  await a.purge(ws);
});

test('preview: text, image, no preview, empty file, prev/next, Esc; content headers unchanged', async ({ page }) => {
  const errors = collectErrors(page);
  const { a, ws, tag } = await workspace(page, 'Preview');
  const html = '<script>window.pwned = 1</script><b>bold</b>';
  await upload(page, ws, [
    { name: `a-${tag}.html`, data: Buffer.from(html) },
    { name: `b-${tag}.log`, data: Buffer.from([0x6c, 0, 0x6f, 0x67]) }, // text name, binary content
    { name: `c-${tag}.png`, data: PNG },
    { name: `d-${tag}.bin`, data: Buffer.from([0, 1, 2, 3]) },
    { name: `e-${tag}.txt`, data: Buffer.alloc(0) },
  ]);

  await row(page, `a-${tag}.html`).getByRole('link', { name: `a-${tag}.html` }).click();
  const dlg = page.getByRole('dialog', { name: `a-${tag}.html` });
  await expect(dlg).toBeVisible();
  // Rendered as text, never as markup.
  await expect(dlg.getByTestId('preview-text')).toHaveText(html);
  await expect(dlg.locator('b')).toHaveCount(0);
  expect(await page.evaluate(() => (window as unknown as { pwned?: number }).pwned)).toBeUndefined();

  // Binary content behind a text name: no preview — and that verdict does not stick to the next file.
  await page.keyboard.press('ArrowRight');
  await expect(page.getByRole('dialog', { name: `b-${tag}.log` }).getByTestId('no-preview')).toBeVisible();
  await page.keyboard.press('ArrowRight');
  const img = page.getByRole('dialog', { name: `c-${tag}.png` }).locator('img');
  await expect(img).toBeVisible();
  await expect.poll(() => img.evaluate((i: HTMLImageElement) => i.naturalWidth)).toBe(2);
  await page.getByRole('button', { name: 'Next file' }).click();
  await expect(page.getByRole('dialog', { name: `d-${tag}.bin` }).getByTestId('no-preview')).toBeVisible();
  // An empty text file is shown as empty (a Range request on it would be 416).
  await page.keyboard.press('ArrowRight');
  await expect(page.getByRole('dialog', { name: `e-${tag}.txt` }).getByTestId('preview-empty')).toBeVisible();
  await page.getByRole('button', { name: 'Previous file' }).click();
  await page.getByRole('button', { name: 'Previous file' }).click();
  await expect(page.getByRole('dialog', { name: `c-${tag}.png` }).locator('img')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);

  // The server still serves content as a sandboxed, non-sniffed download.
  const id = (await a.search(`q=c-${tag}.png`)).items[0]!.id;
  const res = await page.request.get(`/api/v1/files/${id}/content`, { headers: { 'X-TagDrive-Request': '1' } });
  expect(res.headers()['content-security-policy']).toBe("sandbox; default-src 'none'");
  expect(res.headers()['x-content-type-options']).toBe('nosniff');
  expect(res.headers()['content-type']).toBe('application/octet-stream');

  expect(errors).toEqual([]); // before the cleanup: the open folder then 404s on its live refresh
  await a.purge(ws);
});

test('selection: click, ctrl, shift, select all, multi trash + undo, keyboard shortcuts', async ({ page }) => {
  const errors = collectErrors(page);
  const { a, ws, tag } = await workspace(page, 'Select');
  const sub = await a.mkdir(ws.id, `sub-${tag}`);
  await upload(page, ws, ['1', '2', '3', '4'].map((n) => ({ name: `f${n}-${tag}.txt`, data: Buffer.from(n) })));
  const f = (n: number) => row(page, `f${n}-${tag}.txt`);
  const selectedRows = page.locator('[data-testid="node-row"][data-selected="true"]');
  const count = page.getByTestId('selection-count');

  // Background click selects one, ctrl toggles, shift ranges.
  await f(1).locator('td.c-size').click();
  await expect(count).toHaveText('1 selected');
  await f(3).locator('td.c-size').click({ modifiers: ['ControlOrMeta'] });
  await expect(count).toHaveText('2 selected');
  await f(4).locator('td.c-size').click({ modifiers: ['Shift'] });
  await expect(selectedRows).toHaveCount(2); // range f3..f4 replaces
  await f(1).locator('td.c-size').click({ modifiers: ['Shift'] });
  await expect(selectedRows).toHaveCount(3); // f1..f3 (anchor f3)
  await page.keyboard.press('Escape');
  await expect(count).toHaveCount(0);

  // Checkboxes and select-all.
  const box2 = f(2).getByRole('checkbox', { name: `Select f2-${tag}.txt` });
  await box2.click();
  await expect(count).toHaveText('1 selected');
  await expect(box2).toBeChecked();
  await f(3).locator('td.c-size').click({ modifiers: ['Shift'] });
  await expect(f(3).getByRole('checkbox')).toBeChecked();
  await page.getByTestId('select-all').click();
  await expect(count).toHaveText('5 selected');
  await expect(page.getByTestId('select-all')).toBeChecked();
  await expect(f(4).getByRole('checkbox')).toBeChecked();
  await page.getByTestId('select-all').click();
  await expect(count).toHaveCount(0);
  await page.keyboard.press('ControlOrMeta+a');
  await expect(count).toHaveText('5 selected');
  await page.getByRole('button', { name: 'Clear selection' }).click();
  await expect(count).toHaveCount(0);

  // Delete trashes the selection; Undo restores it.
  await f(1).locator('td.c-size').click();
  await f(2).locator('td.c-size').click({ modifiers: ['Shift'] });
  await page.keyboard.press('Delete');
  await expect(f(1)).toHaveCount(0);
  await expect(f(2)).toHaveCount(0);
  await expect(count).toHaveCount(0); // pruned
  const toast = page.getByTestId('toast').filter({ hasText: '2 items moved to trash' });
  await toast.getByRole('button', { name: 'Undo' }).click();
  await expect(f(1)).toBeVisible();
  await expect(f(2)).toBeVisible();

  // Selection bar: Move to trash + Undo.
  await f(3).locator('td.c-size').click();
  await page.getByTestId('selection-bar').getByRole('button', { name: 'Move to trash' }).click();
  await expect(f(3)).toHaveCount(0);
  await page.getByTestId('toast').filter({ hasText: `“f3-${tag}.txt” moved to trash` }).getByRole('button', { name: 'Undo' }).click();
  await expect(f(3)).toBeVisible();

  // Selection bar: Label all selected.
  await f(1).locator('td.c-size').click();
  await f(2).locator('td.c-size').click({ modifiers: ['ControlOrMeta'] });
  await page.getByTestId('selection-bar').getByRole('button', { name: 'Label' }).click();
  await page.getByLabel('Find or create label').fill(`Bulk-${tag}`);
  await page.keyboard.press('Enter');
  await expect(f(1).locator('td.c-labels .chip', { hasText: `Bulk-${tag}` })).toBeVisible();
  await expect(f(2).locator('td.c-labels .chip', { hasText: `Bulk-${tag}` })).toBeVisible();
  await page.keyboard.press('Escape');

  // Selection bar: Move.
  await page.getByTestId('selection-bar').getByRole('button', { name: 'Move' }).first().click();
  const dlg = page.getByRole('dialog', { name: 'Move 2 items' });
  await dlg.getByRole('button', { name: ws.name }).click(); // the picker starts at My Drive
  await dlg.getByRole('button', { name: `sub-${tag}` }).click();
  await dlg.getByRole('button', { name: 'Move here' }).click();
  await expect(f(1)).toHaveCount(0);
  await expect(f(2)).toHaveCount(0);
  await page.getByTestId('toast').filter({ hasText: 'Moved 2 items' }).getByRole('button', { name: 'Undo' }).click();
  await expect(f(1)).toBeVisible();
  await expect(f(2)).toBeVisible();

  // F2 renames the single selection; Enter opens it.
  await f(4).locator('td.c-size').click();
  await page.keyboard.press('F2');
  await page.getByLabel('New name').fill(`f9-${tag}.txt`);
  await page.getByRole('button', { name: 'Rename', exact: true }).click();
  await expect(row(page, `f9-${tag}.txt`)).toBeVisible();
  await row(page, `f9-${tag}.txt`).locator('td.c-size').click();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('dialog', { name: `f9-${tag}.txt` }).getByTestId('preview-text')).toHaveText('4');
  // Shortcuts are inactive while a dialog is open.
  await page.keyboard.press('Delete');
  await page.keyboard.press('Escape');
  await expect(row(page, `f9-${tag}.txt`)).toBeVisible();
  await row(page, sub.name).locator('td.c-mod').click();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: sub.name })).toBeVisible();

  // ? shows the shortcut list; never while typing.
  await page.getByTestId('search-input').fill('?');
  await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Clear search' }).click();
  await page.locator('body').click({ position: { x: 5, y: 300 } });
  await page.keyboard.press('?');
  await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toBeVisible();
  await page.keyboard.press('Escape');

  expect(errors).toEqual([]); // before the cleanup: the open folder then 404s on its live refresh
  await a.purge(ws);
  const labels = (await (await page.request.get('/api/v1/labels')).json()) as { items: { id: string; name: string }[] };
  for (const l of labels.items.filter((x) => x.name === `Bulk-${tag}`)) {
    await page.request.delete(`/api/v1/labels/${l.id}`, { headers: { 'X-TagDrive-Request': '1', Origin: new URL(page.url()).origin } });
  }
});

test('grid view, thumbnails, context menu, drag to move onto folders and breadcrumbs', async ({ page }) => {
  const errors = collectErrors(page);
  const { a, ws, tag } = await workspace(page, 'Grid');
  const sub = await a.mkdir(ws.id, `sub-${tag}`);
  await upload(page, ws, [
    { name: `pic-${tag}.png`, data: PNG },
    { name: `doc-${tag}.txt`, data: Buffer.from('doc') },
    { name: `two-${tag}.txt`, data: Buffer.from('two') },
  ]);

  // Drag a row onto a folder row: moved, no upload overlay; Undo moves it back.
  const uploadsBefore = await page.getByTestId('upload-item').count();
  await row(page, `doc-${tag}.txt`).dragTo(row(page, sub.name));
  await expect(row(page, `doc-${tag}.txt`)).toHaveCount(0);
  await expect(page.locator('.overlay')).toHaveCount(0);
  expect(await page.getByTestId('upload-item').count()).toBe(uploadsBefore);
  await page.getByTestId('toast').filter({ hasText: `Moved “doc-${tag}.txt” to “${sub.name}”` }).getByRole('button', { name: 'Undo' }).click();
  await expect(row(page, `doc-${tag}.txt`)).toBeVisible();

  // Dragging a selected row drags the whole selection.
  await row(page, `doc-${tag}.txt`).locator('td.c-size').click();
  await row(page, `two-${tag}.txt`).locator('td.c-size').click({ modifiers: ['ControlOrMeta'] });
  await row(page, `two-${tag}.txt`).dragTo(row(page, sub.name));
  await expect(row(page, `doc-${tag}.txt`)).toHaveCount(0);
  await expect(row(page, `two-${tag}.txt`)).toHaveCount(0);

  // Into the subfolder, then drag one back out onto the breadcrumb.
  await row(page, sub.name).getByRole('link', { name: sub.name }).click();
  await expect(page.getByRole('heading', { name: sub.name })).toBeVisible();
  await row(page, `two-${tag}.txt`).dragTo(page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: ws.name }));
  await expect(row(page, `two-${tag}.txt`)).toHaveCount(0);
  await expect(row(page, `doc-${tag}.txt`)).toBeVisible();

  // Right-click menu has the row actions.
  await row(page, `doc-${tag}.txt`).click({ button: 'right' });
  const menu = page.getByTestId('context-menu');
  await expect(menu.getByRole('menuitem', { name: 'Rename' })).toBeVisible();
  await expect(menu.getByRole('menuitem', { name: 'Move to trash' })).toBeVisible();
  await menu.getByRole('menuitem', { name: 'Preview' }).click();
  await expect(page.getByRole('dialog', { name: `doc-${tag}.txt` }).getByTestId('preview-text')).toHaveText('doc');
  await page.keyboard.press('Escape');

  // Grid view: persisted across reloads, thumbnails for small images.
  await page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: ws.name }).click();
  await page.getByRole('button', { name: 'Grid view' }).click();
  await expect(page.getByTestId('node-grid')).toBeVisible();
  await page.reload();
  await expect(page.getByTestId('node-grid')).toBeVisible();
  const thumb = row(page, `pic-${tag}.png`).locator('.thumb img');
  await expect(thumb).toHaveAttribute('loading', 'lazy');
  await expect.poll(() => thumb.evaluate((i: HTMLImageElement) => i.naturalWidth)).toBe(2);
  await expect(row(page, `two-${tag}.txt`).locator('.thumb img')).toHaveCount(0);

  // Grid tiles: select, context menu, drag onto a folder tile.
  await row(page, `two-${tag}.txt`).click({ position: { x: 20, y: 20 } });
  await expect(row(page, `two-${tag}.txt`)).toHaveAttribute('data-selected', 'true');
  await row(page, `two-${tag}.txt`).dragTo(row(page, sub.name));
  await expect(row(page, `two-${tag}.txt`)).toHaveCount(0);
  await row(page, `pic-${tag}.png`).click({ button: 'right' });
  await expect(menu.getByRole('menuitem', { name: 'Download' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(menu).toHaveCount(0);
  await expect(page.getByTestId('selection-count')).toHaveText('1 selected'); // right-click selected it
  await page.keyboard.press('Escape');

  await page.getByRole('button', { name: 'List view' }).click();
  await expect(page.getByTestId('node-grid')).toHaveCount(0);
  expect(errors).toEqual([]); // before the cleanup: the open folder then 404s on its live refresh
  await a.purge(ws);
});
