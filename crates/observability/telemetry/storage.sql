CREATE TABLE IF NOT EXISTS telemetry_batch (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT,
    received INTEGER NOT NULL,
    first_measurement INTEGER NOT NULL,
    last_measurement INTEGER NOT NULL,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_batch_measurement
    ON telemetry_batch (signal, first_measurement, last_measurement);

CREATE INDEX IF NOT EXISTS telemetry_batch_received
    ON telemetry_batch (received, sequence);

CREATE TABLE IF NOT EXISTS telemetry_resource (
    batch INTEGER NOT NULL REFERENCES telemetry_batch ON DELETE CASCADE,
    position INTEGER NOT NULL,
    namespace TEXT,
    environment TEXT,
    service TEXT,
    host TEXT,
    deployment TEXT,
    version TEXT,
    PRIMARY KEY (batch, position)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS telemetry_trace (
    trace TEXT NOT NULL,
    batch INTEGER NOT NULL REFERENCES telemetry_batch ON DELETE CASCADE,
    PRIMARY KEY (trace, batch) ON CONFLICT IGNORE
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS telemetry_trace_batch
    ON telemetry_trace (batch);

CREATE TABLE IF NOT EXISTS telemetry_request (
    batch INTEGER NOT NULL,
    resource INTEGER NOT NULL,
    trace TEXT,
    span TEXT,
    ended INTEGER NOT NULL,
    kind TEXT NOT NULL,
    route TEXT,
    method TEXT,
    duration_bucket INTEGER NOT NULL,
    failed INTEGER NOT NULL,
    UNIQUE (trace, span) ON CONFLICT REPLACE,
    FOREIGN KEY (batch, resource) REFERENCES telemetry_resource ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_request_resource
    ON telemetry_request (batch, resource);

CREATE INDEX IF NOT EXISTS telemetry_request_ended
    ON telemetry_request (ended);

CREATE TABLE IF NOT EXISTS telemetry_error (
    batch INTEGER NOT NULL,
    resource INTEGER NOT NULL,
    record INTEGER NOT NULL,
    event INTEGER,
    trace TEXT,
    span TEXT,
    at INTEGER NOT NULL,
    kind TEXT,
    function TEXT,
    file TEXT,
    frame TEXT,
    message TEXT,
    UNIQUE (trace, span, event) ON CONFLICT REPLACE,
    FOREIGN KEY (batch, resource) REFERENCES telemetry_resource ON DELETE CASCADE
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_error_resource
    ON telemetry_error (batch, resource);

CREATE INDEX IF NOT EXISTS telemetry_error_at
    ON telemetry_error (at);
