# TagDrive architecture

How TagDrive v1 is built and which invariants it keeps. Normative client behaviour (block protocol, upload
sessions, change feed, conflicts) is in [protocol.md](protocol.md); the HTTP surface in
[openapi.json](openapi.json).

## Process and data

One binary, `tagdrive`, serves the REST API (`/api/v1`), the embedded web UI and `/healthz` / `/readyz`
(optionally `/metrics` on a separate listener). One process owns a data directory (`flock(data/LOCK)`):

```
data/
  tagdrive.db (+ -wal)    SQLite, WAL, synchronous=FULL — the source of truth for all metadata
  blocks/ab/cd/<hash>     content-addressed blocks (BLAKE3-256 of the content), 256 KiB – 4 MiB
  blocks/.tmp/            staged PUT bodies (cleared at startup)
  staging/<upload>.part   upload-session bodies (browser path)
```

SQLite runs with one writer connection (`BEGIN IMMEDIATE`, so write transactions are serialized) and a pool of
four `query_only` readers. The schema (`crates/tagdrive-db/migrations`) holds users, sessions, PATs, nodes (one
`parent_id` each, `name_key` unique per live parent), revisions with their ordered `revision_blocks`, blocks,
block leases, GC candidates, labels, upload sessions, change events and idempotency records. `schema_meta` pins the
chunker and name-key versions; the server refuses to start on a mismatch.

Startup order: data-dir lock → open DB + migrations → open block store (clear `blocks/.tmp`) → recovery (delete
orphan staging files, release leases of finished sessions, recompute `pending_bytes`) → bind listeners → background
tasks (IdP discovery with backoff, auth cleanup, re-spawned upload completions, maintenance loop). SIGTERM drains
in-flight requests for up to `server.shutdown_timeout_secs`.

## Crates

| Crate | Role |
|---|---|
| `tagdrive-core` | Runtime-free building blocks: FastCDC chunker (sync + `tokio` feature async), BLAKE3 hashes, manifests, name rules (NFC, case-fold name keys, suffixes), typed ids, clocks, wire DTOs (`api::*`) |
| `tagdrive-blockstore` | `BlockStore`: stage (stream + hash + fsync) → promote under a striped hash lock → open/delete |
| `tagdrive-db` | The only module issuing SQL (sqlx, compile-time checked); repository functions take a connection so services compose transactions; single writer connection, small reader pool |
| `tagdrive-server` | axum app: auth (OIDC + sessions + PATs, CSRF), services (drive, labels, trash, commit, ingest, uploads, downloads, quota, changes, idempotency, GC/maintenance), thin HTTP handlers, `admin fsck` |
| `tagdrive-cli` | `tagdrive-cli` client (hyper + rustls/ring): login, ls/mkdir/labels/usage, block-protocol upload with conflict copies, resumable download, `pull` mirror |
| `tagdrive-testkit` | Test harness: process spawning, deterministic data, mock OIDC provider, `tagdrive-test-server` (fault hooks, adjustable clock), a test API client |
| `xtask` | RSS measurements, OpenAPI export |

## Key flows

- **Upload (sync clients):** client chunks with FastCDC → `POST /blocks/check` → `PUT /blocks/{hash}` for the
  missing ones (verified, fsynced, leased to the user) → commit the manifest in one writer transaction
  (possession, quota, base revision, name rules, change event, idempotency record). Only changed blocks travel.
- **Upload (browser):** resumable upload session (sequential `PATCH`es into `staging/`), then a supervised
  background task chunks the staged file through the same block and commit paths.
- **Download:** streams the revision snapshotted at request start block by block, with ranges; superseded revisions
  survive `gc.grace` for in-flight downloads. Delta clients use the manifest + `GET /blocks/{hash}`.
- **Change feed:** per-user sequence written in the mutating transaction; long-poll via an in-process notifier.
  Clients resync with cursor → `/tree` → replay. The web UI long-polls the feed while its tab is visible and
  refetches the shown listing (debounced) instead of keeping a local model; `410`/`400` take a fresh cursor.
- **Web UI listings:** Drive, label views, `/search` and `/recent` share one `NodeList` (list or grid, sorting,
  selection, context menu, keyboard shortcuts, drag-to-move); its state rules (selection, sort, file kinds, search
  URL) are pure modules in `web/src/lib` with unit tests. Search and recent call `GET /search` and show each
  result's folder from the page's `ancestors`; the header box replaces the history entry while typing on
  `/search` and drops stale responses. Previews load the content URL into `<img>`/`<video>`/`<audio>` or fetch the
  first 256 KiB as plain text; the content endpoint's `sandbox` CSP and `nosniff` stay as they are. Trash and move
  toasts offer Undo (restore / move back).
- **GC:** mutations only enqueue *candidate* hashes; the sweeper deletes a block row (and then its file) only if no
  revision references it and no lease holds it, re-checked under the block's hash lock. A missed enqueue leaks
  space (repaired by `fsck`) but never deletes live data.

- **Maintenance loop** (`gc.interval_secs`): expire idle upload sessions, delete finished session rows after
  `upload.finished_retention_hours`, purge trash past `trash.retention_days`, reap superseded revisions older than
  `gc.grace_secs` and expired leases, sweep candidates, scan a bounded slice of `blocks/` for orphan files, prune
  change events (90 d; older cursors get 410) and idempotency records (24 h).

## Authentication

- **Web:** backend-for-frontend. `/auth/login` stores state, nonce and PKCE verifier server-side and binds them to
  the browser with a short-lived `__Host-td_login` cookie; `/auth/callback` exchanges the code, validates the
  id_token (issuer, audience, nonce, expiry, algorithm, JWKS with rate-limited refresh), optionally merges
  userinfo (same `sub`), provisions the user on first login keyed by `(issuer, sub)` and issues a fresh
  `__Host-td_session` cookie (HttpOnly, SameSite=Lax; idle/absolute lifetime, admins capped at 12 h).
  State-changing requests with a session need `X-TagDrive-Request: 1` and a same-origin `Origin` (CSRF).
- **API clients:** personal access tokens (`tdp_…`, stored hashed) created through a web session. Bearer tokens
  cannot create tokens or reach admin routes. Sessions and tokens stop working when the user's last web login is
  older than `auth.max_offline_days`.
- **Authorization:** every resource is owned by one user; foreign resources are indistinguishable from missing ones
  (404). The OIDC HTTP client and the CLI use hyper + rustls (ring, native roots), never plain HTTP outside the
  explicit development mode.

## Packaging and operations

- `Dockerfile`: `web` (Node 22, `npm ci && npm run build`) → `build` (Rust on Alpine, static musl binaries,
  `TAGDRIVE_REQUIRE_WEB=1` so the image never ships the placeholder UI) → `runtime` (distroless/static, only
  `tagdrive`, UID 10001, `VOLUME /data`, port 8080); `mock-idp` carries the test IdP and `tagdrive-cli`.
- Allocator: glibc builds use the system allocator; musl builds use mimalloc (`#[global_allocator]` under
  `cfg(target_env = "musl")`), because musl's allocator is slow and fragments under the multi-threaded runtime.
  mimalloc is built with its `no_thp` feature: by default it `madvise(MADV_HUGEPAGE)`s its arena, so with
  transparent huge pages in `madvise` mode (the Ubuntu/Debian and GitHub-runner default) every 2 MiB region the
  idle server touches becomes fully resident whenever the kernel has free huge pages. Measured idle VmRSS on the
  same host: 21.5–30.9 MB with 6–14 MiB `AnonHugePages` (34.4 MB on GitHub runners) vs 16.0–16.2 MB and 0 kB
  without; `transfer-2g` VmHWM stays at 37.6 MB. On hosts with THP `always` the kernel uses huge pages for every
  allocator, glibc included; that is an operator choice (`MIMALLOC_ALLOW_THP=0` additionally disables THP for the
  process).
- The `test-hooks` feature (fault injection, adjustable clock, `/__test/*` routes) is enabled only by
  `tagdrive-testkit`'s `tagdrive-test-server`. Building `tagdrive-server` in the same cargo invocation as the
  testkit unifies the feature into the release binary, so release, RSS and Docker builds always run
  `cargo build -p tagdrive-server --bin tagdrive` on its own; CI checks the feature tree and greps the release
  binary for `/__test/maintenance`.
- Observability: `tracing` to stderr (pretty or JSON; request spans carry method, route template and request id
  only). Prometheus metrics on a separate listener; state gauges (active upload sessions, leases, pending bytes,
  GC candidates, RSS) are computed per scrape.
- Gates: `cargo xtask rss idle` (AC4) runs on every PR for the glibc release binary and the musl binary from the
  image; `cargo xtask rss transfer-2g` (AC5) runs on `main`, nightly and labelled PRs; `scripts/docker-smoke.sh`
  (AC28) exercises the images end to end; `scripts/ac-coverage.sh` keeps every acceptance criterion mapped to an
  existing test.

## Invariants

- Metadata changes are atomic and durable before they are acknowledged; a revision exists only after its
  transaction commits, and possession is granted only for verified, fsynced bytes.
- Tenant isolation over bandwidth: dedup saves disk only; no response reveals another user's blocks, usage or
  activity (per-user possession checks, owner-only block reads, identical PUT responses, per-user feed sequence).
  The exception is the session-only admin role: it sees every user's storage use, file sizes and recognised file
  types, and the kind and time of their changes and latest sign-in, but never their file or label names.
- Bounded memory: every byte path streams with fixed buffers; the largest in-memory unit is one block (≤ 4 MiB),
  bounded by permits. Targets: idle RSS < 30 MB, < 100 MB while transferring a 2 GiB file.
- Lock order: at most one hash-stripe lock, always acquired before the writer connection.
- Quota: `used_bytes` (current revisions, trash included) changes only in commit/purge transactions;
  `pending_bytes` (leased but uncommitted PUTs, upload reservations) is capped in-transaction and recomputed from
  the model at startup.
