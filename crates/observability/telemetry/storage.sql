INSERT OR IGNORE INTO retention SELECT column1, 7 * 24 * 3600 * 1000000000 FROM (VALUES ('metrics'), ('logs'), ('traces'));

CREATE TABLE IF NOT EXISTS telemetry_batch (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT,
    received INTEGER NOT NULL,
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_batch_received
    ON telemetry_batch (signal, received);

CREATE INDEX IF NOT EXISTS telemetry_batch_period
    ON telemetry_batch (last, first, signal, received);

CREATE TABLE IF NOT EXISTS telemetry_destination (
    name TEXT PRIMARY KEY,
    named INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_exception (
    id INTEGER PRIMARY KEY,
    identity TEXT NOT NULL UNIQUE,
    kind TEXT GENERATED ALWAYS AS (identity ->> '$[3].kind'),
    function TEXT GENERATED ALWAYS AS (identity ->> '$[3].function'),
    file TEXT GENERATED ALWAYS AS (identity ->> '$[3].file'),
    frame TEXT GENERATED ALWAYS AS (identity ->> '$[3].frame'),
    first INTEGER NOT NULL,
    deployment TEXT
) STRICT;

CREATE TRIGGER IF NOT EXISTS telemetry_batch_evicted AFTER DELETE ON telemetry_batch
BEGIN
    DELETE FROM delivery WHERE topic = 'telemetry' AND item = json_array(OLD.signal, OLD.sequence);
END;
