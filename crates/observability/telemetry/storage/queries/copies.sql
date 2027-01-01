select attributes as resource from telemetry_resource as origin
where attributes ->> 'container.name' is not null and id in (select value from json_each(?1, '$.resources')) and exists (
    select 1 from telemetry_source join telemetry_batch on sequence = batch where resource = origin.id and batch > ?2 and last >= ?1 ->> 'since' and first <= ?1 ->> 'until'
)
