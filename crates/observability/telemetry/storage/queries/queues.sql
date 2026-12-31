SELECT target.name AS destination, target.signal, count(sequence) AS pending, count(sequence) FILTER (WHERE is_history) AS history, coalesce(sum(length(payload)), 0) AS bytes,
       dropped, refused, min(received) AS oldest, attempted, available, failure, count(*) OVER () AS total
FROM telemetry_destination AS target LEFT JOIN telemetry_owed AS owed ON (owed.destination, owed.signal) = (target.name, target.signal)
    LEFT JOIN telemetry_batch ON sequence = owed.batch AND last >= ?1 ->> 'since' AND first <= ?1 ->> 'until'
        AND EXISTS (SELECT 1 FROM telemetry_source AS source WHERE source.batch = sequence AND resource IN (SELECT value FROM json_each(?1, '$.resources')))
WHERE ifnull(target.signal = ?1 ->> 'signal', ?1 ->> 'signal' IS NULL)
GROUP BY target.name, target.signal HAVING ?1 ->> 'after' = 0 OR max(sequence) > ?1 ->> 'after'
ORDER BY target.name, target.signal LIMIT ?1 ->> 'limit'
