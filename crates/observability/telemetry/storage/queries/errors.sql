with selected as (
    select batch, position, severity, trace, attributes, error.value ->> 'at' as at, error.value ->> 'name' as name, error.value -> 'exception' as exception, error.value ->> 'identity' as identity,
           thrown.first, thrown.deployment as first_deployment, ifnull(error.value ->> 'identity', json_array(batch, position, error.key)) as failure,
           attributes ->> 'deployment.id' is ifnull(?1 ->> 'deployment', attributes ->> 'deployment.id') as is_current, attributes ->> 'deployment.id' is ?1 ->> 'baseline' as is_earlier
    from telemetry_latest cross join jsonb_each(errors) as error left join telemetry_exception as thrown on thrown.id = error.value ->> 'identity'
    where errors is not null and errors ->> '$[#-1].at' >= ?1 ->> 'since' and at between ?1 ->> 'since' and ?1 ->> 'until' and batch > ?1 ->> 'after'
        and resource in (select value from json_each(?1, '$.resources')) and trace is ifnull(unhex(?1 ->> 'trace', '-'), trace) and ifnull(severity >= ?2, ?2 is null)
        and (?1 ->> 'route' is null or ?1 ->> 'route' in (route, address)) and (?3 is null or (batch, position) in (select batch, position from telemetry_passage where words match ?3))
)
select batch, severity, attributes as resource, name, exception, ifnull(first, at) as first, first_deployment,
       max(at) filter (where is_current) as last, count(*) filter (where is_current and severity is null) as span_events, count(severity) filter (where is_current) as log_records,
       iif(identity is not null and ?1 ->> 'baseline' is not null, count(*) filter (where is_earlier)) as baseline,
       json_group_array(lower(hex(trace)) order by at desc) filter (where is_current and trace is not null) ->> 0 as latest_trace, count(*) over () as total
from selected group by failure having last is not null order by last desc, batch desc, position desc, failure limit ?1 ->> 'limit'
