CREATE TABLE IF NOT EXISTS telemetry_retention (
    signal TEXT PRIMARY KEY,
    age INTEGER NOT NULL DEFAULT (7 * 24 * 3600 * 1000000000),
    batches INTEGER NOT NULL DEFAULT 20000,
    bytes INTEGER NOT NULL DEFAULT (512 * 1024 * 1024),
    held_batches INTEGER NOT NULL DEFAULT 0,
    held_bytes INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_batch (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL REFERENCES telemetry_retention,
    identity TEXT,
    received INTEGER NOT NULL,
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    bytes INTEGER NOT NULL GENERATED ALWAYS AS (octet_length(payload)) STORED,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_batch_signal
    ON telemetry_batch (signal);

CREATE INDEX IF NOT EXISTS telemetry_batch_received
    ON telemetry_batch (signal, received);

CREATE TRIGGER IF NOT EXISTS telemetry_batch_stored AFTER INSERT ON telemetry_batch
BEGIN
    UPDATE telemetry_retention SET held_batches = held_batches + 1, held_bytes = held_bytes + NEW.bytes WHERE signal = NEW.signal;
END;

CREATE TRIGGER IF NOT EXISTS telemetry_batch_evicted AFTER DELETE ON telemetry_batch
BEGIN
    UPDATE telemetry_retention SET held_batches = held_batches - 1, held_bytes = held_bytes - OLD.bytes WHERE signal = OLD.signal;
    DELETE FROM telemetry_export WHERE batch = OLD.sequence AND settled IS NOT NULL;
END;

CREATE TABLE IF NOT EXISTS telemetry_export (
    batch INTEGER NOT NULL,
    destination TEXT NOT NULL,
    signal TEXT NOT NULL,
    settled INTEGER,
    PRIMARY KEY (batch, destination)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS telemetry_export_pending
    ON telemetry_export (destination, signal, batch) WHERE settled IS NULL;

CREATE TABLE IF NOT EXISTS telemetry_resource (
    id INTEGER PRIMARY KEY,
    attributes TEXT NOT NULL UNIQUE,
    namespace TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.namespace', '')),
    environment TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'deployment.environment.name', '')),
    service TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.name', '')),
    host TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'host.name', '')),
    deployment TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'deployment.id', '')),
    version TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.version', ''))
) STRICT;

CREATE TABLE IF NOT EXISTS telemetry_record (
    id INTEGER PRIMARY KEY,
    batch INTEGER NOT NULL REFERENCES telemetry_batch ON DELETE CASCADE,
    position INTEGER NOT NULL,
    resource INTEGER NOT NULL REFERENCES telemetry_resource,
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    trace TEXT,
    severity INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_record_batch
    ON telemetry_record (batch, position);

CREATE INDEX IF NOT EXISTS telemetry_record_resource
    ON telemetry_record (resource);

CREATE INDEX IF NOT EXISTS telemetry_record_trace
    ON telemetry_record (trace) WHERE trace IS NOT NULL;

CREATE VIRTUAL TABLE IF NOT EXISTS telemetry_text
    USING fts5 (body, content = '', contentless_delete = 1);

CREATE TRIGGER IF NOT EXISTS telemetry_record_evicted AFTER DELETE ON telemetry_record
BEGIN
    DELETE FROM telemetry_text WHERE rowid = OLD.id AND OLD.severity IS NOT NULL;
    DELETE FROM telemetry_resource WHERE id = OLD.resource AND NOT EXISTS (SELECT 1 FROM telemetry_record WHERE resource = OLD.resource);
END;

CREATE TABLE IF NOT EXISTS telemetry_request (
    record INTEGER PRIMARY KEY REFERENCES telemetry_record ON DELETE CASCADE,
    span TEXT,
    ended INTEGER NOT NULL,
    kind TEXT NOT NULL,
    route TEXT,
    method TEXT,
    duration INTEGER NOT NULL,
    failed INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_request_ended
    ON telemetry_request (ended);

CREATE TABLE IF NOT EXISTS telemetry_error (
    id INTEGER PRIMARY KEY,
    record INTEGER NOT NULL REFERENCES telemetry_record ON DELETE CASCADE,
    event INTEGER,
    span TEXT,
    at INTEGER NOT NULL,
    kind TEXT,
    function TEXT,
    file TEXT,
    frame TEXT,
    message TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_error_record
    ON telemetry_error (record);

CREATE INDEX IF NOT EXISTS telemetry_error_at
    ON telemetry_error (at);

CREATE TABLE IF NOT EXISTS telemetry_series (
    id INTEGER PRIMARY KEY,
    resource INTEGER NOT NULL REFERENCES telemetry_resource ON DELETE CASCADE,
    name TEXT NOT NULL,
    unit TEXT NOT NULL,
    instrument TEXT NOT NULL,
    attributes TEXT NOT NULL,
    UNIQUE (resource, name, attributes, unit, instrument)
) STRICT;

CREATE TABLE IF NOT EXISTS telemetry_point (
    series INTEGER NOT NULL REFERENCES telemetry_series ON DELETE CASCADE,
    at INTEGER NOT NULL,
    batch INTEGER NOT NULL REFERENCES telemetry_batch ON DELETE CASCADE,
    position INTEGER NOT NULL,
    value REAL,
    PRIMARY KEY (series, at, batch, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS telemetry_point_batch
    ON telemetry_point (batch, position);

CREATE TRIGGER IF NOT EXISTS telemetry_point_evicted AFTER DELETE ON telemetry_point
WHEN NOT EXISTS (SELECT 1 FROM telemetry_point WHERE series = OLD.series)
BEGIN
    DELETE FROM telemetry_series WHERE id = OLD.series;
END;
