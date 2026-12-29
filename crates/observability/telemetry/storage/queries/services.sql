WITH selected AS (
    SELECT kind, path AS route, method, failed, last - first AS duration, namespace, environment, checkout, service, process, deployment, iif(?1 ->> 'baseline' IS NULL, version, NULL) AS version
    FROM telemetry_latest
    WHERE kind IS NOT NULL AND last BETWEEN ?1 ->> 'since' AND ?1 ->> 'until' AND batch > ?1 ->> 'after' AND resource IN (SELECT value FROM json_each(?1, '$.resources'))
        AND ifnull(trace = unhex(?1 ->> 'trace', '-'), ?1 ->> 'trace' IS NULL) AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (path, address))
), grouped AS (
    SELECT *, json_array(namespace, environment, checkout, service, process, kind, route, method, version) AS identity,
           count(*) AS requests, sum(failed) AS failures, jsonb_group_array(duration ORDER BY duration) AS durations
    FROM selected GROUP BY identity, deployment
), timed AS (
    SELECT *, json_object('requests', requests, 'failed', failures, 'p50_ns', durations ->> ((requests * 50 + 99) / 100 - 1),
                          'p95_ns', durations ->> ((requests * 95 + 99) / 100 - 1), 'p99_ns', durations ->> ((requests * 99 + 99) / 100 - 1)) AS timing
    FROM grouped
), compared AS (
    SELECT namespace, environment, checkout, service, process, kind, route, method, ifnull(?1 ->> 'deployment', deployment) AS deployment, version,
           max(timing) FILTER (WHERE deployment IS ifnull(?1 ->> 'deployment', deployment)) AS latency, max(timing) FILTER (WHERE deployment = ?1 ->> 'baseline') AS baseline
    FROM timed GROUP BY identity, iif(?1 ->> 'baseline' IS NULL, deployment, NULL)
)
SELECT *, count(*) OVER () AS total, iif(latency IS NULL OR baseline IS NULL, NULL, json_object(
    'p50_ns', latency ->> 'p50_ns' - baseline ->> 'p50_ns', 'p95_ns', latency ->> 'p95_ns' - baseline ->> 'p95_ns', 'p99_ns', latency ->> 'p99_ns' - baseline ->> 'p99_ns',
    'error_rate', latency ->> 'failed' * 1.0 / latency ->> 'requests' - baseline ->> 'failed' * 1.0 / baseline ->> 'requests'
)) AS change
FROM compared ORDER BY namespace, environment, checkout, service, process, kind, route, method, deployment, version LIMIT ?1 ->> 'limit'
