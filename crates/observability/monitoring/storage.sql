INSERT OR IGNORE INTO retention VALUES ('checks', 90 * 24 * 3600 * 1000000000);

CREATE TABLE IF NOT EXISTS monitoring_probe (
    id INTEGER PRIMARY KEY,
    subject TEXT NOT NULL UNIQUE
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
    definition TEXT NOT NULL DEFAULT '',
    firing INTEGER NOT NULL,
    since INTEGER NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;
