CREATE TABLE IF NOT EXISTS telemetry_resource (
    id INTEGER PRIMARY KEY,
    attributes TEXT NOT NULL UNIQUE,
    namespace TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.namespace', '')),
    environment TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'deployment.environment.name', '')),
    checkout TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'zirbana.checkout', '')),
    session TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'session.id', '')),
    service TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.name', '')),
    process TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'zirbana.process', '')),
    container TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'container.name', '')),
    instance TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.instance.id', '')),
    host TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'host.name', '')),
    version TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'service.version', '')),
    deployment TEXT GENERATED ALWAYS AS (nullif(attributes ->> 'deployment.id', ''))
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

CREATE TABLE IF NOT EXISTS telemetry_usage (
    signal TEXT PRIMARY KEY,
    bytes INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS telemetry_accounted AFTER INSERT ON telemetry_source WHEN NEW.position = 0
BEGIN
    INSERT INTO telemetry_usage (signal, bytes) SELECT signal, length(payload) FROM telemetry_batch WHERE sequence = NEW.batch
    ON CONFLICT (signal) DO UPDATE SET bytes = bytes + excluded.bytes;
END;

CREATE VIRTUAL TABLE IF NOT EXISTS telemetry_text
    USING fts5 (text, keys, content = '', contentless_delete = 1);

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
    server TEXT,
    method TEXT,
    failed INTEGER,
    histogram BLOB
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_record_span
    ON telemetry_record (trace, span, first) WHERE trace IS NOT NULL;

CREATE INDEX IF NOT EXISTS telemetry_record_trace
    ON telemetry_record (last, trace) WHERE trace IS NOT NULL;

CREATE INDEX IF NOT EXISTS telemetry_record_request
    ON telemetry_record (last) WHERE kind IS NOT NULL;

CREATE INDEX IF NOT EXISTS telemetry_record_histogram
    ON telemetry_record (first) WHERE histogram IS NOT NULL;

CREATE VIEW IF NOT EXISTS telemetry_observation AS
SELECT record.id, record.batch, record.resource, record.first, record.last, record.trace, record.span, record.severity, record.kind, record.method, record.failed, record.histogram,
       batch.received, origin.attributes, origin.namespace, origin.environment, origin.checkout, origin.session, origin.service, origin.process, origin.container, origin.instance,
       origin.host, origin.version, origin.deployment, coalesce(record.route, origin.attributes ->> 'http.route') AS path,
       coalesce(record.server, origin.attributes ->> 'server.address') || coalesce(record.route, origin.attributes ->> 'http.route') AS address
FROM telemetry_record AS record JOIN telemetry_batch AS batch ON batch.sequence = record.batch JOIN telemetry_resource AS origin ON origin.id = record.resource;

CREATE VIEW IF NOT EXISTS telemetry_latest AS
SELECT * FROM telemetry_observation AS latest
WHERE span IS NULL OR NOT EXISTS (
    SELECT 1 FROM telemetry_observation AS other
    WHERE (other.first, other.trace, other.span) = (latest.first, latest.trace, latest.span)
        AND (other.namespace, other.environment, other.checkout) IS (latest.namespace, latest.environment, latest.checkout)
        AND (other.received, other.id) > (latest.received, latest.id)
);

CREATE TABLE IF NOT EXISTS telemetry_error (
    id INTEGER PRIMARY KEY,
    record INTEGER NOT NULL,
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
    UPDATE telemetry_usage SET bytes = bytes - length(OLD.payload) WHERE signal = OLD.signal;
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
