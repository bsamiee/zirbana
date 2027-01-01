insert into telemetry_delivery (batch, destination, signal, bytes, outcome, store)
select sequence, name, signal, length(payload), ?4, ?5 from telemetry_destination cross join telemetry_batch using (signal)
where (name, signal) = (?1, ?2) and sequence = ?6 and ?4 is not null and (?5 is null or endpoint is not null or not declared)
on conflict (batch, destination) do update set store = excluded.store, outcome = iif(excluded.outcome = 'copied', ifnull(outcome, 'copied'), excluded.outcome)
where outcome is null or exists (select 1 from telemetry_destination where (name, signal, attempted) = (?1, ?2, ?3));

update telemetry_destination set failure = ?8, available = ?9, claimed = null, refused = refused + (?4 is 'refused'), history = iif(?7 and ?4 is not null, ?6, history)
where (name, signal, attempted) = (?1, ?2, ?3);

update telemetry_destination set store = ?5, history = iif(history is not null, 1 + (select max(sequence) from telemetry_batch))
where name = ?1 and ?8 is null and store is not ?5 and changes() = 1;
