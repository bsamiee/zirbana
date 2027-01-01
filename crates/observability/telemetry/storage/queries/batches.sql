with matching as materialized (
    select sequence, (
        select json_group_array(position) from telemetry_source
        where batch = sequence and resource in (select value from json_each(?1, '$.resources')) and ifnull(severity >= ?3, ?3 is null)
    ) as sources
    from telemetry_batch indexed by telemetry_batch_period
    where last >= ?1 ->> 'since' and first <= ?1 ->> 'until' and signal = ifnull(?4, signal) and sequence > ?1 ->> 'after' and ifnull(sequence < ?1 ->> 'before', true)
        and (?2 is null or sequence in (select batch from telemetry_passage where words match ?2)) and (?5 is null or sequence in (select batch from telemetry_passage where words match ?5))
    order by sequence desc
)
select sequence, received, signal, payload, sources, (
    select json_group_array(position) from telemetry_passage where ?5 is not null and words match ?5 and id between sequence << 28 and (sequence + 1 << 28) - 1
) as positions
from matching cross join telemetry_batch using (sequence) where sources <> '[]' order by sequence desc
