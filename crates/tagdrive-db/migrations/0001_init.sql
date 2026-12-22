-- TagDrive initial schema (plan §3.3).
-- IDs: UUIDv7 TEXT. Hashes: 32-byte BLOB (BLAKE3). Timestamps: unix ms INTEGER.
-- All tables are STRICT so SQLite enforces the declared column types.

CREATE TABLE schema_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE users (
    id            TEXT PRIMARY KEY NOT NULL,
    issuer        TEXT NOT NULL,
    subject       TEXT NOT NULL,
    email         TEXT,
    display_name  TEXT,
    is_admin      INTEGER NOT NULL DEFAULT 0 CHECK (is_admin IN (0, 1)),
    quota_bytes   INTEGER NOT NULL CHECK (quota_bytes >= 0),
    used_bytes    INTEGER NOT NULL DEFAULT 0 CHECK (used_bytes >= 0),
    pending_bytes INTEGER NOT NULL DEFAULT 0 CHECK (pending_bytes >= 0),
    change_seq    INTEGER NOT NULL DEFAULT 0,
    disabled      INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
    created_at    INTEGER NOT NULL,
    last_login_at INTEGER,
    UNIQUE (issuer, subject)
) STRICT;

CREATE TABLE sessions (
    id_hash         BLOB PRIMARY KEY NOT NULL,
    user_id         TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at      INTEGER NOT NULL,
    last_seen_at    INTEGER NOT NULL,
    idle_expires_at INTEGER NOT NULL,
    abs_expires_at  INTEGER NOT NULL,
    user_agent      TEXT
) STRICT;
CREATE INDEX sessions_user_id ON sessions (user_id);
CREATE INDEX sessions_abs_expires_at ON sessions (abs_expires_at);

CREATE TABLE api_tokens (
    id           TEXT PRIMARY KEY NOT NULL,
    user_id      TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_hash   BLOB NOT NULL UNIQUE,
    prefix       TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER,
    expires_at   INTEGER,
    revoked_at   INTEGER
) STRICT;
CREATE INDEX api_tokens_user_id ON api_tokens (user_id);

CREATE TABLE oidc_logins (
    state         TEXT PRIMARY KEY NOT NULL,
    binding_hash  BLOB NOT NULL,
    pkce_verifier TEXT NOT NULL,
    nonce         TEXT NOT NULL,
    return_to     TEXT NOT NULL,
    expires_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX oidc_logins_expires_at ON oidc_logins (expires_at);

-- Parent FK is RESTRICT (checked immediately); purge deletes strictly bottom-up.
CREATE TABLE nodes (
    id                  TEXT PRIMARY KEY NOT NULL,
    owner_id            TEXT NOT NULL REFERENCES users (id),
    parent_id           TEXT REFERENCES nodes (id) ON DELETE RESTRICT,
    kind                TEXT NOT NULL CHECK (kind IN ('folder', 'file')),
    name                TEXT NOT NULL,
    name_key            TEXT NOT NULL,
    current_revision_id TEXT,
    size                INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    version             INTEGER NOT NULL DEFAULT 1,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL,
    trashed_at          INTEGER,
    trash_root_id       TEXT,
    original_parent_id  TEXT
) STRICT;
CREATE UNIQUE INDEX nodes_live_sibling_name ON nodes (parent_id, name_key) WHERE trashed_at IS NULL;
CREATE UNIQUE INDEX nodes_one_root_per_owner ON nodes (owner_id) WHERE parent_id IS NULL;
CREATE INDEX nodes_owner_trashed ON nodes (owner_id, trashed_at);
CREATE INDEX nodes_trash_root_id ON nodes (trash_root_id);
-- Full (non-partial) parent index: used by the RESTRICT FK check and by subtree CTEs.
CREATE INDEX nodes_parent_id ON nodes (parent_id);

CREATE TABLE revisions (
    id               TEXT PRIMARY KEY NOT NULL,
    node_id          TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    owner_id         TEXT NOT NULL,
    base_revision_id TEXT,
    size             INTEGER NOT NULL CHECK (size >= 0),
    block_count      INTEGER NOT NULL CHECK (block_count >= 0),
    chunker          TEXT NOT NULL,
    client_mtime     INTEGER,
    origin           TEXT,
    created_at       INTEGER NOT NULL,
    superseded_at    INTEGER
) STRICT;
CREATE INDEX revisions_superseded_at ON revisions (superseded_at) WHERE superseded_at IS NOT NULL;
CREATE INDEX revisions_node_id ON revisions (node_id);

CREATE TABLE revision_blocks (
    revision_id TEXT NOT NULL REFERENCES revisions (id) ON DELETE CASCADE,
    idx         INTEGER NOT NULL CHECK (idx >= 0),
    owner_id    TEXT NOT NULL,
    block_hash  BLOB NOT NULL CHECK (length(block_hash) = 32),
    "offset"    INTEGER NOT NULL CHECK ("offset" >= 0),
    size        INTEGER NOT NULL CHECK (size >= 0),
    PRIMARY KEY (revision_id, idx)
) STRICT, WITHOUT ROWID;
CREATE INDEX revision_blocks_owner_hash ON revision_blocks (owner_id, block_hash);
CREATE INDEX revision_blocks_hash ON revision_blocks (block_hash);
CREATE INDEX revision_blocks_revision_offset ON revision_blocks (revision_id, "offset");

CREATE TABLE blocks (
    hash       BLOB PRIMARY KEY NOT NULL CHECK (length(hash) = 32),
    size       INTEGER NOT NULL CHECK (size >= 0),
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE gc_candidates (
    hash        BLOB PRIMARY KEY NOT NULL CHECK (length(hash) = 32),
    enqueued_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX gc_candidates_enqueued_at ON gc_candidates (enqueued_at);

-- holder: 'direct' or an upload session id. charged = 1 iff the lease's size is held in users.pending_bytes.
CREATE TABLE block_leases (
    id         TEXT PRIMARY KEY NOT NULL,
    user_id    TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    hash       BLOB NOT NULL CHECK (length(hash) = 32),
    holder     TEXT NOT NULL,
    size       INTEGER NOT NULL CHECK (size >= 0),
    charged    INTEGER NOT NULL CHECK (charged IN (0, 1)),
    expires_at INTEGER NOT NULL,
    UNIQUE (user_id, hash, holder)
) STRICT;
CREATE INDEX block_leases_hash ON block_leases (hash);
CREATE INDEX block_leases_expires_at ON block_leases (expires_at);
CREATE INDEX block_leases_holder ON block_leases (holder);

CREATE TABLE upload_sessions (
    id                 TEXT PRIMARY KEY NOT NULL,
    user_id            TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    parent_id          TEXT NOT NULL,
    name               TEXT NOT NULL,
    on_conflict        TEXT NOT NULL,
    target_node_id     TEXT,
    base_revision_id   TEXT,
    declared_size      INTEGER NOT NULL CHECK (declared_size >= 0),
    reserved_bytes     INTEGER NOT NULL CHECK (reserved_bytes >= 0),
    received_bytes     INTEGER NOT NULL DEFAULT 0 CHECK (received_bytes >= 0 AND received_bytes <= declared_size),
    status             TEXT NOT NULL
        CHECK (status IN ('receiving', 'processing', 'committed', 'failed', 'aborted')),
    result_node_id     TEXT,
    result_revision_id TEXT,
    error              TEXT,
    client_mtime       INTEGER,
    last_activity_at   INTEGER NOT NULL,
    expires_at         INTEGER NOT NULL
) STRICT;
CREATE INDEX upload_sessions_user_status ON upload_sessions (user_id, status);
CREATE INDEX upload_sessions_expires_at ON upload_sessions (expires_at);

CREATE TABLE labels (
    id         TEXT PRIMARY KEY NOT NULL,
    owner_id   TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    name_key   TEXT NOT NULL,
    color      TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (owner_id, name_key)
) STRICT;

CREATE TABLE node_labels (
    node_id    TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    label_id   TEXT NOT NULL REFERENCES labels (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (node_id, label_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX node_labels_label_node ON node_labels (label_id, node_id);

CREATE TABLE changes (
    user_id    TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    node_id    TEXT,
    label_id   TEXT,
    origin     TEXT,
    payload    TEXT NOT NULL CHECK (json_valid(payload)),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX changes_created_at ON changes (created_at);

CREATE TABLE idempotency_keys (
    user_id      TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    key          TEXT NOT NULL,
    route        TEXT NOT NULL,
    request_hash BLOB NOT NULL,
    status       INTEGER NOT NULL,
    body         BLOB NOT NULL,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (user_id, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX idempotency_keys_created_at ON idempotency_keys (created_at);
