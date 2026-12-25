CREATE TABLE IF NOT EXISTS retention (
    subject TEXT PRIMARY KEY,
    age INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

INSERT OR IGNORE INTO retention
SELECT column1, column2 * 24 * 3600 * 1000000000 FROM (VALUES ('metrics', 7), ('logs', 7), ('traces', 7), ('checks', 90));

CREATE TABLE IF NOT EXISTS delivery (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    topic TEXT NOT NULL,
    destination TEXT NOT NULL,
    item TEXT NOT NULL,
    settled INTEGER NOT NULL DEFAULT FALSE,
    UNIQUE (topic, item, destination)
) STRICT;

CREATE INDEX IF NOT EXISTS delivery_destination
    ON delivery (topic, destination, sequence);
