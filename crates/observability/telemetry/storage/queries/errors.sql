WITH selected AS (
    SELECT error.id, error.at, error.name, error.message, error.exception, thrown.kind, thrown.function, thrown.file, thrown.frame, ifnull(thrown.first, error.at) AS first,
           thrown.deployment AS first_deployment, record.batch, record.severity, record.trace, record.attributes AS resource, record.namespace, record.environment, record.checkout,
           record.session, record.service, record.process, record.container, record.instance, record.host, record.version, record.deployment,
           ifnull(record.deployment = ?1 ->> 'deployment', ?1 ->> 'deployment' IS NULL) AS is_current, record.deployment IS ?1 ->> 'baseline' AS is_earlier
    FROM telemetry_error AS error JOIN telemetry_latest AS record ON record.id = error.record LEFT JOIN telemetry_exception AS thrown ON thrown.id = error.exception
    WHERE error.at BETWEEN ?1 ->> 'since' AND ?1 ->> 'until' AND record.batch > ?1 ->> 'after' AND record.resource IN (SELECT value FROM json_each(?1, '$.resources'))
        AND ifnull(record.trace = unhex(?1 ->> 'trace', '-'), ?1 ->> 'trace' IS NULL) AND ifnull(record.severity >= ?2, ?2 IS NULL)
        AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (record.path, record.address))
        AND (?1 ->> 'contains' IS NULL OR record.id IN (
            SELECT rowid FROM telemetry_text WHERE telemetry_text MATCH 'text : "' || replace(?1 ->> 'contains', '"', '""') || '" *'
        ))
), ranked AS (
    SELECT *, row_number() OVER (PARTITION BY ifnull(exception, -id), is_current ORDER BY at DESC, trace DESC, id DESC) AS rank,
           first_value(trace) OVER (PARTITION BY ifnull(exception, -id), is_current ORDER BY trace IS NULL, at DESC, id DESC) AS traced,
           count(*) FILTER (WHERE is_current AND severity IS NULL) OVER whole AS span_events, count(severity) FILTER (WHERE is_current) OVER whole AS log_records,
           iif(exception IS NULL OR ?1 ->> 'baseline' IS NULL, NULL, count(*) FILTER (WHERE is_earlier) OVER whole) AS baseline
    FROM selected WINDOW whole AS (PARTITION BY ifnull(exception, -id))
)
SELECT *, at AS last, nullif(lower(hex(traced)), '') AS latest_trace, count(*) OVER () AS total
FROM ranked WHERE is_current AND rank = 1 ORDER BY at DESC, id DESC LIMIT ?1 ->> 'limit'
