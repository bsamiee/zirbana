WITH target AS (
    SELECT * FROM telemetry_destination WHERE (name, signal) = (?1, ?2) AND ifnull(available <= ?3, TRUE)
), next AS (
    SELECT * FROM (SELECT batch AS sequence, is_copy, FALSE AS is_history FROM telemetry_sendable WHERE (destination, signal) = (?1, ?2) ORDER BY telemetry_sendable.sequence LIMIT 1)
    UNION ALL
    SELECT * FROM (
        SELECT sequence, TRUE, TRUE FROM target CROSS JOIN telemetry_batch NOT INDEXED ON telemetry_batch.signal = ?2 AND sequence < history
        WHERE EXISTS (SELECT 1 FROM telemetry_owed WHERE (destination, signal, batch) = (?1, ?2, sequence) AND is_history)
        ORDER BY sequence DESC LIMIT 1
    )
    LIMIT 1
)
SELECT sequence, identity, coalesce(origin, received), iif(is_copy, received, NULL), is_history, payload FROM target CROSS JOIN next CROSS JOIN telemetry_batch USING (sequence)
