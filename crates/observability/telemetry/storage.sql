-- --- [TYPES] ---------------------------------------------------------------------------

create table if not exists telemetry_store (
    identity text primary key
) strict, without rowid;

-- --- [BATCHES]

create table if not exists telemetry_batch (
    sequence integer primary key autoincrement,
    signal text not null,
    identity text not null,
    recorded integer not null,
    received integer not null,
    refreshed integer not null,
    first integer not null,
    last integer not null,
    payload blob not null,
    unique (signal, identity)
) strict;

create index if not exists telemetry_batch_retention on telemetry_batch (signal, refreshed);
create index if not exists telemetry_batch_period on telemetry_batch (last, first, signal);
create index if not exists telemetry_batch_signal on telemetry_batch (signal);

create table if not exists telemetry_exception (
    id text primary key,
    first integer not null,
    deployment text,
    latest_batch integer not null
) strict, without rowid;

-- --- [DELIVERIES]

create table if not exists telemetry_destination (
    name text not null,
    signal text not null,
    declared integer not null default false,
    endpoint text,
    position integer,
    store text,
    history integer,
    dropped integer not null default 0,
    refused integer not null default 0,
    attempted integer,
    available integer,
    claimed integer,
    failure text,
    primary key (name, signal)
) strict, without rowid;

create table if not exists telemetry_delivery (
    batch integer not null references telemetry_batch on delete cascade,
    destination text not null,
    signal text not null,
    bytes integer not null,
    outcome text,
    store text,
    primary key (batch, destination)
) strict, without rowid;

create index if not exists telemetry_delivery_pending on telemetry_delivery (destination, signal, batch desc, bytes) where outcome is null;

create view if not exists telemetry_history as
select target.name as destination, target.signal, batch.sequence as batch
from telemetry_destination as target cross join telemetry_batch as batch on batch.signal = target.signal and batch.sequence < target.history
where not exists (
    select 1 from telemetry_delivery as known
    where known.batch = batch.sequence and (known.store = target.store or (known.destination = target.name and ifnull(known.outcome, 'refused') = 'refused'))
);

create view if not exists telemetry_owed as
select destination, signal, batch, false as is_history from telemetry_delivery where outcome is null
union all
select destination, signal, batch, true from telemetry_history;

-- --- [VALUES] --------------------------------------------------------------------------

insert or ignore into retention (subject, age) select column1, 7 * 24 * 3600 * 1000000000 from (values ('metrics'), ('logs'), ('traces'));

insert into telemetry_store select lower(hex(randomblob(16))) where not exists (select 1 from telemetry_store);

-- --- [OPERATIONS] ----------------------------------------------------------------------

create trigger if not exists telemetry_delivery_overflowed after update of outcome on telemetry_delivery when new.outcome = 'dropped'
begin
    update telemetry_destination set dropped = dropped + (history is null), history = max(history, new.batch + 1) where (name, signal) = (new.destination, new.signal);
end;

create trigger if not exists telemetry_batch_stored after insert on telemetry_batch
begin
    update retention set used = used + length(new.payload) where subject = new.signal;
end;

create trigger if not exists telemetry_batch_evicted before delete on telemetry_batch
begin
    update retention set used = used - length(old.payload) where subject = old.signal;
    update telemetry_destination set dropped = dropped + 1
    where signal = old.signal and name in (select destination from telemetry_delivery where batch = old.sequence and outcome is null);
    delete from telemetry_resource where id in (select resource from telemetry_source where batch = old.sequence)
        and not exists (select 1 from telemetry_source where resource = telemetry_resource.id and batch <> old.sequence);
    delete from telemetry_text where rowid between old.sequence << 28 and (old.sequence + 1 << 28) - 1;
end;
