-- Ne jamais modifier : ajouter une migration.

-- Motifs d'emplacements de saves partagés entre les appareils d'un jeu.
-- `added_by` sans clé étrangère : le ménage efface des appareils, le motif doit rester.
CREATE TABLE game_locations (
    game_id     INTEGER NOT NULL REFERENCES games (id) ON DELETE CASCADE,
    pattern     TEXT NOT NULL,
    kind        TEXT NOT NULL,
    source      TEXT NOT NULL,
    confirmed   INTEGER NOT NULL,
    added_by    TEXT,
    added_at_ms INTEGER NOT NULL,
    PRIMARY KEY (game_id, pattern)
) WITHOUT ROWID;

-- Qui a confirmé chaque motif (`admin` pour l'interface web) : la révocation d'un appareil retire ses confirmations.
-- `previous_kind` : type remplacé par cette confirmation, remis en place si l'appareil est retiré.
CREATE TABLE game_location_confirmations (
    game_id       INTEGER NOT NULL,
    pattern       TEXT NOT NULL,
    confirmer     TEXT NOT NULL,
    previous_kind TEXT,
    PRIMARY KEY (game_id, pattern, confirmer),
    FOREIGN KEY (game_id, pattern) REFERENCES game_locations (game_id, pattern) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX game_location_confirmations_by_confirmer ON game_location_confirmations (confirmer);
