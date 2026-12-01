-- Ne jamais modifier : ajouter une migration.

-- `invite_key` : clé dérivée lentement du code, jamais le code lui-même.
-- status : active, used, revoked, exhausted (trop d'essais ratés).
CREATE TABLE invitations (
    id              TEXT PRIMARY KEY NOT NULL,
    user_id         INTEGER NOT NULL REFERENCES users (id),
    invite_key      TEXT NOT NULL,
    status          TEXT NOT NULL,
    failed_attempts INTEGER NOT NULL DEFAULT 0,
    created_at_ms   INTEGER NOT NULL,
    expires_at_ms   INTEGER NOT NULL,
    used_at_ms      INTEGER,
    device_id       TEXT,
    device_name     TEXT
);
CREATE INDEX invitations_by_status ON invitations (status, expires_at_ms);
