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

CREATE TRIGGER IF NOT EXISTS telemetry_batch_evicted AFTER DELETE ON telemetry_batch
BEGIN
    DELETE FROM delivery WHERE topic = 'telemetry' AND item = json_array(OLD.signal, OLD.sequence);
END;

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
    span TEXT,
    severity INTEGER,
    kind TEXT,
    route TEXT,
    method TEXT,
    failed INTEGER,
    metric TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_record_batch
    ON telemetry_record (batch, position);

CREATE INDEX IF NOT EXISTS telemetry_record_resource
    ON telemetry_record (resource);

CREATE INDEX IF NOT EXISTS telemetry_record_trace
    ON telemetry_record (trace, span) WHERE trace IS NOT NULL;

CREATE INDEX IF NOT EXISTS telemetry_record_request
    ON telemetry_record (last) WHERE kind IS NOT NULL;

CREATE VIEW IF NOT EXISTS telemetry_latest AS
SELECT * FROM telemetry_record AS record
WHERE NOT EXISTS (SELECT 1 FROM telemetry_record AS later WHERE (later.trace, later.span) = (record.trace, record.span) AND later.id > record.id);

CREATE VIRTUAL TABLE IF NOT EXISTS telemetry_text
    USING fts5 (body, content = '', contentless_delete = 1);

CREATE TABLE IF NOT EXISTS telemetry_error (
    id INTEGER PRIMARY KEY,
    record INTEGER NOT NULL REFERENCES telemetry_record ON DELETE CASCADE,
    event INTEGER,
    at INTEGER NOT NULL,
    identity TEXT,
    message TEXT,
    kind TEXT GENERATED ALWAYS AS (identity ->> 3),
    function TEXT GENERATED ALWAYS AS (identity ->> 4),
    file TEXT GENERATED ALWAYS AS (identity ->> 5),
    frame TEXT GENERATED ALWAYS AS (identity ->> 6)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_error_record
    ON telemetry_error (record);

CREATE INDEX IF NOT EXISTS telemetry_error_at
    ON telemetry_error (at);

CREATE INDEX IF NOT EXISTS telemetry_error_identity
    ON telemetry_error (identity, at) WHERE identity IS NOT NULL;

CREATE TRIGGER IF NOT EXISTS telemetry_record_evicted AFTER DELETE ON telemetry_record
BEGIN
    DELETE FROM telemetry_text WHERE rowid = OLD.id AND OLD.severity IS NOT NULL;
    DELETE FROM telemetry_resource WHERE id = OLD.resource AND NOT EXISTS (SELECT 1 FROM telemetry_record WHERE resource = OLD.resource);
END;
