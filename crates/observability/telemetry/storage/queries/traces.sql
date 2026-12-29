WITH located AS MATERIALIZED (
    SELECT id FROM telemetry_record WHERE trace = unhex(?1 ->> 'trace', '-')
    UNION ALL
    SELECT id FROM telemetry_record NOT INDEXED WHERE ?1 ->> 'trace' IS NULL AND ?1 ->> 'after' > 0 AND trace IS NOT NULL AND id >= ?1 ->> 'after' + 1 << 28
    UNION ALL
    SELECT id FROM telemetry_record WHERE ?1 ->> 'trace' IS NULL AND ?1 ->> 'after' = 0 AND trace IS NOT NULL AND last >= ?1 ->> 'since'
), selected AS MATERIALIZED (
    SELECT trace, max(last) AS latest, count(*) OVER () AS total FROM located CROSS JOIN telemetry_observation USING (id)
    WHERE histogram IS NULL AND last >= ?1 ->> 'since' AND first <= ?1 ->> 'until' AND batch > ?1 ->> 'after'
        AND resource IN (SELECT value FROM json_each(?1, '$.resources')) AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (path, address))
    GROUP BY trace ORDER BY latest DESC, trace DESC LIMIT ?1 ->> 'limit'
), members AS MATERIALIZED (
    SELECT batch, total, json_group_array(id & (1 << 28) - 1) AS positions FROM selected CROSS JOIN telemetry_latest USING (trace) WHERE histogram IS NULL GROUP BY batch
)
SELECT signal, received, payload, positions, total FROM members CROSS JOIN telemetry_batch ON sequence = batch ORDER BY sequence
