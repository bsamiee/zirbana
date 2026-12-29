INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value ->> 0 FROM json_each(?2, '$.sources');

INSERT INTO telemetry_source (batch, position, resource, severity)
SELECT ?1, key, resource.id, value ->> 1 FROM json_each(?2, '$.sources') CROSS JOIN telemetry_resource AS resource ON attributes = value ->> 0;

INSERT INTO telemetry_text (rowid, text, keys) SELECT ?1 << 28 | value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2, '$.texts');

INSERT INTO telemetry_record (id, resource, first, last, trace, span, severity, kind, route, server, method, failed, histogram)
SELECT ?1 << 28 | value ->> 0, resource, value ->> '$[1].first', value ->> '$[1].last', unhex(value ->> '$[1].traces[0]'), unhex(value ->> '$[1].span'), value ->> '$[1].severity',
       value ->> '$[1].request.kind', value ->> '$[1].request.route', value ->> '$[1].request.server', value ->> '$[1].request.method', value ->> '$[1].request.failed',
       jsonb_extract(value, '$[1].histogram')
FROM jsonb_each(?2, '$.records') CROSS JOIN telemetry_source ON batch = ?1 AND position = value ->> '$[1].source';

INSERT INTO telemetry_exception (identity, first, deployment)
SELECT json_object('namespace', namespace, 'environment', environment, 'checkout', checkout, 'service', service, 'process', process,
                   'exception', json_remove(error.value -> 'exception', '$.message')) AS identity, min(error.value ->> 'at'), deployment
FROM jsonb_each(?2, '$.records') AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error
    CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource
WHERE error.value ->> '$.exception.kind' IS NOT NULL GROUP BY identity
ON CONFLICT (identity) DO UPDATE SET first = excluded.first, deployment = excluded.deployment WHERE excluded.first < first;

INSERT INTO telemetry_error (record, at, name, message, exception)
SELECT record.id, error.value ->> 'at', error.value ->> 'name', error.value ->> '$.exception.message', (
    SELECT id FROM telemetry_exception
    WHERE identity = json_object('namespace', namespace, 'environment', environment, 'checkout', checkout, 'service', service, 'process', process,
                                 'exception', json_remove(error.value -> 'exception', '$.message'))
)
FROM jsonb_each(?2, '$.records') AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error
    CROSS JOIN telemetry_record AS record ON record.id = ?1 << 28 | entry.value ->> 0 CROSS JOIN telemetry_resource AS resource ON resource.id = record.resource;
