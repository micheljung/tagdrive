# TagDrive sync protocol (`/api/v1`)

This document is **normative** for clients that synchronize with a TagDrive server (the bundled `tagdrive-cli`,
future desktop clients). The key words MUST, SHOULD and MAY are to be read as in RFC 2119. The machine-readable
endpoint description is the OpenAPI document served at `/api/v1/openapi.json`; this document defines the
behaviour that a schema cannot express: ordering, retries, idempotency, conflicts and resynchronization.

Wire types live in `crates/tagdrive-core/src/api/` and are shared by server and CLI.

## 1. Conventions

- All endpoints are under `/api/v1`. Request and response bodies are JSON (`application/json`) except block
  bodies, upload-session bodies and file content (`application/octet-stream`).
- Ids are hyphenated UUIDv7 strings; timestamps are unix milliseconds; sizes are bytes; block hashes are 64
  lowercase hex characters of BLAKE3-256.
- Errors: any non-2xx response carries `{"error": "<code>", "message": "<text>", "details": <object|null>}`.
  Clients MUST branch on `error` (and the status), never on `message`. See §11 for the codes.
- Paged lists take `?cursor=<opaque>&limit=<1..1000>` (default 200, larger values are clamped) and return
  `{"items": [...], "next": "<cursor>" | null}`. `next` is opaque; pass it back unchanged. Non-paged lists
  return `{"items": [...]}`.
- Node responses carry `ETag: "<version>"`.
- Clients SHOULD send `X-TagDrive-Client-Id: <1–128 visible ASCII>` on every request. It is recorded as the
  `origin` of change events, so a client can recognize its own changes in the feed.

## 2. Authentication

- **Web UI:** OpenID Connect (authorization code + PKCE) into a server-side session cookie. Cookie-authenticated
  non-GET requests MUST carry `X-TagDrive-Request: 1` and an `Origin` equal to the server's public URL (CSRF).
- **Clients:** `Authorization: Bearer tdp_…` personal access tokens (PATs), created in the web UI
  (`POST /tokens` is session-only; the secret is shown once). PATs expire (default 90 days) and can be revoked.
- Bearer tokens cannot create tokens or call admin endpoints (`403`).
- **Offline limit:** every PAT of a user is rejected with `401 reauth_required` once the user has not logged in
  to the web UI for more than `auth.max_offline_days` (default 30). This forces periodic re-authentication at
  the identity provider (offboarding). Clients MUST surface this to the user verbatim as:
  `log in to the web UI once to reactivate your tokens`. Logging in once reactivates all unexpired PATs; the
  client does not need a new token.
- Other `401` codes: `unauthenticated` (no credentials), `invalid_token` (unknown, expired or revoked PAT; the
  user must create a new token). Disabled accounts get `403 account_disabled`.

## 3. Content model

- A **file** is a sequence of content-defined blocks: FastCDC 2020 (`chunker = "fastcdc-2020-v1"`, minimum
  256 KiB, average 1 MiB, maximum 4 MiB) over the file bytes, each block addressed by the BLAKE3-256 of its
  content. Clients MUST use the exact chunker of `tagdrive_core::chunk` (golden vectors guard its boundaries);
  a client with different boundaries still works but loses delta efficiency.
- A **manifest** is the ordered list `[{hash, size}]`; the server derives offsets and the total size.
- Only the current revision of a file is user-visible. A superseded revision is kept for `gc.grace`
  (default 1 h) solely to let in-flight downloads finish.
- Blocks are deduplicated globally on disk but **possession is per user**: a user can only reference, check or
  fetch blocks they uploaded themselves or that are part of their own files. No response reveals whether
  another user holds a block.

## 4. Block protocol (client-side chunking; normative upload path for sync clients)

1. **Chunk** the local file (streaming; one 4 MiB buffer suffices).
2. **Check:** `POST /blocks/check {"hashes": [...]}` with at most 10 000 hashes per request (deduplicate first).
   The response `{"missing": [...]}` lists the hashes the caller does not possess (request order).
3. **Upload** every missing block: `PUT /blocks/{hash}` with the exact block bytes and a `Content-Length`
   (≤ 4 MiB, required → `411 length_required` otherwise). The server verifies BLAKE3 and length
   (`422 hash_mismatch`) and fsyncs before acknowledging `200 {"hash", "size"}` — the response is identical
   whether the block was new or already stored. A PUT grants the caller a **lease** on the block
   (`gc.lease_ttl_secs`, default 6 h) during which it counts as possessed. PUT is idempotent; clients MAY run
   several PUTs concurrently (`tagdrive-cli` uses 4) and MUST retry transport failures.
   Leased-but-uncommitted bytes are charged against the quota as `pending_bytes` (`507 quota_exceeded` early).
4. **Commit** (§5) the manifest.

An interrupted or crashed PUT grants nothing: the block stays "missing" for `check`.

## 5. Commit

- New file: `POST /files {"parent_id", "name", "on_conflict"?, "blocks": [{hash, size}], "size"?, "client_mtime"?}`.
- New revision: `POST /files/{id}/revisions {"base_revision_id", "blocks", "size"?, "client_mtime"?}`.
- Both return `{"node": NodeSnapshot, "revision_id"}` (`CommitResult`): `201` for a new file, `200` for a new revision.

The commit is one transaction: possession of every block, quota, parent state and base revision are checked and
the revision, references, usage and change event are written atomically. Errors:

| Status / code | Meaning | Client reaction |
|---|---|---|
| `409 missing_blocks` (`details.hashes`) | A block is not possessed (lease expired, never uploaded) | Re-run check + PUT, then retry the commit with the **same** key |
| `409 revision_conflict` (`details.current_revision_id`) | `base_revision_id` is not the current revision | Conflict handling (§7) |
| `409 name_conflict` (`details.existing_id`) | Name taken in the parent (by name key) and `on_conflict = "reject"` | Conflict handling (§7) or `on_conflict = "rename"` |
| `409 parent_trashed` / `node_trashed` | Target folder or file is in the trash | Surface to user |
| `422 manifest_size_mismatch` / `size_mismatch` | Declared sizes disagree with stored blocks | Client bug |
| `507 quota_exceeded` | `used − old + new > quota` | Surface to user |

## 6. Idempotency and retries

- Every mutating `POST` (`/files`, `/files/{id}/revisions`, `/folders`, `/uploads`, `/uploads/{id}/complete`,
  `/trash/{id}/restore`) accepts `Idempotency-Key: <visible ASCII>`. Clients MUST generate **one key per
  logical operation** (`tagdrive-cli`: a fresh UUIDv7) and MUST reuse it for every retry of that operation.
- The key is stored in the same transaction as the mutation; a replay returns the original status and body
  without applying anything. Keys are retained for 24 h.
- Reusing a key with a different request body → `422 idempotency_key_reused`.
- A retry after a lost response is therefore always safe. A conflict copy (§7) is a *different* operation and
  gets a new key.
- `PUT /blocks/{hash}` and all `GET`s are naturally idempotent.

## 7. Conflicts

- **Content:** a client that edits a file based on revision R MUST commit with `base_revision_id = R`. If the
  file changed meanwhile the server answers `409 revision_conflict`. The client MUST NOT retry blindly with the
  new revision; it keeps both versions by committing its content as a **conflict copy**: a new file in the same
  folder named `<stem> (conflict <host> <YYYY-MM-DD>).<ext>` (suffix rule of `tagdrive_core::name::with_suffix`:
  the extension starts at the last dot unless the name starts with a dot; UTC date), with
  `on_conflict = "rename"` so repeated conflicts on the same day become `… (1)`, `… (2)`. The blocks are already
  possessed, so only the commit is repeated (with a new idempotency key). A `409 name_conflict` when creating a
  new file is handled the same way.
- **Metadata:** `PATCH /nodes/{id}` and `DELETE /nodes/{id}` accept `If-Match: "<version>"`; a stale version
  gives `412 precondition_failed` with `details.current_version`. Without `If-Match` the last writer wins.

## 8. Downloads

- `GET /files/{id}/content` streams the current revision. It supports `Range: bytes=a-b | a- | -n`
  (`206` + `Content-Range`, unsatisfiable → `416`), `ETag: "<revision id>"` and `If-Range`.
- **Resume:** a client that has a prefix of length L of a download MUST resume with `Range: bytes=L-` **and**
  `If-Range: <ETag of the first response>`. `206` means the same revision continues at L; `200` means the file
  changed and the full new content follows — the client MUST discard its prefix. (`tagdrive-cli` keeps the
  prefix in `<dest>.tdpart` and the ETag in `<dest>.tdpart.etag`.)
- **Grace:** the revision is snapshotted at request start. It stays readable while current or superseded for
  less than `gc.grace` (default 1 h), regardless of file size. After that a long-running download may be
  **aborted** (connection closed before the announced length) — never silently mixed with other content.
  Clients MUST treat a short body as an error and retry with `If-Range`.
- `GET /files/{id}/manifest?from=<index>&limit=<n>` returns pages of `{revision_id, size, block_count,
  blocks: [{hash, offset, size}], next}` for the current revision; `GET /blocks/{hash}` returns a possessed
  block's bytes (others → `404`). Together they allow **delta downloads**: copy blocks the client already has
  (by hash) from its previous local version, fetch only the rest, and verify every block against its hash.
- Content responses carry `Content-Disposition: attachment` (RFC 6266/5987), `X-Content-Type-Options: nosniff`
  and a sandboxing CSP.

## 9. Change feed and resynchronization

- Every mutation appends events to a **per-user** feed with a strictly increasing `seq` (no global counter).
- `GET /changes/cursor` → `{"cursor"}` positioned at the current end of the feed.
- `GET /changes?cursor=<c>&limit=<≤1000>&wait=<0..30 s>` → `{"events": [...], "cursor", "has_more"}`. With
  `wait > 0` the request long-polls until an event arrives or the timeout passes (then `events: []` and the same
  cursor). Always continue with the returned `cursor`; `has_more = true` means more events are available now.
- Event: `{seq, kind, origin, node?, label?, at}`. Kinds: `node.created`, `node.updated` (rename/move),
  `node.revision`, `node.labels`, `node.trashed`, `node.restored`, `node.deleted` (permanent; carries the last
  state), `label.created`, `label.updated`, `label.deleted` (clients drop the label id from all nodes; no per-node
  events). Trash, restore and purge of a folder emit one event **per affected node**. `node` / `label` are full
  snapshots, so events are applied as idempotent upserts (or deletes for `node.deleted`) keyed by id; replaying
  an event twice is harmless.
- Events are retained for 90 days. An older cursor → `410 cursor_expired`: the client MUST resync. A malformed
  cursor → `400 invalid_cursor`.

**Resync procedure (normative).** On first sync and after `410 cursor_expired`:

1. `GET /changes/cursor` — **first**, before listing anything.
2. Page through `GET /tree` (all nodes of the user — root, live and trashed, with labels — ordered by id) and
   replace the local model with the result.
3. Replay `GET /changes?cursor=<cursor from step 1>` until `has_more = false`, applying every event as an upsert or
   delete.

Taking the cursor before the listing guarantees that every change racing with step 2 is replayed in step 3, so the
model converges (applying an already-listed state again is idempotent). Afterwards the client only follows the feed
from its stored cursor. A node is visible to the user iff it and all its ancestors have `trashed_at = null`.

`tagdrive-cli pull` implements exactly this, keeps the cursor and the model in `<dir>/.tagdrive/state.json`, and
applies renames, moves, trash and deletions locally; files with a new revision are rebuilt by block-level delta
(§8). Local edits are never overwritten (kept as a local conflict copy).

## 10. Upload sessions (browser path)

For clients that cannot chunk (the web UI), the server chunks:

1. `POST /uploads {"parent_id", "name", "size", "on_conflict"?}` or `{"target_node_id", "base_revision_id"?,
   "size"}` (+ `Idempotency-Key`) → `201` session status. Reserves `size` (overwrite: the growth) in
   `pending_bytes`; at most 8 active sessions per user (`429 too_many_uploads`).
2. `PATCH /uploads/{id}` with `Upload-Offset: <received_bytes>` and a body of sequential bytes → `204` +
   new `Upload-Offset`. Only fsynced bytes count; after a disconnect `HEAD /uploads/{id}` returns the durable
   `Upload-Offset` (and `Upload-Length`) to resume from. Wrong offset → `409 offset_mismatch`
   (`details.received_bytes`); a concurrent PATCH → `409 upload_busy`; beyond the declared size → `413`.
3. `POST /uploads/{id}/complete` → `202` (`processing`); `received_bytes` must equal `size`
   (`409 upload_incomplete`). The server chunks the staging file and commits exactly once (same checks as §5).
4. Poll `GET /uploads/{id}` until `status` is `committed` (with `result_node_id` / `result_revision_id`) or
   `failed` (with `error`). `DELETE /uploads/{id}` aborts (`409 upload_processing` while processing).

Sessions idle for `upload.session_ttl_hours` (24 h) expire. Upload sessions give no bandwidth delta; sync clients
SHOULD use the block protocol.

## 11. Error codes

| Status | Codes |
|---|---|
| 400 | `invalid_request`, `invalid_body`, `invalid_query`, `invalid_cursor`, `invalid_if_match`, `bad_content_length`, `upload_offset_required`, `invalid_hash` |
| 401 | `unauthenticated`, `invalid_token`, `reauth_required` |
| 403 | `forbidden`, `csrf`, `account_disabled` |
| 404 | `not_found` (also for resources of other users and malformed ids) |
| 409 | `name_conflict`, `revision_conflict`, `missing_blocks`, `parent_trashed`, `node_trashed`, `node_not_trashed`, `not_trash_root`, `not_a_folder`, `not_a_file`, `cycle`, `root_immutable`, `upload_busy`, `upload_not_receiving`, `upload_processing`, `upload_incomplete`, `offset_mismatch` |
| 410 | `cursor_expired` |
| 411 | `length_required` |
| 412 | `precondition_failed` |
| 413 | `payload_too_large` |
| 416 | (range not satisfiable) |
| 422 | `invalid_name`, `hash_mismatch`, `manifest_size_mismatch`, `size_mismatch`, `idempotency_key_reused`, `invalid_request` |
| 429 | `too_many_uploads` |
| 507 | `quota_exceeded` |
| 500 | `internal` |

## 12. Names

Names are stored NFC; uniqueness among live siblings uses `name_key = NFC(default_case_fold(NFC(name)))`.
Invalid: empty, `.`, `..`, containing `/`, U+0000–U+001F or U+007F, longer than 255 UTF-8 bytes
(`422 invalid_name`). `on_conflict = "rename"` picks `name (1).ext`, `name (2).ext`, …

## 13. Search

`GET /search` finds the caller's live nodes by name (never content, never the root, never trashed nodes). All
query parameters are optional and combine with AND; without any, every live node is listed.

- `q`: at most 255 bytes (`400 invalid_query` otherwise). Split on whitespace; every term must be a substring
  of the node's `name_key` (§12), so matching is case- and normalization-insensitive (`STRASSE` finds
  `Straße`). `%` and `_` are literal.
- `type`: `folder`, `file` (any file), or `image`, `video`, `audio`, `document`, `archive` — files whose name
  extension (after the last dot, case-insensitive) is in a fixed server table. Anything else → `400
  invalid_query`.
- `labels`: comma-separated label ids that must **all** be assigned. As for `/labels/view`: unknown, foreign
  or malformed ids → `404 not_found`; more than 100 → `400 invalid_query`.
- `modified_after`: unix ms; matches `updated_at >= modified_after`.
- `sort`: `name` (default; `name_key` ascending, then id) or `modified` (`updated_at` descending, then id
  descending).
- `cursor`, `limit`: paging as in §1. A cursor is only valid for the same `sort` (`400 invalid_cursor`).

The response extends the paged list with the folders needed to show where each item lives:
`{"items": [NodeSnapshot], "next": "<cursor>" | null, "ancestors": [{"id", "parent_id", "name"}]}`.
`ancestors` holds every folder from the root (`parent_id: null`, `name: ""`) down to the parent of each item
of this page, each once, in no particular order; follow `parent_id` to build an item's path.
