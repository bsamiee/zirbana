WITH successor AS (
    SELECT value ->> 0 AS name, value ->> 1 IS NOT NULL AS is_store FROM json_each(?1) WHERE key = (SELECT min(key) FROM json_each(?1) WHERE value ->> 1 IS NOT NULL)
        OR NOT EXISTS (SELECT 1 FROM json_each(?1) WHERE value ->> 1 IS NOT NULL)
)
INSERT INTO telemetry_delivery (batch, destination, signal, bytes)
SELECT owed.batch, successor.name, owed.signal, owed.bytes
FROM telemetry_delivery AS owed CROSS JOIN telemetry_destination AS former ON (former.name, former.signal) = (owed.destination, owed.signal) CROSS JOIN successor
WHERE owed.outcome IS NULL AND former.name NOT IN (SELECT value ->> 0 FROM json_each(?1)) AND iif(former.endpoint IS NULL, successor.is_store, NOT EXISTS (
    SELECT 1 FROM telemetry_delivery AS known WHERE known.batch = owed.batch AND known.outcome IN ('relayed', 'accepted')
)) ORDER BY owed.sequence
ON CONFLICT (batch, destination) DO UPDATE SET outcome = NULL;

DELETE FROM telemetry_destination
WHERE name NOT IN (SELECT value ->> 0 FROM json_each(?1)) AND (endpoint IS NULL OR json_array_length(?1) > 0 OR NOT EXISTS (SELECT 1 FROM telemetry_owed WHERE destination = name));

INSERT INTO telemetry_destination (name, signal, endpoint, position, history)
SELECT declared.value ->> 0, signal.value, declared.value ->> 1, iif(declared.value ->> 1 IS NULL, NULL, declared.key),
       iif(declared.value ->> 1 IS NULL, NULL, 1 + ifnull((SELECT max(sequence) FROM telemetry_batch), 0))
FROM json_each(?1) AS declared CROSS JOIN json_each(?2) AS signal WHERE TRUE
ON CONFLICT (name, signal) DO UPDATE SET endpoint = excluded.endpoint, position = excluded.position, store = iif(endpoint IS excluded.endpoint, store, NULL),
    history = iif(endpoint IS excluded.endpoint, history, excluded.history);

SELECT DISTINCT name, endpoint FROM telemetry_destination WHERE name NOT IN (SELECT value ->> 0 FROM json_each(?1));
