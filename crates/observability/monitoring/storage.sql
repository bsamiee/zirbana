CREATE TABLE IF NOT EXISTS check_result (
    namespace TEXT NOT NULL,
    environment TEXT NOT NULL,
    name TEXT NOT NULL,
    location TEXT NOT NULL,
    started INTEGER NOT NULL,
    failure TEXT,
    PRIMARY KEY (namespace, environment, name, location, started)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS check_result_started
    ON check_result (started);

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
