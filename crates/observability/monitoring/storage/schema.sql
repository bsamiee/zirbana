INSERT OR IGNORE INTO retention VALUES ('checks', 90 * 24 * 3600 * 1000000000), ('alerts', 90 * 24 * 3600 * 1000000000);

-- --- [CHECKS]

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

-- --- [ALERTS]

CREATE TABLE IF NOT EXISTS monitoring_evaluation (
    definition TEXT PRIMARY KEY,
    through INTEGER NOT NULL,
    continued INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_condition (
    definition TEXT NOT NULL,
    rule TEXT NOT NULL,
    subject TEXT NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL,
    PRIMARY KEY (definition, rule, subject)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS monitoring_occurrence (
    occurrence TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    definition TEXT NOT NULL,
    rule TEXT NOT NULL,
    subject TEXT NOT NULL,
    severity TEXT NOT NULL,
    state TEXT NOT NULL,
    opened INTEGER NOT NULL,
    through INTEGER NOT NULL,
    acknowledged INTEGER,
    evidence TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX IF NOT EXISTS monitoring_open_occurrence ON monitoring_occurrence (definition, rule, subject) WHERE state <> 'clear';
CREATE INDEX IF NOT EXISTS monitoring_occurrence_history ON monitoring_occurrence (through DESC, occurrence);

CREATE TABLE IF NOT EXISTS monitoring_silence (
    id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    definition TEXT NOT NULL,
    rule TEXT,
    subject TEXT NOT NULL,
    until INTEGER NOT NULL,
    created INTEGER NOT NULL,
    reason TEXT
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS monitoring_silence_expiry ON monitoring_silence (until);

CREATE VIEW IF NOT EXISTS monitoring_mute AS
    SELECT occurrence, CASE
        WHEN acknowledged IS NOT NULL OR (state = 'clear' AND silenced > through) THEN 9223372036854775807
        WHEN state <> 'clear' THEN silenced
    END AS until
    FROM (
        SELECT *, (
            SELECT max(until) FROM monitoring_silence AS silence
            WHERE (silence.definition = '' OR substr(alert.definition || '/', 1, length(silence.definition) + 1) = silence.definition || '/')
                AND ifnull(silence.rule = alert.rule, TRUE) AND (alert.state <> 'clear' OR silence.created <= alert.through)
                AND NOT EXISTS (SELECT key, value FROM json_each(silence.subject) EXCEPT SELECT key, value FROM json_each(alert.subject))
        ) AS silenced
        FROM monitoring_occurrence AS alert
    );

-- --- [DELIVERIES]

CREATE TABLE IF NOT EXISTS monitoring_delivery (
    sequence INTEGER PRIMARY KEY,
    delivery TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    receiver TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    occurrence TEXT NOT NULL REFERENCES monitoring_occurrence ON DELETE CASCADE,
    definition TEXT NOT NULL,
    rule TEXT NOT NULL,
    subject TEXT NOT NULL,
    severity TEXT NOT NULL,
    firing INTEGER NOT NULL,
    since INTEGER NOT NULL,
    through INTEGER NOT NULL,
    evidence TEXT NOT NULL,
    available INTEGER NOT NULL,
    throttled INTEGER NOT NULL DEFAULT FALSE,
    lease INTEGER CHECK (lease IS NULL OR outcome = 'pending'),
    attempts INTEGER NOT NULL DEFAULT 0,
    completed_parts INTEGER NOT NULL DEFAULT 0,
    uncertain_part INTEGER CHECK (uncertain_part = completed_parts + 1),
    updated INTEGER,
    outcome TEXT NOT NULL DEFAULT 'pending',
    receipt TEXT CHECK (receipt IS NOT NULL OR outcome <> 'accepted'),
    failure TEXT,
    pending INTEGER GENERATED ALWAYS AS (outcome = 'pending') VIRTUAL,
    heard INTEGER GENERATED ALWAYS AS (outcome IN ('pending', 'accepted') OR completed_parts > 0 OR uncertain_part IS NOT NULL) VIRTUAL,
    UNIQUE (occurrence, receiver, endpoint, firing)
) STRICT;

CREATE INDEX IF NOT EXISTS monitoring_delivery_due ON monitoring_delivery (receiver, endpoint, available, sequence) WHERE pending;
CREATE INDEX IF NOT EXISTS monitoring_delivery_order ON monitoring_delivery (receiver, endpoint, definition, rule, subject, sequence) WHERE pending;
CREATE INDEX IF NOT EXISTS monitoring_delivery_throttled ON monitoring_delivery (receiver, endpoint, available) WHERE pending AND throttled;
CREATE INDEX IF NOT EXISTS monitoring_delivery_accepted ON monitoring_delivery (definition, rule, subject) WHERE firing AND outcome = 'accepted';

CREATE VIEW IF NOT EXISTS monitoring_queue AS
    SELECT sequence, receiver, endpoint, definition, available, muted IS 9223372036854775807 AS suppressed,
        CASE WHEN muted IS 9223372036854775807 THEN ifnull(lease, through)
            ELSE max(available, ifnull(lease, available), ifnull(muted, available), ifnull(throttle, available)) END AS due
    FROM (
        SELECT *, (SELECT until FROM monitoring_mute AS mute WHERE next.firing AND mute.occurrence = next.occurrence) AS muted,
            (SELECT max(available) FROM monitoring_delivery AS other WHERE pending AND throttled AND (receiver, endpoint) = (next.receiver, next.endpoint)) AS throttle
        FROM monitoring_delivery AS next
        WHERE pending AND NOT EXISTS (
            SELECT 1 FROM monitoring_delivery AS earlier
            WHERE pending AND (receiver, endpoint, definition, rule, subject) = (next.receiver, next.endpoint, next.definition, next.rule, next.subject) AND sequence < next.sequence
        )
    );

CREATE VIEW IF NOT EXISTS monitoring_observation AS
    SELECT definition, rule, subject, NULL AS state, NULL AS severity, evidence, through, NULL AS routes FROM monitoring_condition;

-- --- [TRANSITIONS]

CREATE TRIGGER IF NOT EXISTS monitoring_check_recorded AFTER INSERT ON monitoring_check
BEGIN
    DELETE FROM monitoring_check
    WHERE probe IN (SELECT id FROM monitoring_probe) AND started < NEW.started - (SELECT age FROM retention WHERE subject = 'checks')
        AND NOT EXISTS (
            SELECT 1 FROM monitoring_occurrence AS alert JOIN monitoring_probe AS target ON alert.subject = target.subject
            WHERE target.id = probe AND state <> 'clear' AND opened <= started
        );
    DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
END;

CREATE TRIGGER IF NOT EXISTS monitoring_evaluated AFTER UPDATE ON monitoring_evaluation
BEGIN
    DELETE FROM monitoring_occurrence
    WHERE state = 'clear' AND through < NEW.through - (SELECT age FROM retention WHERE subject = 'alerts')
        AND NOT EXISTS (SELECT 1 FROM monitoring_delivery AS delivery WHERE delivery.occurrence = monitoring_occurrence.occurrence AND pending);
    DELETE FROM monitoring_silence WHERE until < NEW.through - (SELECT age FROM retention WHERE subject = 'alerts');
END;

CREATE TRIGGER IF NOT EXISTS monitoring_observed INSTEAD OF INSERT ON monitoring_observation
WHEN NOT EXISTS (SELECT 1 FROM monitoring_condition WHERE (definition, rule, subject) = (NEW.definition, NEW.rule, NEW.subject) AND through >= NEW.through)
BEGIN
    INSERT OR REPLACE INTO monitoring_condition (definition, rule, subject, through, evidence) VALUES (NEW.definition, NEW.rule, NEW.subject, NEW.through, NEW.evidence);
    UPDATE monitoring_occurrence SET state = NEW.state, severity = iif(NEW.state = 'firing', NEW.severity, severity), through = NEW.through, evidence = NEW.evidence
    WHERE (definition, rule, subject) = (NEW.definition, NEW.rule, NEW.subject) AND state <> 'clear';
    INSERT INTO monitoring_occurrence (definition, rule, subject, severity, state, opened, through, evidence)
    SELECT NEW.definition, NEW.rule, NEW.subject, NEW.severity, NEW.state, NEW.through, NEW.through, NEW.evidence WHERE NEW.state = 'firing'
    ON CONFLICT DO NOTHING;
    INSERT INTO monitoring_delivery (receiver, endpoint, occurrence, definition, rule, subject, severity, firing, since, through, evidence, available)
    SELECT value ->> 'receiver', value ->> 'endpoint', occurrence, definition, rule, subject, severity, TRUE, opened, through, evidence, through
    FROM monitoring_occurrence JOIN json_each(NEW.routes) ON value ->> 'severity' = severity
    WHERE (definition, rule, subject) = (NEW.definition, NEW.rule, NEW.subject) AND state <> 'clear' AND state = 'firing'
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS monitoring_recovered AFTER UPDATE OF state ON monitoring_occurrence WHEN NEW.state = 'clear'
BEGIN
    INSERT INTO monitoring_delivery (receiver, endpoint, occurrence, definition, rule, subject, severity, firing, since, through, evidence, available)
    SELECT receiver, endpoint, occurrence, definition, rule, subject, severity, FALSE, NEW.through, NEW.through, NEW.evidence, NEW.through
    FROM monitoring_delivery WHERE occurrence = NEW.occurrence AND heard;
END;

CREATE TRIGGER IF NOT EXISTS monitoring_unheard AFTER UPDATE OF outcome ON monitoring_delivery WHEN NEW.firing AND NOT NEW.heard
BEGIN
    UPDATE monitoring_delivery SET outcome = 'suppressed', updated = NEW.updated
    WHERE (occurrence, receiver, endpoint) = (NEW.occurrence, NEW.receiver, NEW.endpoint) AND NOT firing;
END;
