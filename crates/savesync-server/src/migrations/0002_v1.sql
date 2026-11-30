-- Ne jamais modifier : ajouter une migration.

-- 'admin', identifiant d'appareil, ou NULL (épinglée avant ce schéma : seule l'administration peut la désépingler).
ALTER TABLE snapshots ADD COLUMN pinned_by TEXT;
-- Version actuelle remplacée par une version « conflit » : gardée tant que le jeu est « À vérifier ».
ALTER TABLE snapshots ADD COLUMN conflict_with TEXT;
ALTER TABLE snapshots ADD COLUMN deleted_at_ms INTEGER;
CREATE INDEX snapshots_in_trash ON snapshots (deleted_at_ms) WHERE deleted_at_ms IS NOT NULL;

-- Un jeu à la corbeille quitte l'espace des clés : `key` devient une clé custom: inutilisée, l'ancienne est gardée ici.
ALTER TABLE games ADD COLUMN deleted_at_ms INTEGER;
ALTER TABLE games ADD COLUMN trashed_key TEXT;
ALTER TABLE games ADD COLUMN trashed_aliases TEXT;
CREATE INDEX games_in_trash ON games (deleted_at_ms) WHERE deleted_at_ms IS NOT NULL;

CREATE TABLE audit_log (
    id     INTEGER PRIMARY KEY,
    at_ms  INTEGER NOT NULL,
    actor  TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT,
    detail TEXT
);
