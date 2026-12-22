import { expect, test } from '@playwright/test';

// Nightly only (`KEYCLOAK_URL=http://127.0.0.1:8080 npx playwright test keycloak.spec.ts`): global-setup then points
// the server at the `tagdrive` realm (crates/tagdrive-testkit/keycloak/realm.json) and this spec logs in through the
// real Keycloak form as alice (group tagdrive-admins).
const KEYCLOAK_URL = process.env['KEYCLOAK_URL'];
test.skip(!KEYCLOAK_URL, 'KEYCLOAK_URL not set');

test('keycloak: login through the Keycloak form lands in the drive', async ({ page }) => {
  await page.goto('/');
  await expect(page).toHaveURL(new RegExp(`^${KEYCLOAK_URL!.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`));
  // Keycloak's login theme (keycloak.v2) has stable ids; its <label> text is padded with whitespace, so anchored
  // label regexes (`/^password$/`) match nothing.
  await page.locator('#username').fill(process.env['KEYCLOAK_USER'] ?? 'alice');
  await page.locator('#password').fill(process.env['KEYCLOAK_PASSWORD'] ?? 'alice-password');
  await page.locator('#kc-login').click();
  await expect(page.getByRole('button', { name: 'User menu' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'My Drive' })).toBeVisible();
  // Realm user is in group tagdrive-admins → admin entry is shown.
  await expect(page.getByTestId('nav-admin')).toBeVisible();
});
