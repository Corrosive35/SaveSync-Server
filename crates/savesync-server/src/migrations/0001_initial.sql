-- Ne jamais modifier : ajouter une migration.

CREATE TABLE meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
INSERT INTO users (id, name, created_at_ms) VALUES (1, 'principal', 0);

CREATE TABLE devices (
    id              TEXT PRIMARY KEY NOT NULL,
    user_id         INTEGER NOT NULL REFERENCES users (id),
    name            TEXT NOT NULL,
    platform        TEXT NOT NULL,
    app_version     TEXT NOT NULL,
    token_hash      TEXT UNIQUE,          -- NULL tant que le jeton n'a pas été remis, et après révocation
    paired_at_ms    INTEGER NOT NULL,
    last_seen_at_ms INTEGER,
    revoked_at_ms   INTEGER
);

CREATE TABLE pairing_requests (
    id                TEXT PRIMARY KEY NOT NULL,
    user_id           INTEGER NOT NULL REFERENCES users (id),
    device_name       TEXT NOT NULL,
    platform          TEXT NOT NULL,
    app_version       TEXT NOT NULL,
    nonce_commitment  TEXT NOT NULL,
    server_nonce      TEXT NOT NULL,
    client_nonce      TEXT,
    verification_code TEXT,
    status            TEXT NOT NULL,
    device_id         TEXT,
    remote_addr       TEXT,
    created_at_ms     INTEGER NOT NULL,
    expires_at_ms     INTEGER NOT NULL
);
CREATE INDEX pairing_requests_by_status ON pairing_requests (status, expires_at_ms);

CREATE TABLE games (
    id               INTEGER PRIMARY KEY,
    user_id          INTEGER NOT NULL REFERENCES users (id),
    key              TEXT NOT NULL,
    name             TEXT NOT NULL,
    head_snapshot_id TEXT,
    needs_review     INTEGER NOT NULL DEFAULT 0,
    keep_last        INTEGER,
    next_seq         INTEGER NOT NULL DEFAULT 1,
    created_at_ms    INTEGER NOT NULL,
    updated_at_ms    INTEGER NOT NULL,
    UNIQUE (user_id, key)
);

-- Alias et clés partagent le même espace de noms (vérifié par le serveur).
CREATE TABLE game_aliases (
    user_id INTEGER NOT NULL,
    alias   TEXT NOT NULL,
    game_id INTEGER NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, alias)
) WITHOUT ROWID;

CREATE TABLE snapshots (
    id              TEXT PRIMARY KEY NOT NULL,
    game_id         INTEGER NOT NULL REFERENCES games (id),
    seq             INTEGER NOT NULL,
    parent          TEXT,
    device_id       TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL,
    captured_at_ms  INTEGER NOT NULL,
    reason          TEXT NOT NULL,
    file_count      INTEGER NOT NULL,
    total_size      INTEGER NOT NULL,
    manifest_sha256 TEXT NOT NULL,
    pinned          INTEGER NOT NULL DEFAULT 0,
    label           TEXT,
    UNIQUE (game_id, seq)
);

CREATE TABLE snapshot_blobs (
    snapshot_id TEXT NOT NULL REFERENCES snapshots (id) ON DELETE CASCADE,
    sha256      TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, sha256)
) WITHOUT ROWID;
CREATE INDEX snapshot_blobs_by_sha256 ON snapshot_blobs (sha256);

CREATE TABLE blobs (
    sha256        TEXT PRIMARY KEY NOT NULL,
    size          INTEGER NOT NULL,
    stored_size   INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    touched_at_ms INTEGER NOT NULL      -- dernier envoi ou question « manquant ? » : délai de grâce du ménage
) WITHOUT ROWID;

CREATE TABLE admin_sessions (
    token_hash    TEXT PRIMARY KEY NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL
) WITHOUT ROWID;
