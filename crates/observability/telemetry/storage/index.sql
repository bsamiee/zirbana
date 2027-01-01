-- --- [TYPES] ---------------------------------------------------------------------------

-- --- [SOURCES]

create table if not exists telemetry_resource (
    id integer primary key,
    attributes text not null unique,
    environment text generated always as (json_array(attributes ->> 'service.namespace', attributes ->> 'deployment.environment.name', attributes ->> 'zirbana.checkout'))
) strict;

create table if not exists telemetry_source (
    batch integer not null references telemetry_batch on delete cascade,
    position integer not null,
    resource integer not null,
    severity integer,
    primary key (batch, position)
) strict, without rowid;

create index if not exists telemetry_source_resource on telemetry_source (resource);

-- --- [RECORDS]

create virtual table if not exists telemetry_text using fts5 (text, keys, content = '', contentless_delete = 1);

create view if not exists telemetry_passage as
select rowid as id, rowid >> 28 as batch, rowid & (1 << 28) - 1 as position, telemetry_text as words from telemetry_text;

create table if not exists telemetry_record (
    batch integer not null references telemetry_batch on delete cascade,
    position integer not null,
    resource integer not null,
    first integer not null,
    last integer not null,
    trace blob,
    span blob,
    severity integer,
    kind text,
    route text,
    address text,
    method text,
    failed integer,
    errors blob,
    primary key (batch, position)
) strict, without rowid;

create index if not exists telemetry_record_span on telemetry_record (trace, span, first) where trace is not null;
create index if not exists telemetry_record_trace on telemetry_record (last, trace) where trace is not null;
create index if not exists telemetry_record_request on telemetry_record (last) where kind is not null;
create index if not exists telemetry_record_error on telemetry_record (errors ->> '$[#-1].at') where errors is not null;

create view if not exists telemetry_latest as
select record.*, origin.attributes
from telemetry_record as record join telemetry_batch as batch on batch.sequence = record.batch join telemetry_resource as origin on origin.id = record.resource
where record.span is null or not exists (
    select 1 from telemetry_record as other join telemetry_batch as later on later.sequence = other.batch join telemetry_resource as program on program.id = other.resource
    where (other.trace, other.span, other.first) = (record.trace, record.span, record.first) and (other.batch, other.position) <> (record.batch, record.position)
        and program.environment = origin.environment and (later.received, other.batch, other.position) > (batch.received, record.batch, record.position)
);
