SELECT iif(?1 ->> 'deployment' IS NULL, NULL, deployment) AS compared, max(batch), max(last), sum(NOT failed), sum(failed), json_group_array(last - first) FILTER (WHERE NOT failed)
FROM telemetry_latest
WHERE kind IS NOT NULL AND last BETWEEN ?1 ->> 'since' AND ?1 ->> 'until' AND resource IN (SELECT value FROM json_each(?1, '$.resources'))
    AND (?1 ->> 'route' IS NULL OR ?1 ->> 'route' IN (path, address))
GROUP BY compared, (last - ?1 ->> 'since') / ?2
