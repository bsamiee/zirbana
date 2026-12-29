WITH samples AS (
    SELECT id, batch, resource, first AS at, namespace, environment, checkout, service, deployment AS revision, coalesce(?1 ->> 'deployment', deployment) AS deployment, address AS route,
           histogram ->> 'labels' AS labels, histogram ->> 'recorded' AS recorded, histogram ->> 'empty' AS empty,
           row_number() OVER (PARTITION BY resource, histogram ->> 'labels', first ORDER BY received DESC, id DESC) AS recency
    FROM telemetry_observation
    WHERE histogram IS NOT NULL AND first BETWEEN ?1 ->> 'since' AND ?1 ->> 'until' AND resource IN (SELECT value FROM json_each(?1, '$.resources'))
        AND nullif(attributes ->> 'server.address', '') IS NOT NULL AND nullif(path, '') IS NOT NULL AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (path, address))
), observed AS (
    SELECT *, min(at) OVER (PARTITION BY resource) AS earliest, nullif(labels ->> 'method', '') AS method
    FROM samples WHERE recency = 1 AND recorded
), intervals AS (
    SELECT *, lag(id) OVER (PARTITION BY resource, labels ORDER BY at) AS preceding FROM observed WHERE NOT empty
), positioned AS (
    SELECT *, dense_rank() OVER (ORDER BY namespace, environment, checkout, service, deployment, route, method) AS position FROM intervals WHERE batch > ?1 ->> 'after'
), ranked AS (
    SELECT *, max(position) OVER () AS total FROM positioned
), selected AS (
    SELECT namespace, environment, checkout, service, deployment, revision, ranked.route, ranked.method, labels, at, earliest, total,
           sample.histogram ->> 'buckets' AS buckets, prior.first AS prior, prior.histogram ->> 'buckets' AS previous
    FROM ranked JOIN telemetry_record AS sample ON sample.id = ranked.id LEFT JOIN telemetry_record AS prior ON prior.id = preceding
    WHERE position <= ?1 ->> 'limit'
)
SELECT namespace, environment, checkout, service, deployment, revision, route, method, coalesce(labels ->> 'code' LIKE '5%', FALSE) AS failed,
       iif(at > earliest OR buckets ->> 'delta' OR buckets ->> 'start' BETWEEN max(1, ?1 ->> 'since') AND at, buckets, NULL) AS current,
       iif(buckets ->> 'delta' OR previous ->> 'delta' OR buckets ->> 'start' BETWEEN prior + 1 AND at, NULL, previous) AS previous, total
FROM selected
