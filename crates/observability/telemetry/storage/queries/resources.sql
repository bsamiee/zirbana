SELECT json_group_array(id), ?1 ->> 'trace' IS NOT NULL, ?1 ->> 'baseline' IS NULL OR ?1 ->> 'deployment' IS NOT NULL
FROM telemetry_resource
WHERE (?1 ->> 'deployment' IS NULL OR deployment IN (?1 ->> 'deployment', ?1 ->> 'baseline'))
    AND (namespace, environment) IS (ifnull(?1 ->> 'namespace', namespace), ifnull(?1 ->> 'environment', environment))
    AND (attributes ->> 'route.target' = ?1 ->> 'target' OR (checkout, session, service, process, container, instance, host, version) IS (
        ifnull(?1 ->> 'checkout', checkout), ifnull(?1 ->> 'session', session), ifnull(?1 ->> 'service', service), ifnull(?1 ->> 'process', process),
        ifnull(?1 ->> 'container', container), ifnull(?1 ->> 'instance', instance), ifnull(?1 ->> 'host', host), ifnull(?1 ->> 'version', version)
    ))
