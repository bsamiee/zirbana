create type zirbana.state as enum ('waiting', 'done', 'dead');
create type zirbana.cause as enum ('failed', 'attempts', 'diverged');
create type zirbana.status as enum ('applied', 'busy', 'lost');
create type zirbana.kind as enum ('step', 'sleep', 'wait');
create type zirbana.phase as enum ('pending', 'completed');
create type zirbana.disposition as enum ('job', 'merged', 'event');
create domain zirbana.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');



create table zirbana.self (
    one            boolean primary key default true check (one),
    origin         uuid not null default uuidv7(),
    restore_window interval not null default '0',
    lifted         timestamptz,
    writing        text[]
);

create table zirbana.queue (
    name        text primary key,
    stream      boolean not null default false,
    receiver    text,
    retention   interval not null default '7 days',
    home_window interval not null default '0',
    floor       timestamptz not null default '-infinity',
    senders     text[] not null default '{}',
    mark        bigint not null default 0,
    fired       timestamptz,
    paused      boolean not null default false,
    check (receiver is null or senders = '{}')
);


create table zirbana.job (
    id            uuid primary key,
    queue         text not null,
    message       json not null,
    headers       zirbana.headers not null default '{}',
    key           text,
    state         zirbana.state not null default 'waiting',
    attempt       int not null default 0 check (attempt >= 0),
    delivery      uuid,
    lease_until   timestamptz,
    lease_version text,
    run_version   text,
    replayed      int not null default 0,
    visible_at    timestamptz not null,
    enqueued_at   timestamptz not null,
    finished_at   timestamptz,
    dead_cause    zirbana.cause,
    cancelled     boolean not null default false,
    stream_group  text,
    stream_position bigint,
    check ((delivery is null) = (lease_until is null)),
    check (state = 'waiting' or delivery is null),
    check ((state = 'waiting') = (finished_at is null)),
    check ((state = 'dead') = (dead_cause is not null))
);

create table zirbana.settlement (
    job         uuid not null,
    delivery    uuid not null,
    next        text not null,
    delay       interval,
    recorded_at timestamptz not null default statement_timestamp(),
    primary key (job, delivery)
);

create table zirbana.code_version (
    queue   text not null,
    version text not null,
    first   timestamptz not null,
    primary key (queue, version)
);


create table zirbana.outbox (
    position   bigint generated always as identity,
    id         uuid primary key,
    queue      text not null,
    message    json not null,
    headers    zirbana.headers not null default '{}',
    key        text,
    event      text,
    delay      interval,
    sent_at    timestamptz not null default clock_timestamp(),
    digest     bytea not null,
    acked_at   timestamptz,
    accepted   bigint,
    parked_at  timestamptz,
    check (acked_at is null or parked_at is null)
);

create table zirbana.high (
    one      boolean primary key default true check (one),
    accepted bigint not null default 0
);

create table zirbana.received (
    id          uuid primary key,
    origin      uuid not null,
    queue       text not null,
    sequence    bigint not null,
    digest      bytea not null,
    job         uuid,
    disposition zirbana.disposition not null,
    accepted    bigint not null
);


create table zirbana.op (
    job      uuid not null references zirbana.job on delete cascade,
    ordinal  int not null,
    kind     zirbana.kind not null,
    name     text not null,
    phase    zirbana.phase not null,
    deadline timestamptz,
    outcome  jsonb,
    primary key (job, ordinal),
    check ((phase = 'completed') = (outcome is not null)),
    check (kind = 'step' or deadline is not null)
);

create table zirbana.event (
    queue   text not null,
    name    text not null,
    payload jsonb not null,
    at      timestamptz not null default clock_timestamp(),
    primary key (queue, name)
);


create table zirbana.intake (
    id      uuid primary key,
    stream  text not null,
    payload json not null,
    headers zirbana.headers not null default '{}',
    at      timestamptz not null
);

create table zirbana.head (
    stream     text primary key,
    number     int generated always as identity unique,
    next       bigint not null default 0,
    width      bigint not null default 200000,
    allocation bigint,
    dropped    bigint not null default 0
);

create table zirbana.log (
    stream   text not null,
    position bigint not null,
    id       uuid not null,
    at       timestamptz not null,
    payload  json not null,
    headers  zirbana.headers not null,
    primary key (stream, position)
) partition by range (stream, position);

create table zirbana.partition (
    stream   text not null,
    low      bigint not null,
    high     bigint,
    relation regclass not null,
    primary key (stream, low)
);

create table zirbana.reader (
    stream     text not null,
    "group"    text not null,
    position   bigint not null,
    reach      bigint,
    token      uuid,
    until      timestamptz,
    attempt    int not null default 0 check (attempt >= 0),
    retry_at   timestamptz,
    retried    uuid,
    dropped    bigint not null default 0,
    primary key (stream, "group"),
    check ((token is null) = (until is null))
);
