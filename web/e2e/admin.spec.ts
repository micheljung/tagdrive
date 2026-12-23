import { expect, test } from '@playwright/test';
import { login } from './helpers';

// AC24 (+ AC14 UI part): admins manage quotas; non-admins have no Admin entry and get "forbidden".
test('admin edits a user quota; non-admin cannot see the admin page', async ({ browser }) => {
  const userCtx = await browser.newContext();
  const user = await userCtx.newPage();
  await login(user, 'user');
  await expect(user.getByTestId('nav-drive')).toBeVisible();
  await expect(user.getByTestId('nav-admin')).toHaveCount(0);
  await user.goto('/admin');
  await expect(user.getByTestId('forbidden')).toContainText('Forbidden');
  const status = await user.request.get('/api/v1/admin/users');
  expect(status.status()).toBe(403);

  const adminCtx = await browser.newContext();
  const admin = await adminCtx.newPage();
  await login(admin, 'admin');
  await admin.getByTestId('nav-admin').click();
  await expect(admin.getByRole('heading', { name: 'Overview' })).toBeVisible();
  await expect(admin.getByTestId('stat-users')).toContainText('2');
  await admin.getByRole('link', { name: 'Storage', exact: true }).click();
  await expect(admin.getByTestId('storage-user')).toHaveCount(2);

  // No section scrolls sideways on a phone, and the account actions stay reachable.
  await admin.setViewportSize({ width: 360, height: 780 });
  for (const path of ['/admin', '/admin/storage', '/admin/users']) {
    await admin.goto(path);
    await expect(admin.locator('.page-head h1')).toBeVisible();
    await expect(admin.getByText('Loading…')).toHaveCount(0);
    expect(await admin.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
  }
  await expect(admin.getByRole('button', { name: 'Disable' })).toBeVisible();
  await admin.setViewportSize({ width: 1280, height: 720 });
  await expect(admin.getByRole('heading', { name: 'Users' })).toBeVisible();
  const userRow = admin.locator('[data-testid="user-row"][data-email="user@example.test"]');
  await expect(userRow).toBeVisible();
  await expect(admin.locator('[data-testid="user-row"][data-email="admin@example.test"]')).toContainText('Admin');

  await userRow.getByRole('button', { name: /Edit quota/ }).click();
  await admin.getByRole('textbox', { name: 'Quota' }).fill('5 GB');
  await expect(admin.getByText('= 5,000,000,000 bytes')).toBeVisible();
  await admin.getByRole('button', { name: 'Save quota' }).click();
  await expect(userRow.getByTestId('user-usage')).toContainText('of 5.00 GB');

  // Persisted server-side and visible to the user.
  await admin.reload();
  await expect(userRow.getByTestId('user-usage')).toContainText('of 5.00 GB');
  await user.goto('/');
  await expect(user.locator('.top [data-testid="usage-text"]')).toContainText('of 5.00 GB used');

  // Restore the default so other specs see the configured quota.
  await userRow.getByRole('button', { name: /Edit quota/ }).click();
  await admin.getByRole('textbox', { name: 'Quota' }).fill('1 GB');
  await admin.getByRole('button', { name: 'Save quota' }).click();
  await expect(userRow.getByTestId('user-usage')).toContainText('of 1.00 GB');

  await userCtx.close();
  await adminCtx.close();
});
