# TagDrive

TagDrive is a **source-available**, self-hosted, label-first file drive written in Rust.
Instead of forcing every file into a single folder hierarchy, TagDrive treats labels as the primary
way to organise and find files, with folders available where they help.

> **Status: pre-alpha — under construction.** Nothing here is usable yet. APIs, storage format and
> configuration will change without notice.

## Goals

- **Label-first organisation** — attach any number of labels to files and browse by them.
- **Efficient storage** — content-defined chunking with block-level deduplication and delta transfers.
- **Small footprint** — a single static binary with an SQLite database and a low, measured memory budget.
- **Standard authentication** — OpenID Connect login for the web UI and personal access tokens for the CLI.
- **Safe by design** — crash-consistent writes, concurrency-safe garbage collection, quotas, trash and conflict handling.

## Planned features

- REST API (`/api/v1`) with an OpenAPI description
- Web UI for browsing, labelling, uploading and administration
- `tagdrive-cli` for upload, download and pull with resumable, deduplicated transfers
- Trash with restore, per-user quotas, revision history
- Docker image and `tagdrive admin fsck` for integrity checks

## Quickstart

There is no release yet. To build from source (requires the Rust toolchain pinned in `rust-toolchain.toml`):

```sh
git clone https://github.com/micheljung/tagdrive
cd tagdrive
cargo build --workspace
cargo test --workspace
```

## Repository layout

| Path | Contents |
| --- | --- |
| `crates/tagdrive-core` | Shared types: chunking, hashing, manifests, names, API DTOs |
| `crates/tagdrive-blockstore` | Content-addressed block store |
| `crates/tagdrive-db` | SQLite persistence |
| `crates/tagdrive-server` | Server binary `tagdrive` |
| `crates/tagdrive-cli` | Client binary `tagdrive-cli` |
| `crates/tagdrive-testkit` | Test harness and mock identity provider |
| `xtask` | Development tasks (`cargo xtask ...`) |

## License

TagDrive is source-available under the [PolyForm Noncommercial License 1.0.0](LICENSE).
You may use, modify and share it for noncommercial purposes; commercial use requires a separate license
from the author. This is not an OSI-approved license.

Required Notice: Copyright Michel Jung (https://github.com/micheljung/tagdrive)
