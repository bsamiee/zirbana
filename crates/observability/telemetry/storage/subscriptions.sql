update telemetry_destination set declared = false;

insert into telemetry_destination (name, signal, declared, endpoint, position, history)
select destination.value ->> 0, signal.value, true, destination.value ->> 1, iif(destination.value ->> 1 is not null, destination.key),
       iif(destination.value ->> 1 is not null, 1 + ifnull((select max(sequence) from telemetry_batch), 0))
from json_each(?1) as destination cross join json_each(?2) as signal where true
on conflict (name, signal) do update set declared = true, endpoint = excluded.endpoint, position = excluded.position,
    store = iif(endpoint is excluded.endpoint, store), history = iif(endpoint is excluded.endpoint, history, excluded.history);

insert into telemetry_delivery (batch, destination, signal, bytes)
select owed.batch, successor.name, owed.signal, owed.bytes
from telemetry_delivery as owed join telemetry_destination as former on (former.name, former.signal) = (owed.destination, owed.signal) join telemetry_destination as successor using (signal)
where owed.outcome is null and not former.declared and successor.declared
    and successor.position is ifnull((select min(position) from telemetry_destination where declared), successor.position)
    and ifnull(former.endpoint, successor.endpoint) is not null
    and not exists (select 1 from telemetry_delivery as known where known.batch = owed.batch and known.outcome in ('relayed', 'accepted'))
on conflict (batch, destination) do update set outcome = null;

delete from telemetry_destination
where not declared and (endpoint is null or exists (select 1 from telemetry_destination where declared) or not exists (select 1 from telemetry_owed where destination = name));

delete from telemetry_delivery where outcome is null and (destination, signal) not in (select name, signal from telemetry_destination);

select distinct name, endpoint from telemetry_destination where not declared;
