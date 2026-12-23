CREATE TABLE IF NOT EXISTS alert_state (
    identity TEXT PRIMARY KEY,
    through INTEGER NOT NULL,
    firing INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS alert_notification (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    identity TEXT NOT NULL,
    delivery TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    payload TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS alert_notification_pending
    ON alert_notification (identity, sequence);
