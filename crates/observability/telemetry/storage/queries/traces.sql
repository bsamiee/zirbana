with selected as materialized (
    select trace, max(last) as latest, count(*) over () as total from (
        select * from telemetry_record where trace = unhex(?1 ->> 'trace', '-') and batch > ?1 ->> 'after'
        union all
        select * from telemetry_record where ?1 ->> 'trace' is null and ?1 ->> 'after' > 0 and batch > ?1 ->> 'after' and +trace is not null
        union all
        select * from telemetry_record where ?1 ->> 'trace' is null and ?1 ->> 'after' = 0 and trace is not null
    )
    where last >= ?1 ->> 'since' and first <= ?1 ->> 'until' and resource in (select value from json_each(?1, '$.resources')) and (?1 ->> 'route' is null or ?1 ->> 'route' in (route, address))
    group by trace order by latest desc, trace desc limit ?1 ->> 'limit'
), members as materialized (
    select batch, total, json_group_array(position) as positions from selected cross join telemetry_latest using (trace) group by batch
)
select signal, received, payload, positions, total from members cross join telemetry_batch on sequence = batch order by sequence
