with grouped as (
    select json_object('service.namespace', attributes ->> 'service.namespace', 'deployment.environment.name', attributes ->> 'deployment.environment.name', 'zirbana.checkout',
           attributes ->> 'zirbana.checkout', 'service.name', attributes ->> 'service.name', 'zirbana.process', attributes ->> 'zirbana.process') as program,
           kind, route, method, attributes ->> 'deployment.id' as deployment, iif(?1 ->> 'baseline' is null, attributes ->> 'service.version') as version,
           count(*) as requests, sum(failed) as failures, jsonb_group_array(last - first order by last - first) as durations
    from telemetry_latest
    where kind is not null and last between ?1 ->> 'since' and ?1 ->> 'until' and batch > ?1 ->> 'after' and resource in (select value from json_each(?1, '$.resources'))
        and trace is ifnull(unhex(?1 ->> 'trace', '-'), trace) and (?1 ->> 'route' is null or ?1 ->> 'route' in (route, address))
    group by program, kind, route, method, deployment, version
), timed as materialized (
    select *, (
        select json_insert(json_group_object(name, json_object('value', seconds, 'low', seconds, 'high', seconds)), '$.succeeded', requests - failures, '$.failed', failures, '$.unknown', 0)
        from (select column1 as name, (durations ->> ((requests * column2 + 99) / 100 - 1)) / 1e9 as seconds from (values ('p50', 50), ('p95', 95), ('p99', 99)))
    ) as timing
    from grouped
)
select json_set(program, '$."deployment.id"', ifnull(?1 ->> 'deployment', deployment), '$."service.version"', version) as resource, kind, route, method, count(*) over () as total,
       max(timing) filter (where deployment is ifnull(?1 ->> 'deployment', deployment)) as latency, max(timing) filter (where deployment = ?1 ->> 'baseline') as baseline
from timed group by program, kind, route, method, version, iif(?1 ->> 'baseline' is null, deployment)
order by program, kind, route, method, deployment, version limit ?1 ->> 'limit'
