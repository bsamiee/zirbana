WITH matching AS MATERIALIZED (
    SELECT 'text : "' || replace(?1 ->> 'contains', '"', '""') || '" *' AS words
), period AS MATERIALIZED (
    SELECT sequence FROM telemetry_batch INDEXED BY telemetry_batch_period
    WHERE last >= ?1 ->> 'since' AND first <= ?1 ->> 'until' AND ifnull(signal = ?1 ->> 'signal', TRUE) AND sequence > ?1 ->> 'after' AND ifnull(sequence < ?1 ->> 'before', TRUE)
        AND (?2 IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH ?2))
        AND (?1 ->> 'contains' IS NULL OR sequence IN (SELECT rowid >> 28 FROM telemetry_text WHERE telemetry_text MATCH (SELECT words FROM matching)))
)
SELECT sequence, received, signal, payload, (
    SELECT json_group_array(position) FROM telemetry_source JOIN telemetry_resource AS origin ON origin.id = resource
    WHERE batch = sequence AND resource IN (SELECT value FROM json_each(?1, '$.resources')) AND ifnull(severity >= ?3, ?3 IS NULL)
        AND (?1 ->> 'route' IS NULL OR signal = 'traces' OR ?1 ->> 'route' IN (attributes ->> 'http.route', (attributes ->> 'server.address') || (attributes ->> 'http.route')))
) AS sources, iif(?1 ->> 'contains' IS NULL, '[]', (
    SELECT json_group_array(rowid & (1 << 28) - 1) FROM telemetry_text
    WHERE telemetry_text MATCH (SELECT words FROM matching) AND rowid BETWEEN sequence << 28 AND (sequence + 1 << 28) - 1
)) AS positions
FROM period CROSS JOIN telemetry_batch USING (sequence) WHERE sources <> '[]' ORDER BY sequence DESC
