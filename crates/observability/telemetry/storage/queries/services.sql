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
    SELECT *, (
        SELECT json_insert(json_group_object(name, json_object('value', seconds, 'low', seconds, 'high', seconds)), '$.succeeded', requests - failures, '$.failed', failures, '$.unknown', 0)
        FROM (SELECT column1 AS name, (durations ->> ((requests * column2 + 99) / 100 - 1)) / 1e9 AS seconds FROM (VALUES ('p50', 50), ('p95', 95), ('p99', 99)))
    ) AS timing
    FROM grouped
)
SELECT namespace, environment, checkout, service, process, kind, route, method, ifnull(?1 ->> 'deployment', deployment) AS deployment, version, count(*) OVER () AS total,
       max(timing) FILTER (WHERE deployment IS ifnull(?1 ->> 'deployment', deployment)) AS latency, max(timing) FILTER (WHERE deployment = ?1 ->> 'baseline') AS baseline
FROM timed GROUP BY identity, iif(?1 ->> 'baseline' IS NULL, deployment, NULL)
ORDER BY namespace, environment, checkout, service, process, kind, route, method, deployment, version LIMIT ?1 ->> 'limit'
