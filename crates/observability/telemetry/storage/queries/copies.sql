SELECT DISTINCT namespace, environment, checkout, service, process, container, host, deployment
FROM telemetry_resource
WHERE container IS NOT NULL AND id IN (SELECT value FROM json_each(?1, '$.resources')) AND EXISTS (
    SELECT 1 FROM telemetry_source JOIN telemetry_batch ON sequence = batch WHERE resource = telemetry_resource.id AND batch > ?2 AND last >= ?1 ->> 'since' AND first <= ?1 ->> 'until'
)
ORDER BY namespace, environment, checkout, service, process, container, host, deployment
