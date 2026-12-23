# TagDrive

TagDrive is a **source-available**, self-hosted file drive written in Rust. Files live in folders *and* carry any
number of personal labels; a label view works like a virtual folder across your whole drive. One small binary
serves the web UI and a sync-ready REST API, stores metadata in SQLite and file contents as deduplicated,
content-defined blocks.

> **Status: v1 (early).** The feature set below is implemented and covered by automated acceptance tests, but the
> project has not been used in production yet. Back up your data directory; the storage format may still change
> (with a migration) before 1.0.

## Features

- **Folders + labels** — one parent folder per file or folder, many flat labels per item; label views with
  "all of" / "any of" filters.
- **Web UI** (embedded in the binary) — browse, drag & drop uploads with progress and resume, labels, rename,
  move, trash/restore, usage bar, admin pages (overview, storage, users
  and quotas); follows the change feed, so changes from the CLI or other browsers appear without a reload.
- **Search and everyday comforts** — name search across the drive (case-insensitive, all words) with type,
  modified and label filters and each result's location; a *Recent* view; list or grid view with thumbnails for
  small images; sortable columns; multi-select with bulk move, label, download and trash; previews for images,
  audio, video and text; right-click menus, drag items onto folders to move them, Undo for trash and move, and
  keyboard shortcuts (press `?`).
- **Efficient storage** — FastCDC chunks (~1 MiB average) addressed by BLAKE3 and deduplicated across all users;
  editing 1 MiB of a large file transfers about 1 MiB.
- **Sync-ready API** (`/api/v1`, OpenAPI in [docs/openapi.json](docs/openapi.json)) — missing-block delta
  uploads, per-user change feed with long-poll, base-revision conflicts, idempotent mutations.
  The protocol is specified in [docs/protocol.md](docs/protocol.md).
- **`tagdrive-cli`** — upload, resumable download and incremental one-way `pull` mirrors.
- **OpenID Connect login** (authorization code + PKCE; Keycloak, Authentik and other providers), users created
  on first login, admin role from a group claim, personal access tokens for the CLI and API clients.
- **Safety** — every change is one durable SQLite transaction; crash-safe block writes; concurrency-safe garbage
  collection with grace periods; per-user quotas; trash with retention; `tagdrive admin fsck`.
- **Small footprint** — idle RSS below 30 MB and below 100 MB while transferring a 2 GiB file (both gated in CI).

## Quickstart (Docker)

You need an OpenID Connect provider and a confidential client for TagDrive with the redirect URI
`<public_url>/auth/callback` (see [Identity provider](#identity-provider) below).

```sh
docker build -t tagdrive .            # multi-stage: web UI + static musl binary on distroless (UID 10001)

docker volume create tagdrive-data
docker run -d --name tagdrive -p 8080:8080 -v tagdrive-data:/data \
  -e TAGDRIVE_SERVER__PUBLIC_URL=https://drive.example.org \
  -e TAGDRIVE_OIDC__ISSUER=https://idp.example.org/realms/tagdrive \
  -e TAGDRIVE_OIDC__CLIENT_ID=tagdrive \
  -e TAGDRIVE_OIDC__CLIENT_SECRET='<client secret>' \
  tagdrive
curl -fsS http://localhost:8080/readyz   # 200 once the database, block store and IdP discovery are ready
```

Then open the public URL and log in. Every configuration key can be set with an environment variable
`TAGDRIVE_<SECTION>__<KEY>` (note the double underscore) or in a TOML file passed with `--config`.
[config/tagdrive.example.toml](config/tagdrive.example.toml) documents every key with its default:

```sh
docker run -d --name tagdrive -p 8080:8080 -v tagdrive-data:/data \
  -v "$PWD/tagdrive.toml:/etc/tagdrive.toml:ro" -e TAGDRIVE_OIDC__CLIENT_SECRET='<client secret>' \
  tagdrive serve --config /etc/tagdrive.toml
```

The image runs as UID 10001 with the data directory on the `/data` volume (`blocks/`, `staging/`,
`tagdrive.db`). Run the integrity check with the server stopped:
`docker run --rm -v tagdrive-data:/data tagdrive admin fsck` (add `--repair` to fix what is fixable).

### Local development without TLS

Cookies are `Secure` and `__Host-` prefixed, so the server requires an `https://` public URL. For a local test
setup set `server.allow_insecure_http = true` (`TAGDRIVE_SERVER__ALLOW_INSECURE_HTTP=true`) with an
`http://localhost:8080` public URL; only then is an `http://` issuer accepted as well. Never use this in production.

The repository ships a mock identity provider for tests (`docker build --target mock-idp -t tagdrive-mock-idp .`);
[scripts/docker-smoke.sh](scripts/docker-smoke.sh) shows a complete setup with it.

### Reverse proxy and TLS

TagDrive does not terminate TLS. Put it behind a reverse proxy (Caddy, nginx, Traefik) that serves the public URL
over HTTPS and forwards to port 8080. TagDrive derives its own URLs from `server.public_url` and checks the
`Origin` of state-changing browser requests against it, so the proxy must not rewrite the host the browser sees.
Recommended proxy settings:

- request bodies up to 16 MB (block PUTs ≤ 4 MiB, upload PATCHes and commits ≤ 8 MiB) and no request buffering
  (nginx: `client_max_body_size 16m; proxy_request_buffering off;`) — uploads are streamed to disk;
- read timeout of at least 60 s (change-feed long-poll waits up to 30 s);
- keep `/metrics` private: it is only served on the separate `server.metrics_bind` listener.

### Identity provider

TagDrive needs a **confidential** OIDC client using the authorization code flow (PKCE S256 is always used), the
scopes `openid email profile` (default `oidc.scopes`) and a claim listing the user's groups for the admin role
(`oidc.admin_claim = "groups"`, `oidc.admin_value = "tagdrive-admins"`). Admin status is re-evaluated at every
login.

- **Keycloak:** issuer `https://<host>/realms/<realm>`. Create an OpenID Connect client with *Client
  authentication* on and *Standard flow* only, valid redirect URI `<public_url>/auth/callback`, web origin
  `<public_url>`. Add a *Group Membership* mapper with token claim name `groups` and *Full group path* off, and
  create the group `tagdrive-admins`. A ready-made realm is in
  [crates/tagdrive-testkit/keycloak/realm.json](crates/tagdrive-testkit/keycloak/realm.json) (used by the
  nightly Keycloak tests).
- **Authentik:** issuer `https://<host>/application/o/<application-slug>/`. Create an *OAuth2/OpenID Provider*
  (client type *Confidential*, redirect URI `<public_url>/auth/callback`, signing key set) and an application
  using it. The default `profile` scope mapping already emits a `groups` claim with group names; create a group
  `tagdrive-admins` for administrators.

New users get `quota.default_bytes` (10 GiB by default); admins can change quotas on the admin page. Users who do
not log in to the web UI for `auth.max_offline_days` (30) days lose session and token access until they log in
again, so disabling a user at the IdP offboards them.

## Building from source

Requires the Rust toolchain pinned in `rust-toolchain.toml` and, for the web UI, Node.js 22:

```sh
git clone https://github.com/micheljung/tagdrive && cd tagdrive
(cd web && npm ci && npm run build)        # optional: without web/dist a placeholder page is embedded
cargo build --release -p tagdrive-server --bin tagdrive
./target/release/tagdrive serve --config config/tagdrive.example.toml   # after editing the REQUIRED keys
cargo test --workspace                     # unit + acceptance tests (spawns servers and a mock IdP)
```

Build the release server in its own `cargo build -p tagdrive-server` invocation: building it together with
`tagdrive-testkit` would enable the test-only `test-hooks` feature in it (Cargo feature unification).

## Command-line client

`tagdrive-cli` talks to a server with a personal access token (create one in the web UI under *Tokens*):

```sh
cargo build --release -p tagdrive-cli
tagdrive-cli login --server https://drive.example.com --token tdp_...   # verified via /me, stored 0600
tagdrive-cli ls /                         # list a folder (path or node id)
tagdrive-cli mkdir -p projects/2026
tagdrive-cli upload report.pdf projects/2026 --json   # only blocks the server lacks are sent
tagdrive-cli download projects/2026/report.pdf ./report.pdf   # resumes interrupted downloads
tagdrive-cli pull projects ./projects     # one-way mirror; re-run to apply remote changes incrementally
tagdrive-cli labels create work && tagdrive-cli labels assign projects/2026/report.pdf work
tagdrive-cli labels view work
tagdrive-cli usage
```

The configuration lives in `~/.config/tagdrive/config.toml` (or `$TAGDRIVE_CLI_CONFIG`). If a file changed on
the server since you last pulled it, `upload` keeps both versions by storing yours as
`<name> (conflict <host> <date>).<ext>`. The sync protocol is specified in [docs/protocol.md](docs/protocol.md).

> **CLI-only users:** personal access tokens stop working (`reauth_required`) when you have not logged in to the
> web UI for more than `auth.max_offline_days` (default **30** days). The CLI then prints
> "log in to the web UI once to reactivate your tokens" — log in to the web UI once and the existing tokens work
> again. This lets administrators offboard users at the identity provider.

## Operations

- `/healthz` (process up) and `/readyz` (database writable, block store writable, free space above
  `storage.min_free_bytes`, IdP discovered) on the main listener.
- Prometheus metrics on `server.metrics_bind` (off by default): HTTP requests and latency, block upload/download
  bytes, dedup hits, commits, GC candidates/deletions/run time, active upload sessions and leases, pending bytes,
  permit waits, writer transaction durations, resident memory.
- Logs go to stderr (`log.format = "pretty" | "json"`); tokens, cookies, secrets and file names are never logged
  at `info`.
- Maintenance runs every `gc.interval_secs`: upload-session expiry and retention, trash retention, garbage
  collection, change-feed and idempotency-record pruning.

## Architecture

See [docs/architecture.md](docs/architecture.md) for the data layout, crates, upload/download/GC flows and the
invariants they keep.

| Path | Contents |
| --- | --- |
| `crates/tagdrive-core` | Shared types: chunking, hashing, manifests, names, API DTOs |
| `crates/tagdrive-blockstore` | Content-addressed block store |
| `crates/tagdrive-db` | SQLite persistence |
| `crates/tagdrive-server` | Server binary `tagdrive` |
| `crates/tagdrive-cli` | Client binary `tagdrive-cli` |
| `crates/tagdrive-testkit` | Test harness and mock identity provider |
| `web` | Svelte web UI (embedded into the server binary) |
| `xtask` | Development tasks (`cargo xtask rss …`, OpenAPI export) |
| `config`, `scripts`, `Dockerfile` | Example configuration, CI scripts, container image |

## License

TagDrive is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE).
You may use, modify and share it for noncommercial purposes; commercial use requires a separate license
from the author. This is not an OSI-approved license.

Required Notice: Copyright Michel Jung (https://github.com/micheljung/tagdrive)
