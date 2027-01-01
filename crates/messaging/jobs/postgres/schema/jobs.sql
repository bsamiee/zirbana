-- --- [TYPES] ---------------------------------------------------------------------------

-- --- [MESSAGES]

create domain jobs.payload as json check (value is null or value::jsonb is not null);
create domain jobs.message_key as text check (case when octet_length(value) > 1024 then jobs.refuse('JB003', format('a key has up to 1024 bytes, unlike one of %s', octet_length(value))) end);
create domain jobs.delay as interval check (case when value not between '0' and '365000 days' then jobs.refuse('JB003', format('a delay lasts up to 365000 days, unlike %s', value)) end);
create domain jobs.time_limit as interval
    check (case when value not between '1 microsecond' and '365000 days' then jobs.refuse('JB003', format('a time limit lasts from a microsecond to 365000 days, unlike %s', value)) end);
create domain jobs.key_retention as jobs.time_limit
    check (case when extract(year from value) <> 0 or extract(month from value) <> 0 then jobs.refuse('JB003', format('a key is retained for days and not for %s', value)) end);

create type jobs.message as (
    id            uuid,
    queue         text,
    signal        text,
    message       jobs.payload,
    headers       jobs.headers,
    key           jobs.message_key,
    key_retention jobs.key_retention,
    delay         jobs.delay,
    deadline      jobs.time_limit,
    sent_at       timestamptz
);

-- --- [JOBS]

create type jobs.job_outcome as enum ('done', 'cancelled', 'failed', 'attempts', 'expired', 'diverged', 'invalid');

create table jobs.job (
    id                      uuid primary key,
    queue                   text not null,
    message                 jobs.payload not null,
    headers                 jobs.headers not null default '{}',
    key                     jobs.message_key,
    key_retention           jobs.key_retention,
    attempt                 int not null default 0 check (attempt >= 0),
    delivery                uuid,
    settled                 uuid,
    lease_version           text,
    run_version             text,
    routed                  boolean not null default false,
    visible_at              timestamptz not null,
    suspended               boolean not null default false,
    deadline                timestamptz,
    deadline_after          jobs.time_limit,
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
    check (num_nonnulls(delivery, nullif(suspended, false), finished_at) <= 1),
    check ((finished_at is null) = (outcome is null)),
    check (finished_at is not null or not has_pending_effects)
);

create index job_ready on jobs.job (queue, stream_group, visible_at, id) where finished_at is null;
create index job_ordered on jobs.job (queue, stream_group, ordering_key, stream_position) where finished_at is null and ordering_key is not null;
create unique index job_ordered_delivery on jobs.job (queue, stream_group, ordering_key) where delivery is not null and ordering_key is not null;
create unique index job_leased on jobs.job (queue, stream_group, delivery) include (visible_at) where delivery is not null;
create index job_suspended on jobs.job (queue, stream_group, visible_at) where suspended;
create index job_run on jobs.job (queue, stream_group, run_version) where outcome is null and run_version is not null;
create index job_deadline on jobs.job (queue, deadline) where finished_at is null and deadline is not null;
create index job_position on jobs.job (queue, stream_group, stream_position) where finished_at is null and stream_group <> '';
create index job_expiring on jobs.job (queue, finished_at) where finished_at is not null and not (has_pending_effects or outcome >= 'failed' and dead_letter_released_at is null);
create index job_dead on jobs.job (queue, finished_at, id) include (stream_group) where has_pending_effects or outcome >= 'failed';
create index job_dead_key on jobs.job (queue, (coalesce(key, ordering_key)), finished_at, id) where (has_pending_effects or outcome >= 'failed') and coalesce(key, ordering_key) is not null;

create table jobs.key_claim (
    queue      text not null references jobs.queue(name),
    key        text not null,
    job        uuid not null,
    expires_at timestamptz,
    primary key (queue, key)
);

create index key_claim_expiry on jobs.key_claim (expires_at) where expires_at is not null;

create table jobs.schedule (
    queue             text not null references jobs.queue(name),
    name              text not null,
    last_scheduled_at timestamptz not null,
    primary key (queue, name)
) with (fillfactor = 70);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [WAITING]

create function jobs.is_ready(waiting jobs.job, visible_from timestamptz, at timestamptz) returns boolean immutable
    return waiting.finished_at is null and waiting.visible_at between visible_from and at;
create function jobs.is_leased(held jobs.job, at timestamptz) returns boolean immutable return held.delivery is not null and held.visible_at > at;
create function jobs.is_suspended(waiting jobs.job, at timestamptz) returns boolean immutable return waiting.suspended and waiting.visible_at > at;

create function jobs.is_next(waiting jobs.job) returns boolean language plpgsql stable as $$
begin
    return waiting.delivery is not null or not exists (
        select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key and e.finished_at is null
            and (e.stream_position < waiting.stream_position or e.delivery is not null) and e.id <> waiting.id);
end $$;

-- --- [FINISHED]

create function jobs.is_dead(finished jobs.job) returns boolean immutable return finished.has_pending_effects or finished.outcome >= 'failed';
create function jobs.is_unresolved(finished jobs.job) returns boolean immutable return finished.has_pending_effects or finished.outcome >= 'failed' and finished.dead_letter_released_at is null;

create function jobs.is_expired(finished jobs.job, held jobs.queue) returns boolean stable return not jobs.is_unresolved(finished)
    and finished.finished_at <= statement_timestamp() - case when held.stream then interval '1 minute' else held.retention end
    and (finished.outcome < 'failed' or finished.finished_at <= statement_timestamp() - held.retention);

create function jobs.is_dead_letter(finished jobs.job, held jobs.queue) returns boolean stable return jobs.is_dead(finished) and not jobs.is_expired(finished, held);

create function jobs.status(queue text, id uuid) returns json stable return (
    select (select case when j.finished_at is null then json_object('pending': json_object('leased': jobs.is_leased(j, jobs.now())))
                        else json_object(case j.outcome when 'done' then 'completed' when 'cancelled' then 'cancelled' else 'failed' end:
                                         json_object('at': j.finished_at, 'cause': j.outcome, 'failure': j.failure)) end
            from jobs.job j where j.queue = q.name and j.id = status.id and (j.dead_letter_released_at is null or jobs.is_dead_letter(j, q)))
    from jobs.find_queue(status.queue, 'read') q);
