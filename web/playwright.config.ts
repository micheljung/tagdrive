import { defineConfig, devices } from '@playwright/test';
import { existsSync, readdirSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

// E2E against the real binary: e2e/global-setup.ts starts `tagdrive-mock-idp` and `tagdrive` (temp data dir) on
// fixed local ports. Binaries come from TAGDRIVE_BIN / MOCK_IDP_BIN (default: ../target/{release,debug}).
// KEYCLOAK_URL switches keycloak.spec.ts on and points the server at Keycloak instead (nightly).
const port = Number(process.env['TAGDRIVE_E2E_PORT'] ?? 18480);
export const baseURL = process.env['TAGDRIVE_E2E_URL'] ?? `http://127.0.0.1:${port}`;

/** Chromium to use: PW_CHROMIUM, else Playwright's own download, else any cached build (sandboxed dev boxes). */
function chromium(): string | undefined {
  if (process.env['PW_CHROMIUM']) return process.env['PW_CHROMIUM'];
  const cache = process.env['PLAYWRIGHT_BROWSERS_PATH'] ?? join(homedir(), '.cache', 'ms-playwright');
  if (!existsSync(cache) || process.env['CI']) return undefined;
  const dirs = readdirSync(cache).filter((d) => d.startsWith('chromium-')).sort().reverse();
  for (const d of dirs) {
    const p = join(cache, d, 'chrome-linux64', 'chrome');
    if (existsSync(p)) return p;
  }
  return undefined;
}

export default defineConfig({
  testDir: './e2e',
  fullyParallel: false,
  workers: 1,
  retries: process.env['CI'] ? 1 : 0,
  timeout: 60_000,
  expect: { timeout: 10_000 },
  reporter: process.env['CI'] ? [['list'], ['html', { open: 'never' }]] : 'list',
  globalSetup: './e2e/global-setup.ts',
  use: {
    baseURL,
    trace: 'off',
    acceptDownloads: true,
    launchOptions: { executablePath: chromium() },
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'], deviceScaleFactor: 1 } }],
});
