INSERT OR IGNORE INTO telemetry_resource (attributes) SELECT value ->> 0 FROM json_each(?2, '$.sources');

INSERT INTO telemetry_source (batch, position, resource, severity)
SELECT ?1, key, resource.id, value ->> 1 FROM json_each(?2, '$.sources') CROSS JOIN telemetry_resource AS resource ON attributes = value ->> 0;

INSERT INTO telemetry_text (rowid, text, keys) SELECT ?1 << 28 | value ->> 0, value ->> 1, value ->> 2 FROM json_each(?2, '$.texts');

INSERT INTO telemetry_record (id, resource, first, last, trace, span, severity, kind, route, server, method, failed)
SELECT ?1 << 28 | value ->> 0, resource, value ->> '$[1].first', value ->> '$[1].last', unhex(value ->> '$[1].traces[0]'), unhex(value ->> '$[1].span'), value ->> '$[1].severity',
       value ->> '$[1].request.kind', value ->> '$[1].request.route', value ->> '$[1].request.server', value ->> '$[1].request.method', value ->> '$[1].request.failed'
FROM jsonb_each(?2, '$.records') CROSS JOIN telemetry_source ON batch = ?1 AND position = value ->> '$[1].source';

INSERT INTO telemetry_exception (identity, first, deployment)
SELECT error.value ->> 'identity' AS identity, min(error.value ->> 'at'), error.value ->> 'deployment'
FROM jsonb_each(?2, '$.records') AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error
WHERE identity IS NOT NULL GROUP BY identity
ON CONFLICT (identity) DO UPDATE SET first = excluded.first, deployment = excluded.deployment WHERE excluded.first < first;

INSERT INTO telemetry_error (record, at, name, message, exception)
SELECT ?1 << 28 | entry.value ->> 0, error.value ->> 'at', error.value ->> 'name', error.value ->> 'message', (SELECT id FROM telemetry_exception WHERE identity = error.value ->> 'identity')
FROM jsonb_each(?2, '$.records') AS entry CROSS JOIN jsonb_each(entry.value, '$[1].errors') AS error;
