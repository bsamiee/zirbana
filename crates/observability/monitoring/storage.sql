CREATE TABLE IF NOT EXISTS monitoring_probe (
    id INTEGER PRIMARY KEY,
    subject TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE IF NOT EXISTS monitoring_check (
    probe INTEGER NOT NULL REFERENCES monitoring_probe,
    started INTEGER NOT NULL,
    elapsed INTEGER NOT NULL,
    failure TEXT,
    certificate_expires INTEGER,
    PRIMARY KEY (probe, started)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_alert (
    identity TEXT PRIMARY KEY,
    definition TEXT NOT NULL,
    firing INTEGER NOT NULL,
    since INTEGER NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS monitoring_alert_acknowledged AFTER UPDATE OF settled ON delivery WHEN NEW.topic = 'alerts'
BEGIN
    DELETE FROM delivery WHERE (topic, destination, item -> 'alert') = (NEW.topic, NEW.destination, NEW.item -> 'alert')
        AND (sequence < NEW.sequence OR sequence = NEW.sequence AND NOT NEW.item ->> 'firing');
END;
