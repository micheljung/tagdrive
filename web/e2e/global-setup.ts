import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

// Starts the mock IdP (personas: admin in tagdrive-admins, user) and the TagDrive server on a fresh data dir.
// With TAGDRIVE_E2E_URL set, an externally started server is used instead (e.g. the nightly Keycloak job).

const repo = resolve(import.meta.dirname, '..', '..');

function bin(envName: string, name: string): string {
  const fromEnv = process.env[envName];
  if (fromEnv) return fromEnv;
  const target = process.env['CARGO_TARGET_DIR'] ?? join(repo, 'target');
  for (const profile of ['release', 'debug']) {
    const p = join(target, profile, name);
    if (existsSync(p)) return p;
  }
  throw new Error(`${name} not found; build it (cargo build -p …) or set ${envName}`);
}

async function waitFor(url: string, proc: ChildProcess, what: string): Promise<void> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) throw new Error(`${what} exited with ${proc.exitCode}`);
    try {
      const r = await fetch(url);
      if (r.ok) return;
    } catch {
      // not up yet
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`${what} did not become ready at ${url}`);
}

export const USERS = [
  { sub: 'admin', email: 'admin@example.test', name: 'Ada Admin', groups: ['tagdrive-admins'] },
  { sub: 'user', email: 'user@example.test', name: 'Uma User', groups: ['staff'] },
];

export default async function globalSetup(): Promise<() => Promise<void>> {
  if (process.env['TAGDRIVE_E2E_URL']) return async () => {};
  const port = Number(process.env['TAGDRIVE_E2E_PORT'] ?? 18480);
  const idpPort = port + 1;
  const base = `http://127.0.0.1:${port}`;
  const data = mkdtempSync(join(tmpdir(), 'tagdrive-e2e-'));
  const procs: ChildProcess[] = [];
  const log = process.env['E2E_SERVER_LOG'] ? 'inherit' : 'ignore';

  const keycloak = process.env['KEYCLOAK_URL'];
  let issuer = `http://127.0.0.1:${idpPort}`;
  if (keycloak) {
    // Nightly: the realm from crates/tagdrive-testkit/keycloak/realm.json instead of the mock IdP.
    issuer = `${keycloak.replace(/\/$/, '')}/realms/tagdrive`;
  } else {
    const idp = spawn(bin('MOCK_IDP_BIN', 'tagdrive-mock-idp'), [], {
      env: { ...process.env, MOCK_IDP_BIND: `127.0.0.1:${idpPort}`, MOCK_IDP_USERS: JSON.stringify(USERS) },
      stdio: ['ignore', log, log],
    });
    procs.push(idp);
    await waitFor(`${issuer}/.well-known/openid-configuration`, idp, 'mock IdP');
  }

  const server = spawn(bin('TAGDRIVE_BIN', 'tagdrive'), ['serve'], {
    env: {
      ...process.env,
      TAGDRIVE_SERVER__BIND: `127.0.0.1:${port}`,
      TAGDRIVE_SERVER__PUBLIC_URL: base,
      TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP: 'true',
      TAGDRIVE_STORAGE__DATA_DIR: data,
      TAGDRIVE_OIDC__ISSUER: issuer,
      TAGDRIVE_OIDC__CLIENT_ID: 'tagdrive',
      TAGDRIVE_OIDC__CLIENT_SECRET: 'tagdrive-secret',
      TAGDRIVE_QUOTA__DEFAULT_BYTES: String(1_000_000_000),
    },
    stdio: ['ignore', log, log],
  });
  procs.push(server);
  try {
    await waitFor(`${base}/readyz`, server, 'tagdrive');
  } catch (e) {
    for (const p of procs) p.kill('SIGKILL');
    throw e;
  }

  return async () => {
    for (const p of procs) p.kill('SIGTERM');
    await new Promise((r) => setTimeout(r, 300));
    for (const p of procs) if (p.exitCode === null) p.kill('SIGKILL');
    rmSync(data, { recursive: true, force: true });
  };
}
