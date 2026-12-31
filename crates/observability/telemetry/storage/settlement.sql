INSERT INTO telemetry_delivery (batch, destination, signal, bytes, outcome, store)
SELECT sequence, ?1, signal, length(payload), iif(?4 > 0, 'refused', iif(?5 IS NULL, 'accepted', iif(?7, 'copied', 'relayed'))), ?5 FROM telemetry_batch
WHERE sequence = ?6 AND ?4 IS NOT NULL AND EXISTS (SELECT 1 FROM telemetry_destination WHERE (name, signal, owner) = (?1, ?2, ?3))
ON CONFLICT (batch, destination) DO UPDATE SET store = excluded.store, outcome = iif(excluded.outcome = 'copied', ifnull(outcome, 'copied'), excluded.outcome);

UPDATE telemetry_destination
SET owner = NULL, available = ?9, failure = ?10, refused = refused + ifnull(?4 > 0, FALSE), history = iif(?8 AND ?4 IS NOT NULL, ?6, history)
WHERE (name, signal, owner) = (?1, ?2, ?3) RETURNING TRUE;
