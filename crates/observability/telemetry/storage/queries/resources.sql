select json_group_array(id), ?1 ->> 'trace' is not null, ?1 ->> 'baseline' is null or ?1 ->> 'deployment' is not null
from telemetry_resource
where (?1 ->> 'deployment' is null or attributes ->> 'deployment.id' in (?1 ->> 'deployment', ?1 ->> 'baseline')) and not exists (
    select 1 from json_each(?2) as stated where attributes ->> stated.key is not stated.value
        and (stated.key in ('service.namespace', 'deployment.environment.name') or ifnull(attributes ->> 'route.target' <> ?1 ->> 'target', true))
)
