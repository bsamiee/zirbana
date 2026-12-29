CREATE TABLE IF NOT EXISTS monitoring_delivery (
    sequence INTEGER PRIMARY KEY,
    occurrence TEXT NOT NULL REFERENCES monitoring_occurrence (occurrence) ON DELETE CASCADE,
    receiver TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    firing INTEGER NOT NULL,
    notification TEXT NOT NULL,
    delivery TEXT GENERATED ALWAYS AS (notification ->> 'delivery') STORED UNIQUE,
    identity TEXT GENERATED ALWAYS AS (notification -> 'alert') STORED,
    definition TEXT GENERATED ALWAYS AS (identity ->> 'definition') STORED,
    available INTEGER NOT NULL,
    updated INTEGER,
    lease INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    completed_parts INTEGER NOT NULL DEFAULT 0,
    uncertain_part INTEGER,
    uncertain INTEGER NOT NULL DEFAULT FALSE,
    mute_firing INTEGER NOT NULL DEFAULT FALSE,
    throttled INTEGER NOT NULL DEFAULT FALSE,
    accepted INTEGER,
    refused INTEGER,
    provider TEXT,
    suppressed INTEGER,
    failure TEXT,
    pending INTEGER GENERATED ALWAYS AS (accepted IS NULL AND refused IS NULL AND suppressed IS NULL) VIRTUAL,
    UNIQUE (occurrence, receiver, endpoint, firing)
) STRICT;

CREATE INDEX IF NOT EXISTS monitoring_delivery_due
    ON monitoring_delivery (receiver, endpoint, available, sequence)
    WHERE pending;

CREATE INDEX IF NOT EXISTS monitoring_delivery_order
    ON monitoring_delivery (receiver, endpoint, identity, sequence)
    WHERE pending;

CREATE INDEX IF NOT EXISTS monitoring_delivery_throttled
    ON monitoring_delivery (receiver, endpoint, available)
    WHERE pending AND throttled;

CREATE INDEX IF NOT EXISTS monitoring_delivery_accepted
    ON monitoring_delivery (identity)
    WHERE firing AND accepted IS NOT NULL;

CREATE TABLE IF NOT EXISTS monitoring_attempt (
    sequence INTEGER NOT NULL REFERENCES monitoring_delivery (sequence) ON DELETE CASCADE,
    attempt INTEGER NOT NULL,
    started INTEGER NOT NULL,
    finished INTEGER,
    completed_parts INTEGER NOT NULL DEFAULT 0,
    uncertain_part INTEGER,
    resent_part INTEGER,
    provider TEXT,
    failure TEXT,
    uncertain INTEGER NOT NULL DEFAULT TRUE,
    retry_at INTEGER,
    PRIMARY KEY (sequence, attempt)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS monitoring_attempt_started
AFTER UPDATE OF attempts ON monitoring_delivery WHEN NEW.lease IS NOT NULL
BEGIN
    INSERT INTO monitoring_attempt (sequence, attempt, started, completed_parts, uncertain_part)
    VALUES (NEW.sequence, NEW.attempts, NEW.updated, NEW.completed_parts, NEW.uncertain_part);
END;

CREATE TRIGGER IF NOT EXISTS monitoring_attempt_advanced
AFTER UPDATE OF completed_parts ON monitoring_delivery WHEN NEW.lease IS NOT NULL
BEGIN
    UPDATE monitoring_attempt SET completed_parts = NEW.completed_parts, uncertain_part = NEW.uncertain_part,
        resent_part = CASE WHEN OLD.completed_parts = NEW.completed_parts THEN NEW.uncertain_part ELSE resent_part END
    WHERE sequence = NEW.sequence AND attempt = NEW.attempts;
END;

CREATE TRIGGER IF NOT EXISTS monitoring_attempt_finished
AFTER UPDATE OF failure ON monitoring_delivery WHEN NEW.lease IS NULL
BEGIN
    UPDATE monitoring_attempt SET finished = NEW.updated, provider = NEW.provider, failure = NEW.failure,
        completed_parts = NEW.completed_parts, uncertain_part = CASE WHEN NEW.uncertain THEN NEW.uncertain_part END,
        uncertain = NEW.uncertain, retry_at = CASE WHEN NEW.pending THEN NEW.available END
    WHERE sequence = NEW.sequence AND attempt = NEW.attempts;
END;

CREATE VIEW IF NOT EXISTS monitoring_suppression AS
    SELECT occurrence, acknowledged AS began, NULL AS ended
    FROM monitoring_occurrence WHERE acknowledged IS NOT NULL
    UNION ALL
    SELECT occurrence, created AS began, until AS ended
    FROM monitoring_occurrence
    JOIN monitoring_silence ON (definition = '' OR identity ->> 'definition' = definition OR substr(identity ->> 'definition', 1, length(definition) + 1) = definition || '/')
        AND (rule IS NULL OR identity ->> 'rule' = rule)
        AND NOT EXISTS (SELECT key, value FROM json_each(subject) EXCEPT SELECT key, value FROM json_each(identity, '$.subject'));

CREATE VIEW IF NOT EXISTS monitoring_firing_suppression AS
    SELECT firing.sequence, muted.began, muted.ended
    FROM monitoring_delivery AS firing
    LEFT JOIN monitoring_delivery AS recovery ON recovery.occurrence = firing.occurrence AND recovery.receiver = firing.receiver
        AND recovery.endpoint = firing.endpoint AND NOT recovery.firing
    LEFT JOIN monitoring_suppression AS muted ON recovery.sequence IS NULL AND muted.occurrence = firing.occurrence
    WHERE firing.firing AND (recovery.mute_firing OR muted.began IS NOT NULL);
