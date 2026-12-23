CREATE TABLE IF NOT EXISTS telemetry_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT,
    received BLOB NOT NULL,
    first_measurement BLOB,
    last_measurement BLOB,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS telemetry_batches_measurement
    ON telemetry_batches (signal, first_measurement, last_measurement);

CREATE INDEX IF NOT EXISTS telemetry_batches_received
    ON telemetry_batches (received, sequence);

CREATE TABLE IF NOT EXISTS alert_state (
    identity TEXT PRIMARY KEY,
    through BLOB NOT NULL,
    firing INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS alert_notifications (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    identity TEXT NOT NULL,
    delivery TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    payload TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS alert_notifications_pending
    ON alert_notifications (identity, sequence);
