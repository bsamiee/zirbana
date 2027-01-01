insert or ignore into telemetry_resource (attributes) select value ->> 0 from json_each(?1, '$[0]');

insert into telemetry_source (batch, position, resource, severity)
select ?2, key, resource.id, value ->> 1 from json_each(?1, '$[0]') cross join telemetry_resource as resource on attributes = value ->> 0;

insert into telemetry_text (rowid, text, keys) select ?2 << 28 | value ->> 0, value ->> 1, value ->> 2 from json_each(?1, '$[1]');

insert into telemetry_record (batch, position, resource, first, last, trace, span, severity, kind, route, address, method, failed, errors)
select batch, value ->> 'position', resource, value ->> 'first', value ->> 'last', unhex(value ->> '$.traces[0]'), unhex(value ->> 'span'), value ->> 'severity', value ->> 'kind', value ->> 'route',
       (value ->> 'server') || (value ->> 'route'), value ->> 'method', value ->> 'failed', jsonb_extract(value, '$.errors')
from jsonb_each(?1, '$[2]') cross join telemetry_source on batch = ?2 and position = value ->> 'source';

insert into telemetry_exception (id, first, deployment, latest_batch)
select error.value ->> 'identity' as identity, min(error.value ->> 'at'), attributes ->> 'deployment.id', batch
from telemetry_record cross join telemetry_resource as origin on origin.id = resource cross join jsonb_each(errors) as error
where batch = ?2 and identity is not null group by identity
on conflict (id) do update
set first = min(first, excluded.first), deployment = iif(excluded.first < first, excluded.deployment, deployment), latest_batch = max(latest_batch, excluded.latest_batch);
