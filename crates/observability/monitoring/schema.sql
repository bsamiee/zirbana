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

CREATE TABLE IF NOT EXISTS monitoring_evaluation (
    definition TEXT PRIMARY KEY,
    through INTEGER NOT NULL,
    page_rule TEXT,
    finishing INTEGER NOT NULL DEFAULT FALSE
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_condition (
    identity TEXT PRIMARY KEY,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS monitoring_condition_definition ON monitoring_condition (identity ->> 'definition', identity ->> 'rule');

CREATE TABLE IF NOT EXISTS monitoring_occurrence (
    occurrence TEXT PRIMARY KEY,
    identity TEXT NOT NULL,
    severity TEXT NOT NULL,
    opened INTEGER NOT NULL,
    through INTEGER NOT NULL,
    firing INTEGER,
    recovered INTEGER,
    acknowledged INTEGER,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX IF NOT EXISTS monitoring_active_occurrence ON monitoring_occurrence (identity) WHERE recovered IS NULL;
CREATE INDEX IF NOT EXISTS monitoring_active_evaluation ON monitoring_occurrence (identity ->> 'definition', through) WHERE recovered IS NULL;
CREATE INDEX IF NOT EXISTS monitoring_occurrence_history ON monitoring_occurrence (through DESC, occurrence);

CREATE TABLE IF NOT EXISTS monitoring_silence (
    id TEXT PRIMARY KEY,
    definition TEXT NOT NULL,
    rule TEXT,
    subject TEXT NOT NULL,
    until INTEGER NOT NULL,
    created INTEGER NOT NULL,
    reason TEXT
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS monitoring_silence_expiry ON monitoring_silence (until);
