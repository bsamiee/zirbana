INSERT OR IGNORE INTO retention (subject, age) SELECT column1, 7 * 24 * 3600 * 1000000000 FROM (VALUES ('metrics'), ('logs'), ('traces'));

CREATE TABLE IF NOT EXISTS telemetry_store (
    identity TEXT PRIMARY KEY
) STRICT, WITHOUT ROWID;

INSERT INTO telemetry_store SELECT lower(hex(randomblob(16))) WHERE NOT EXISTS (SELECT 1 FROM telemetry_store);

CREATE TABLE IF NOT EXISTS telemetry_checkpoint (
    source TEXT PRIMARY KEY,
    position TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- --- [BATCHES]

CREATE TABLE IF NOT EXISTS telemetry_batch (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT NOT NULL,
    recorded INTEGER NOT NULL,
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
    kind TEXT GENERATED ALWAYS AS (identity ->> '$[1].kind'),
    function TEXT GENERATED ALWAYS AS (identity ->> '$[1].function'),
    file TEXT GENERATED ALWAYS AS (identity ->> '$[1].file'),
    frame TEXT GENERATED ALWAYS AS (identity ->> '$[1].frame'),
    first INTEGER NOT NULL,
    deployment TEXT
) STRICT;

-- --- [DELIVERIES]

CREATE TABLE IF NOT EXISTS telemetry_destination (
    name TEXT NOT NULL,
    signal TEXT NOT NULL,
    endpoint TEXT,
    position INTEGER,
    store TEXT,
    history INTEGER,
    dropped INTEGER NOT NULL DEFAULT 0,
    refused INTEGER NOT NULL DEFAULT 0,
    attempted INTEGER,
    available INTEGER,
    owner TEXT,
    failure TEXT,
    PRIMARY KEY (name, signal)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_delivery (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    batch INTEGER NOT NULL,
    destination TEXT NOT NULL,
    signal TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    outcome TEXT,
    store TEXT,
    UNIQUE (batch, destination)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_delivery_pending
    ON telemetry_delivery (destination, signal, sequence, bytes) WHERE outcome IS NULL;

CREATE VIEW IF NOT EXISTS telemetry_owed AS
SELECT destination, signal, batch, FALSE AS is_history FROM telemetry_delivery WHERE outcome IS NULL
UNION ALL
SELECT target.name, target.signal, batch.sequence, TRUE
FROM telemetry_destination AS target CROSS JOIN telemetry_batch AS batch ON batch.signal = target.signal AND batch.sequence < target.history
WHERE NOT EXISTS (
    SELECT 1 FROM telemetry_delivery AS known
    WHERE known.batch = batch.sequence AND (known.store = target.store OR (known.destination = target.name AND ifnull(known.outcome, 'refused') = 'refused'))
);

CREATE VIEW IF NOT EXISTS telemetry_sendable AS
SELECT own.destination, own.signal, own.sequence, own.batch, EXISTS (
    SELECT 1 FROM telemetry_delivery AS other LEFT JOIN telemetry_destination AS taker ON (taker.name, taker.signal) = (other.destination, other.signal)
    WHERE other.batch = own.batch AND other.destination <> own.destination AND (
        other.outcome = 'relayed' OR (target.endpoint IS NOT NULL AND (other.outcome = 'accepted' OR (taker.name IS NOT NULL AND taker.endpoint IS NULL)))
    )
) AS is_copy
FROM telemetry_delivery AS own CROSS JOIN telemetry_destination AS target ON (target.name, target.signal) = (own.destination, own.signal)
WHERE own.outcome IS NULL AND (is_copy OR NOT EXISTS (
    SELECT 1 FROM telemetry_delivery AS earlier CROSS JOIN telemetry_destination AS store ON (store.name, store.signal) = (earlier.destination, earlier.signal)
    WHERE earlier.batch = own.batch AND earlier.outcome IS NULL AND store.endpoint IS NOT NULL AND store.failure IS NULL
        AND (store.position < target.position OR target.failure IS NOT NULL)
));

CREATE TRIGGER IF NOT EXISTS telemetry_overflowed AFTER UPDATE OF outcome ON telemetry_delivery WHEN NEW.outcome = 'dropped'
BEGIN
    UPDATE telemetry_destination SET dropped = dropped + (history IS NULL), history = max(history, NEW.batch + 1) WHERE (name, signal) = (NEW.destination, NEW.signal);
END;

CREATE TRIGGER IF NOT EXISTS telemetry_destination_ended AFTER DELETE ON telemetry_destination
BEGIN
    DELETE FROM telemetry_delivery WHERE (destination, signal) = (OLD.name, OLD.signal) AND outcome IS NULL;
END;

CREATE TRIGGER IF NOT EXISTS telemetry_batch_evicted AFTER DELETE ON telemetry_batch
BEGIN
    UPDATE telemetry_destination SET dropped = dropped + 1
    WHERE (name, signal) IN (SELECT destination, signal FROM telemetry_delivery WHERE batch = OLD.sequence AND outcome IS NULL);
    DELETE FROM telemetry_delivery WHERE batch = OLD.sequence;
END;
