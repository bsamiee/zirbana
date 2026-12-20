CREATE TABLE IF NOT EXISTS objective_state (
    identity TEXT PRIMARY KEY,
    through BLOB NOT NULL,
    firing INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS objective_notifications (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    identity TEXT NOT NULL,
    delivery TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    payload TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS objective_notifications_pending
    ON objective_notifications (identity, sequence);
