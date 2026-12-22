# TagDrive architecture (overview)

Draft; the detailed design and its rationale are in the v1 work plan. Normative client behaviour is in
[protocol.md](protocol.md).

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
  Clients resync with cursor → `/tree` → replay.
- **GC:** mutations only enqueue *candidate* hashes; the sweeper deletes a block row (and then its file) only if no
  revision references it and no lease holds it, re-checked under the block's hash lock. A missed enqueue leaks
  space (repaired by `fsck`) but never deletes live data.

## Invariants

- Metadata changes are atomic and durable before they are acknowledged; a revision exists only after its
  transaction commits, and possession is granted only for verified, fsynced bytes.
- Tenant isolation over bandwidth: dedup saves disk only; no response reveals another user's blocks, usage or
  activity (per-user possession checks, owner-only block reads, identical PUT responses, per-user feed sequence).
- Bounded memory: every byte path streams with fixed buffers; the largest in-memory unit is one block (≤ 4 MiB),
  bounded by permits. Targets: idle RSS < 30 MB, < 100 MB while transferring a 2 GiB file.
- Lock order: at most one hash-stripe lock, always acquired before the writer connection.
