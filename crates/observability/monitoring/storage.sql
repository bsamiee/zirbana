-- --- [TYPES] ---------------------------------------------------------------------------

-- --- [CHECKS]

create table if not exists monitoring_probe (
    id integer primary key,
    subject text not null unique
) strict;

create table if not exists monitoring_check (
    probe integer not null references monitoring_probe,
    started integer not null,
    requests integer not null,
    failed integer not null,
    failure text,
    imported integer not null,
    primary key (probe, started)
) strict, without rowid;

create index if not exists monitoring_check_own on monitoring_check (probe, started) where not imported;

-- --- [ALERTS]

create table if not exists monitoring_evaluation (
    definition text primary key,
    through integer not null default 0,
    continued integer not null default true,
    series text not null default '[]',
    forwarded text
) strict, without rowid;

create table if not exists monitoring_occurrence (
    occurrence text primary key,
    opened integer not null,
    through integer not null,
    transition text not null,
    record text not null,
    queue text not null,
    alert text generated always as (record -> 'alert'),
    definition text generated always as (record ->> '$.alert.definition'),
    open integer generated always as (record ->> '$.state' <> 'clear')
) strict;

create index if not exists monitoring_occurrence_open on monitoring_occurrence (definition) where open;
create index if not exists monitoring_occurrence_queue on monitoring_occurrence (opened) where queue <> '{}';
create index if not exists monitoring_occurrence_alert on monitoring_occurrence (alert);
create index if not exists monitoring_occurrence_history on monitoring_occurrence (through desc, occurrence);

create table if not exists monitoring_silence (
    record text primary key,
    until integer not null
) strict, without rowid;

create table if not exists monitoring_throttle (
    receiver text primary key,
    until integer not null
) strict, without rowid;

-- --- [PEERS]

create table if not exists monitoring_publication (
    subject text primary key,
    transition text not null,
    at integer not null
) strict, without rowid;

-- --- [VALUES] --------------------------------------------------------------------------

insert or ignore into retention (subject, age) select column1, 90 * 24 * 3600 * 1000000000 from (values ('checks'), ('alerts'));
