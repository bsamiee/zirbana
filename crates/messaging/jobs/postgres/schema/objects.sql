create type jobs.job_outcome as enum ('done', 'cancelled', 'failed', 'attempts', 'expired', 'diverged', 'invalid');
create type jobs.lease_status as enum ('applied', 'busy', 'lost', 'diverged');
create type jobs.operation_kind as enum ('step', 'effect', 'sleep', 'wait');
create type jobs.conflict_resolution as enum ('requeue', 'discard');
create type jobs.history as enum ('keep', 'discard');
create type jobs.stage as enum ('sending', 'reserved', 'frozen', 'closing', 'serving', 'arrived');
create type jobs.lease_grant as (id uuid, delivery uuid, attempt int, enqueued timestamptz, deadline timestamptz, remaining bigint, headers jsonb, payload json, "position" bigint);
create type jobs.route_answer as enum ('served', 'moved', 'missing', 'foreign');
create type jobs.route as (queue text, route uuid, receiver uuid, is_stream boolean, answer jobs.route_answer, destination text, retention interval, recoverable_since timestamptz, accepted bigint, pruned bigint);
create type jobs.consumer as (version text, living_versions text[], staying_versions text[], is_leaving boolean);
create domain jobs.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');

create table jobs.installation (
    one               boolean primary key default true check (one),
    origin            uuid not null default uuidv7(),
    recoverable_since timestamptz,
    schedules_from    timestamptz not null default '-infinity',
    clock_offset      interval not null default '0',
    clock_read_at     timestamptz not null default clock_timestamp(),
    floor_sampled_at  timestamptz,
    floor_writers     text[]
);

create table jobs.queue (
    name                     text primary key,
    address                  text,
    stream                   boolean not null default false,
    stage                    jobs.stage not null,
    stored                   boolean not null generated always as (stage >= 'closing') stored,
    peer                     uuid,
    destination              text,
    route                    uuid not null default uuidv7(),
    former                   jsonb not null default '{}',
    retention                interval,
    recoverable_since        timestamptz,
    visible_from             timestamptz not null default '-infinity',
    buffered_from            timestamptz not null default '-infinity',
    senders                  text[] not null default '{}',
    pruned_through           bigint not null default 0,
    receipts_pruned_through  bigint not null default 0,
    pruned_accepted_position bigint not null default 0,
    paused                   boolean not null default false,
    retired                  boolean not null default false,
    check (stage = 'sending' or (peer is null) = (stage = 'serving')),
    check (not stored or destination is null and recoverable_since is null and retention is not null)
);

create table jobs.schedule (
    queue             text not null references jobs.queue(name),
    name              text not null,
    last_scheduled_at timestamptz not null,
    primary key (queue, name)
);

create table jobs.job (
    id                      uuid primary key,
    queue                   text not null,
    message                 json not null,
    headers                 jobs.headers not null default '{}',
    key                     text,
    key_retention           interval,
    attempt                 int not null default 0 check (attempt >= 0),
    delivery                uuid,
    settled                 uuid,
    lease_version           text,
    run_version             text,
    routed                  boolean not null default false,
    visible_at              timestamptz not null,
    suspended               boolean not null default false,
    deadline                timestamptz,
    deadline_after          interval,
    enqueued_at             timestamptz not null,
    finished_at             timestamptz,
    outcome                 jobs.job_outcome,
    stream_group            text not null default '',
    stream_position         bigint,
    ordering_key            text,
    failure                 text,
    has_pending_effects     boolean not null default false,
    dead_letter_released_at timestamptz,
    check ((stream_group = '') = (stream_position is null)),
    check ((deadline is null) = (deadline_after is null)),
    check (finished_at is null or delivery is null and not suspended),
    check (delivery is null or not suspended),
    check ((finished_at is null) = (outcome is null)),
    check (finished_at is not null or not has_pending_effects)
);

create table jobs.key_claim (
    queue      text not null references jobs.queue(name),
    key        text not null,
    job        uuid not null,
    expires_at timestamptz,
    primary key (queue, key)
);

create table jobs.worker (
    id             uuid primary key,
    queue          text not null,
    stream_group   text not null default '',
    process        text,
    release        text,
    replica        text,
    version        text,
    slots          int not null,
    settled        bigint not null,
    handled        interval not null,
    handling       uuid[] not null,
    settling       uuid[] not null,
    leasing        boolean not null,
    handling_until timestamptz,
    shutdown_until timestamptz,
    present_until  timestamptz not null,
    check ((process is null) = (release is null)),
    check ((handling_until is null) = (shutdown_until is null))
);

create table jobs.draining_origin (
    process    text not null,
    release    text not null,
    drained_at timestamptz not null,
    primary key (process, release)
);

create table jobs.workflow_step (
    job           uuid not null references jobs.job on delete cascade,
    step          uuid not null,
    parent        uuid,
    kind          jobs.operation_kind not null,
    name          text not null,
    delivery      uuid not null,
    deadline      timestamptz,
    result        jsonb,
    receipt       text,
    primary key (job, step),
    check ((kind in ('sleep', 'wait')) = (deadline is not null)),
    check (kind = 'effect' or receipt is null)
);

create table jobs.signal (
    queue      text not null,
    name       text not null,
    payload    jsonb not null,
    sent_at    timestamptz not null,
    expires_at timestamptz not null,
    primary key (queue, name)
);

create table jobs.outbox (
    position          bigint generated always as identity,
    id                uuid primary key,
    queue             text not null,
    message           json not null,
    headers           jobs.headers not null default '{}',
    key               text,
    key_retention     interval,
    signal            text,
    delay             interval,
    deadline          interval,
    sent_at           timestamptz not null default clock_timestamp(),
    digest            bytea not null,
    acknowledged_at   timestamptz,
    accepted_position bigint,
    conflicted_at     timestamptz,
    refusal           text,
    check (acknowledged_at is null or conflicted_at is null),
    check ((conflicted_at is null) = (refusal is null))
);

create table jobs.inbox_position (
    origin      uuid not null,
    queue       text not null,
    seen        bigint not null default 0,
    accepted    bigint not null default 0,
    pruned      bigint not null default 0,
    reported_at timestamptz,
    primary key (origin, queue)
);

create table jobs.inbox (
    id              uuid not null,
    origin          uuid not null,
    queue           text not null,
    outbox_position bigint not null,
    digest          bytea not null,
    primary key (id, origin),
    unique (origin, queue, outbox_position)
);

create table jobs.stream (
    name           text primary key,
    generation     uuid not null default uuidv7(),
    next_position  bigint not null default 0,
    stored_bytes   bigint not null default 0,
    partition_size bigint not null check (partition_size > 0),
    max_bytes      bigint
);

create table jobs.stream_start (
    stream    text primary key,
    position  bigint not null default 0,
    stored_at timestamptz,
    bytes     bigint not null default 0
);

create table jobs.stream_buffer (
    id          uuid primary key,
    stream      text not null,
    key         text,
    payload     json not null,
    headers     jobs.headers not null default '{}',
    sent_at     timestamptz not null,
    buffered_at timestamptz not null
);

create table jobs.stream_record (
    stream    text not null,
    position  bigint not null,
    id        uuid not null,
    key       text,
    sent_at   timestamptz not null,
    stored_at timestamptz not null,
    payload   json not null,
    headers   jobs.headers not null,
    bytes     int not null,
    primary key (stream, position)
);

create table jobs.consumer_group (
    stream          text not null,
    name            text not null check (name <> ''),
    position        bigint not null,
    unfinished_from bigint not null default 0,
    dropped_records bigint not null default 0,
    primary key (stream, name)
);

create index job_ready on jobs.job (queue, stream_group, visible_at, id) where finished_at is null;
create index job_ordered on jobs.job (queue, stream_group, ordering_key, stream_position) where finished_at is null and ordering_key is not null;
create unique index job_ordered_delivery on jobs.job (queue, stream_group, ordering_key) where delivery is not null and ordering_key is not null;
create unique index job_leased on jobs.job (queue, stream_group, delivery) include (visible_at) where delivery is not null;
create index job_suspended on jobs.job (queue, stream_group, visible_at) where suspended;
create index job_run on jobs.job (queue, stream_group, run_version, visible_at) where finished_at is null and run_version is not null;
create index job_deadline on jobs.job (queue, deadline) where finished_at is null and deadline is not null;
create index job_position on jobs.job (queue, stream_group, stream_position) where finished_at is null and stream_group <> '';
create index key_claim_expiry on jobs.key_claim (expires_at) where expires_at is not null;
create index job_expiring on jobs.job (queue, finished_at) where finished_at is not null and not (has_pending_effects or outcome >= 'failed' and dead_letter_released_at is null);
create index job_dead on jobs.job (queue, finished_at, id) include (stream_group) where has_pending_effects or outcome >= 'failed';
create index job_dead_key on jobs.job (queue, (coalesce(key, ordering_key)), finished_at, id) where (has_pending_effects or outcome >= 'failed') and coalesce(key, ordering_key) is not null;
create index worker_present on jobs.worker (queue, stream_group, present_until);
create index workflow_step_waiting on jobs.workflow_step (name) where kind = 'wait' and result is null;
create index workflow_step_pending on jobs.workflow_step (job) where kind = 'effect' and result is null;
create index workflow_step_parent on jobs.workflow_step (job, (coalesce(parent, job)));
create index signal_expiry on jobs.signal (expires_at);
create index outbox_open on jobs.outbox (queue, position) where acknowledged_at is null and conflicted_at is null;
create index outbox_position on jobs.outbox (queue, position);
create index outbox_acknowledged on jobs.outbox (queue, acknowledged_at) where acknowledged_at is not null;
create index outbox_accepted on jobs.outbox (queue, accepted_position) where accepted_position is not null;
create index outbox_conflicts on jobs.outbox (queue, conflicted_at, id) where conflicted_at is not null;
create index stream_buffer_order on jobs.stream_buffer (stream, buffered_at, id);
