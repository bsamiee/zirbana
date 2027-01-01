select target.name as destination, target.signal, count(sequence) as pending, count(sequence) filter (where is_history) as history, coalesce(sum(length(payload)), 0) as bytes,
       dropped, refused, min(received) as oldest, attempted, available, failure, count(*) over () as total
from telemetry_destination as target left join telemetry_owed as owed on (owed.destination, owed.signal) = (target.name, target.signal)
    left join telemetry_batch on sequence = owed.batch and last >= ?1 ->> 'since' and first <= ?1 ->> 'until'
        and exists (select 1 from telemetry_source as source where source.batch = sequence and resource in (select value from json_each(?1, '$.resources')))
where target.signal = ifnull(?1 ->> 'signal', target.signal)
group by target.name, target.signal having ?1 ->> 'after' = 0 or max(sequence) > ?1 ->> 'after'
order by target.name, target.signal limit ?1 ->> 'limit'
