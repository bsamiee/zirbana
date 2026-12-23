create table jobs.installation (
    one              boolean primary key default true check (one),
    origin           uuid not null default uuidv7(),
    restore_window   interval not null default '0',
    floor_sampled_at timestamptz,
    floor_writers    text[]
);

create table jobs.queue (
    name                  text primary key,
    stream                boolean not null default false,
    remote_app            text,
    retention             interval not null default '7 days',
    remote_restore_window interval not null default '0',
    visible_from          timestamptz not null default '-infinity',
    senders               text[] not null default '{}',
    relayed_through       bigint not null default 0,
    last_scheduled_at     timestamptz,
    paused                boolean not null default false,
    check (remote_app is null or senders = '{}')
);

create table jobs.job (
    id              uuid primary key,
    queue           text not null,
    message         json not null,
    headers         jobs.headers not null default '{}',
    key             text,
    state           jobs.job_state not null default 'waiting',
    attempt         int not null default 0 check (attempt >= 0),
    delivery        uuid,
    lease_until     timestamptz,
    lease_version   text,
    run_version     text,
    replayed        int not null default 0,
    visible_at      timestamptz not null,
    enqueued_at     timestamptz not null,
    finished_at     timestamptz,
    dead_cause      jobs.dead_letter_cause,
    cancelled       boolean not null default false,
    stream_group    text,
    stream_position bigint,
    check ((delivery is null) = (lease_until is null)),
    check (state = 'waiting' or delivery is null),
    check ((state = 'waiting') = (finished_at is null)),
    check ((state = 'dead') = (dead_cause is not null))
);

create table jobs.attempt_result (
    job         uuid not null,
    delivery    uuid not null,
    disposition text not null,
    delay       interval,
    recorded_at timestamptz not null default statement_timestamp(),
    primary key (job, delivery)
);

create table jobs.worker_version (
    queue           text not null,
    version         text not null,
    first_leased_at timestamptz not null,
    primary key (queue, version)
);

create table jobs.workflow_step (
    job      uuid not null references jobs.job on delete cascade,
    position int not null,
    kind     jobs.operation_kind not null,
    name     text not null,
    status   jobs.step_status not null,
    deadline timestamptz,
    result   jsonb,
    primary key (job, position),
    check ((status = 'completed') = (result is not null)),
    check (kind = 'step' or deadline is not null)
);

create table jobs.signal (
    queue   text not null,
    name    text not null,
    payload jsonb not null,
    sent_at timestamptz not null default clock_timestamp(),
    primary key (queue, name)
);

create table jobs.outbox (
    position          bigint generated always as identity,
    id                uuid primary key,
    queue             text not null,
    message           json not null,
    headers           jobs.headers not null default '{}',
    key               text,
    signal            text,
    delay             interval,
    sent_at           timestamptz not null default clock_timestamp(),
    digest            bytea not null,
    acknowledged_at   timestamptz,
    accepted_position bigint,
    conflicted_at     timestamptz,
    check (acknowledged_at is null or conflicted_at is null)
);

create table jobs.inbox_position (
    one      boolean primary key default true check (one),
    position bigint not null default 0
);

create table jobs.inbox (
    id              uuid primary key,
    origin          uuid not null,
    queue           text not null,
    outbox_position bigint not null,
    digest          bytea not null,
    job             uuid,
    outcome         jobs.relay_outcome not null,
    position        bigint not null
);

create table jobs.stream (
    name            text primary key,
    number          int generated always as identity unique,
    next_position   bigint not null default 0,
    partition_size  bigint not null check (partition_size > 0),
    max_bytes       bigint,
    dropped_records bigint not null default 0
);

create table jobs.stream_buffer (
    id      uuid primary key,
    stream  text not null,
    payload json not null,
    headers jobs.headers not null default '{}',
    sent_at timestamptz not null
);

create table jobs.stream_record (
    stream   text not null,
    position bigint not null,
    id       uuid not null,
    sent_at  timestamptz not null,
    payload  json not null,
    headers  jobs.headers not null,
    primary key (stream, position)
) partition by range (stream, position);

create table jobs.stream_partition (
    stream         text not null,
    first_position bigint not null,
    end_position   bigint not null,
    relation       regclass not null,
    primary key (stream, first_position)
);

create table jobs.consumer_group (
    stream            text not null,
    name              text not null,
    position          bigint not null,
    delivered_through bigint,
    token             uuid,
    leased_until      timestamptz,
    attempt           int not null default 0 check (attempt >= 0),
    retry_at          timestamptz,
    retried_delivery  uuid,
    dropped_records   bigint not null default 0,
    primary key (stream, name),
    check ((token is null) = (leased_until is null))
);
