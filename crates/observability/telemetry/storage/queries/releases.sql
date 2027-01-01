select iif(?1 ->> 'deployment' is not null, attributes ->> 'deployment.id') as deployment, max(batch), max(last), sum(not failed), sum(failed), json_group_array(last - first) filter (where not failed)
from telemetry_latest
where kind is not null and last between ?1 ->> 'since' and ?1 ->> 'until' and resource in (select value from json_each(?1, '$.resources'))
    and (?1 ->> 'route' is null or ?1 ->> 'route' in (route, address))
group by deployment, (last - ?1 ->> 'since') / ?2
