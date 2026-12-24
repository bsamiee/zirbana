CREATE TABLE IF NOT EXISTS monitoring_retention (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    age INTEGER NOT NULL DEFAULT (90 * 24 * 3600 * 1000000000)
) STRICT;

CREATE TABLE IF NOT EXISTS monitoring_probe (
    id INTEGER PRIMARY KEY,
    namespace TEXT NOT NULL,
    environment TEXT NOT NULL,
    name TEXT NOT NULL,
    location TEXT NOT NULL,
    UNIQUE (namespace, environment, name, location)
) STRICT;

CREATE TABLE IF NOT EXISTS monitoring_check (
    probe INTEGER NOT NULL REFERENCES monitoring_probe,
    started INTEGER NOT NULL,
    elapsed INTEGER NOT NULL,
    failure TEXT,
    certificate_expires INTEGER,
    PRIMARY KEY (probe, started)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_alert (
    identity TEXT PRIMARY KEY,
    firing INTEGER NOT NULL,
    since INTEGER NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_notification (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    delivery TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    alert TEXT NOT NULL REFERENCES monitoring_alert,
    destination TEXT NOT NULL,
    firing INTEGER NOT NULL,
    since INTEGER NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL,
    acknowledged INTEGER NOT NULL DEFAULT FALSE
) STRICT;

CREATE INDEX IF NOT EXISTS monitoring_notification_receiver
    ON monitoring_notification (alert, destination, sequence);
