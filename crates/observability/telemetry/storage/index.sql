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

CREATE TABLE IF NOT EXISTS telemetry_source (
    batch INTEGER NOT NULL,
    position INTEGER NOT NULL,
    resource INTEGER NOT NULL,
    severity INTEGER,
    PRIMARY KEY (batch, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS telemetry_source_resource
    ON telemetry_source (resource);

CREATE VIRTUAL TABLE IF NOT EXISTS telemetry_text
    USING fts5 (body, keys, content = '', contentless_delete = 1);

CREATE TABLE IF NOT EXISTS telemetry_record (
    id INTEGER PRIMARY KEY,
    batch INTEGER GENERATED ALWAYS AS (id >> 28),
    resource INTEGER NOT NULL,
    first INTEGER NOT NULL,
    last INTEGER NOT NULL,
    trace BLOB,
    span BLOB,
    severity INTEGER,
    kind TEXT,
    route TEXT,
    method TEXT,
    failed INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_record_span
    ON telemetry_record (first, trace, span) WHERE span IS NOT NULL;

CREATE INDEX IF NOT EXISTS telemetry_record_request
    ON telemetry_record (last) WHERE kind IS NOT NULL;

CREATE VIEW IF NOT EXISTS telemetry_latest AS
SELECT * FROM telemetry_record AS record
WHERE NOT EXISTS (SELECT 1 FROM telemetry_record AS later WHERE (later.first, later.trace, later.span) = (record.first, record.trace, record.span) AND later.id > record.id);

CREATE TABLE IF NOT EXISTS telemetry_error (
    id INTEGER PRIMARY KEY,
    record INTEGER NOT NULL,
    event INTEGER,
    at INTEGER NOT NULL,
    exception INTEGER,
    name TEXT,
    message TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_error_record
    ON telemetry_error (record);

CREATE INDEX IF NOT EXISTS telemetry_error_at
    ON telemetry_error (at);

CREATE INDEX IF NOT EXISTS telemetry_error_exception
    ON telemetry_error (exception, record);

CREATE TRIGGER IF NOT EXISTS telemetry_batch_forgotten AFTER DELETE ON telemetry_batch
BEGIN
    DELETE FROM telemetry_exception
    WHERE id IN (SELECT exception FROM telemetry_error WHERE record BETWEEN OLD.sequence << 28 AND (OLD.sequence + 1 << 28) - 1)
        AND NOT EXISTS (SELECT 1 FROM telemetry_error WHERE exception = telemetry_exception.id AND record NOT BETWEEN OLD.sequence << 28 AND (OLD.sequence + 1 << 28) - 1);
    DELETE FROM telemetry_error WHERE record BETWEEN OLD.sequence << 28 AND (OLD.sequence + 1 << 28) - 1;
    DELETE FROM telemetry_record WHERE id BETWEEN OLD.sequence << 28 AND (OLD.sequence + 1 << 28) - 1;
    DELETE FROM telemetry_text WHERE rowid BETWEEN OLD.sequence << 28 AND (OLD.sequence + 1 << 28) - 1;
    DELETE FROM telemetry_resource
    WHERE id IN (SELECT resource FROM telemetry_source WHERE batch = OLD.sequence)
        AND NOT EXISTS (SELECT 1 FROM telemetry_source WHERE resource = telemetry_resource.id AND batch <> OLD.sequence);
    DELETE FROM telemetry_source WHERE batch = OLD.sequence;
END;
