-- --- [TYPES] ---------------------------------------------------------------------------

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

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [ERRORS]

create function jobs.refuse(code text, reason text) returns boolean language plpgsql as $$
begin
    raise exception '%', refuse.reason using errcode = refuse.code;
end $$;

-- --- [CLOCK]

create function jobs.now() returns timestamptz language plpgsql stable as $$
begin
    return (select greatest(clock_timestamp() + i.clock_offset, i.clock_read_at) from jobs.installation i);
end $$;

create function jobs.microseconds(length interval) returns bigint immutable return (extract(epoch from length) * 1000000)::bigint;
create function jobs.duration(length interval) returns text immutable return jobs.microseconds(length)::text || 'us';

-- --- [LOCKS]

create function jobs.lock_id(variadic parts text[]) returns bigint stable return hashtextextended(to_json(array_prepend('jobs.', parts))::text, 0);

create function jobs.prepare_write() returns void language plpgsql as $$
begin
    perform case current_setting('synchronous_commit') when 'off' then set_config('synchronous_commit', 'on', true) end,
            set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true);
end $$;

-- --- [NOTIFICATIONS]

create function jobs.channel(queue text) returns text stable return md5(concat_ws('/', 'jobs.ready', queue));
create function jobs.notify_workers(queue text) returns void return pg_notify(jobs.channel(queue), queue);
create function jobs.notify_relay(remote_queue text) returns void return pg_notify(jobs.channel(null), remote_queue);

-- --- [SCHEDULES]

create function jobs.run_schedules(runs boolean) returns boolean begin atomic
    with changed as (update jobs.installation i set schedules_from = case when runs then clock_timestamp() else 'infinity' end where (i.schedules_from < 'infinity') <> runs returning i.one)
    select exists (select from changed);
end;

-- --- [RESTORES]

create function jobs.record_recoverable_since(since timestamptz) returns void begin atomic
    with changed as (update jobs.installation i set recoverable_since = since where i.recoverable_since is distinct from since returning i.one)
    select jobs.notify_workers('') from changed;
end;

-- --- [MEMORY]

create function jobs.fits(turn bigint, bytes bigint) returns boolean stable return turn = 1 or bytes <= pg_size_bytes(current_setting('work_mem'));
