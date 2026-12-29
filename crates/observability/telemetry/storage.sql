INSERT OR IGNORE INTO retention SELECT column1, 7 * 24 * 3600 * 1000000000 FROM (VALUES ('metrics'), ('logs'), ('traces'));

CREATE TABLE IF NOT EXISTS telemetry_limit (
    signal TEXT PRIMARY KEY,
    bytes INTEGER,
    backlog INTEGER,
    capacity INTEGER GENERATED ALWAYS AS (coalesce(backlog, 256 << 20))
) STRICT, WITHOUT ROWID;

INSERT OR IGNORE INTO telemetry_limit (signal) VALUES ('metrics'), ('logs'), ('traces');

CREATE TABLE IF NOT EXISTS telemetry_checkpoint (
    source TEXT PRIMARY KEY,
    position TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_replica (
    destination TEXT PRIMARY KEY,
    target TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_batch (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT,
    origin INTEGER,
    received INTEGER NOT NULL,
    refreshed INTEGER,
    retention_start INTEGER GENERATED ALWAYS AS (coalesce(refreshed, received)),
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_batch_received
    ON telemetry_batch (signal, retention_start);

CREATE INDEX IF NOT EXISTS telemetry_batch_period
    ON telemetry_batch (last, first, signal, received);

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

CREATE TABLE IF NOT EXISTS telemetry_delivery (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    batch INTEGER NOT NULL,
    signal TEXT NOT NULL,
    destination TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    replica INTEGER,
    history INTEGER NOT NULL DEFAULT FALSE,
    outcome TEXT,
    UNIQUE (batch, destination, replica)
) STRICT;

UPDATE telemetry_delivery SET replica = history OR destination IN (SELECT destination FROM telemetry_replica) WHERE replica IS NULL;

CREATE INDEX IF NOT EXISTS telemetry_delivery_pending
    ON telemetry_delivery (destination, signal, sequence) WHERE outcome IS NULL;

CREATE TABLE IF NOT EXISTS telemetry_queue (
    destination TEXT NOT NULL,
    signal TEXT NOT NULL,
    pending INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    dropped INTEGER NOT NULL DEFAULT 0,
    refused INTEGER NOT NULL DEFAULT 0,
    attempted INTEGER,
    available INTEGER,
    owner TEXT,
    failure TEXT,
    PRIMARY KEY (destination, signal)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS telemetry_queue_bytes
    ON telemetry_queue (signal, bytes);

INSERT INTO telemetry_queue (destination, signal, pending, bytes, dropped, refused)
SELECT destination, signal, count(*) FILTER (WHERE outcome IS NULL), coalesce(sum(bytes) FILTER (WHERE outcome IS NULL), 0),
       count(*) FILTER (WHERE outcome = 'dropped'), count(*) FILTER (WHERE outcome = 'refused')
FROM (SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM telemetry_queue)) CROSS JOIN telemetry_delivery
GROUP BY destination, signal;

CREATE TRIGGER IF NOT EXISTS telemetry_superseded BEFORE INSERT ON telemetry_delivery WHEN NEW.replica AND NOT NEW.history
BEGIN
    UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE batch = NEW.batch AND destination = NEW.destination AND history AND outcome IS NULL;
    DELETE FROM telemetry_delivery WHERE batch = NEW.batch AND destination = NEW.destination AND history;
END;

CREATE TRIGGER IF NOT EXISTS telemetry_enqueued AFTER INSERT ON telemetry_delivery
BEGIN
    INSERT INTO telemetry_queue (destination, signal, pending, bytes, dropped)
    VALUES (NEW.destination, NEW.signal, NEW.outcome IS NULL, iif(NEW.outcome IS NULL, NEW.bytes, 0), NEW.outcome IS 'dropped')
    ON CONFLICT (destination, signal) DO UPDATE SET pending = pending + excluded.pending, bytes = bytes + excluded.bytes, dropped = dropped + excluded.dropped;
END;

CREATE TRIGGER IF NOT EXISTS telemetry_settled AFTER UPDATE OF outcome ON telemetry_delivery WHEN OLD.outcome IS NULL AND NEW.outcome IS NOT NULL
BEGIN
    UPDATE telemetry_queue SET pending = pending - 1, bytes = bytes - NEW.bytes,
        dropped = dropped + (NEW.outcome = 'dropped'), refused = refused + (NEW.outcome = 'refused')
    WHERE destination = NEW.destination AND signal = NEW.signal;
END;

CREATE TRIGGER IF NOT EXISTS telemetry_batch_evicted AFTER DELETE ON telemetry_batch
BEGIN
    UPDATE telemetry_delivery SET outcome = 'dropped' WHERE batch = OLD.sequence AND outcome IS NULL;
    DELETE FROM telemetry_delivery WHERE batch = OLD.sequence;
END;
