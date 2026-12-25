CREATE TABLE IF NOT EXISTS retention (
    subject TEXT PRIMARY KEY,
    age INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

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
