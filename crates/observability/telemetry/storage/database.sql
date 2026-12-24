CREATE TABLE IF NOT EXISTS retention AS
SELECT column1 AS subject, column2 * 24 * 3600 * 1000000000 AS age FROM (VALUES ('metrics', 7), ('logs', 7), ('traces', 7), ('checks', 90));

CREATE TABLE IF NOT EXISTS delivery (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    topic TEXT NOT NULL,
    destination TEXT NOT NULL,
    item TEXT NOT NULL,
    settled INTEGER NOT NULL DEFAULT FALSE,
    UNIQUE (topic, item, destination)
) STRICT;

CREATE INDEX IF NOT EXISTS delivery_pending
    ON delivery (topic, destination, sequence) WHERE NOT settled;
