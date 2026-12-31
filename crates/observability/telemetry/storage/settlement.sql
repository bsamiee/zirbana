INSERT INTO telemetry_delivery (batch, destination, signal, bytes, outcome, store)
SELECT sequence, ?1, signal, length(payload), iif(?5 IS NOT NULL, 'refused', iif(?4 IS NULL, 'accepted', iif(?8, 'copied', 'relayed'))), ?4 FROM telemetry_batch
WHERE sequence = ?7 AND ?6 IS NULL AND EXISTS (SELECT 1 FROM telemetry_destination WHERE (name, signal, owner) = (?1, ?2, ?3))
ON CONFLICT (batch, destination) DO UPDATE SET store = excluded.store, outcome = iif(excluded.outcome = 'copied', ifnull(outcome, 'copied'), excluded.outcome);

UPDATE telemetry_destination
SET owner = NULL, available = ?6, failure = ?5, refused = refused + (?6 IS NULL AND ?5 IS NOT NULL), history = iif(?9 AND ?6 IS NULL, ?7, history)
WHERE (name, signal, owner) = (?1, ?2, ?3) RETURNING name;

UPDATE telemetry_destination SET store = ?4, history = iif(history IS NULL, NULL, 1 + (SELECT max(sequence) FROM telemetry_batch))
WHERE name = ?1 AND ?5 IS NULL AND store IS NOT ?4 AND changes() = 1;
