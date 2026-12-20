CREATE TABLE IF NOT EXISTS observations (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    signal TEXT NOT NULL,
    identity TEXT,
    received BLOB NOT NULL,
    first_measurement BLOB,
    last_measurement BLOB,
    payload BLOB NOT NULL,
    UNIQUE (signal, identity)
) STRICT;

CREATE INDEX IF NOT EXISTS observations_measurement
    ON observations (signal, first_measurement, last_measurement);
