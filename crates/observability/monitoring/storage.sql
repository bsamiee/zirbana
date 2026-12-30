INSERT OR IGNORE INTO retention (subject, age) VALUES ('checks', 90 * 24 * 3600 * 1000000000), ('alerts', 90 * 24 * 3600 * 1000000000);

-- --- [CHECKS]

CREATE TABLE IF NOT EXISTS monitoring_probe (
    id INTEGER PRIMARY KEY,
    subject TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE IF NOT EXISTS monitoring_check (
    probe INTEGER NOT NULL REFERENCES monitoring_probe,
    started INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    failed INTEGER NOT NULL,
    failure TEXT,
    imported INTEGER NOT NULL,
    PRIMARY KEY (probe, started)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS monitoring_check_own ON monitoring_check (probe, started) WHERE NOT imported;

-- --- [EVALUATIONS]

CREATE TABLE IF NOT EXISTS monitoring_evaluation (
    definition TEXT PRIMARY KEY,
    through INTEGER NOT NULL,
    continued INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_series (
    definition TEXT NOT NULL,
    rule TEXT NOT NULL,
    subject TEXT NOT NULL,
    through INTEGER NOT NULL,
    latest TEXT NOT NULL,
    PRIMARY KEY (definition, rule, subject)
) STRICT, WITHOUT ROWID;

-- --- [OCCURRENCES]

CREATE TABLE IF NOT EXISTS monitoring_occurrence (
    occurrence TEXT PRIMARY KEY,
    opened INTEGER NOT NULL,
    through INTEGER NOT NULL,
    transition TEXT NOT NULL,
    record TEXT NOT NULL,
    definition TEXT GENERATED ALWAYS AS (record ->> '$.alert.definition') VIRTUAL,
    rule TEXT GENERATED ALWAYS AS (record ->> '$.alert.rule') VIRTUAL,
    subject TEXT GENERATED ALWAYS AS (record -> '$.alert.subject') VIRTUAL,
    open INTEGER GENERATED ALWAYS AS (record ->> '$.state' <> 'clear') VIRTUAL
) STRICT;

CREATE INDEX IF NOT EXISTS monitoring_occurrence_open ON monitoring_occurrence (definition, rule, subject) WHERE open;
CREATE INDEX IF NOT EXISTS monitoring_occurrence_alert ON monitoring_occurrence (definition, rule, subject);
CREATE INDEX IF NOT EXISTS monitoring_occurrence_history ON monitoring_occurrence (through DESC, occurrence);

CREATE TABLE IF NOT EXISTS monitoring_queue (
    occurrence TEXT NOT NULL REFERENCES monitoring_occurrence ON DELETE CASCADE,
    receiver TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    due INTEGER NOT NULL,
    PRIMARY KEY (occurrence, receiver, endpoint)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS monitoring_queue_due ON monitoring_queue (receiver, endpoint, due);

CREATE TABLE IF NOT EXISTS monitoring_throttle (
    receiver TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    until INTEGER NOT NULL,
    PRIMARY KEY (receiver, endpoint)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_silence (
    silence TEXT PRIMARY KEY,
    until INTEGER NOT NULL,
    record TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- --- [PEERS]

CREATE TABLE IF NOT EXISTS monitoring_exchange (
    store TEXT PRIMARY KEY,
    position INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_publication (
    subject TEXT PRIMARY KEY,
    transition TEXT NOT NULL,
    at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
