-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.origin as (process text, release text);
create type jobs.consumer as (version text, living_versions text[], takes_new boolean);

create table jobs.worker (
    id            uuid primary key,
    queue         text not null,
    stream_group  text not null default '',
    origin        jobs.origin,
    version       text,
    report        jsonb not null,
    reported_at   timestamptz not null default clock_timestamp(),
    present_until timestamptz not null
) with (fillfactor = 70);

create index worker_present on jobs.worker (queue, stream_group);

create table jobs.draining_origin (
    origin     jobs.origin primary key,
    drained_at timestamptz not null
);

create view jobs.live_worker as
    select w.*, w.report->>'drain' is not null or d.origin is not null as is_leaving from jobs.worker w left join jobs.draining_origin d on d.origin = w.origin where w.present_until > jobs.now();

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [PRESENCE]

create function jobs.record_worker(worker jsonb, lease interval) returns void begin atomic
    insert into jobs.worker (id, queue, stream_group, origin, version, report, reported_at, present_until)
        select w.id, w.queue, coalesce(w."group", ''), w.origin, w.version, worker, clock.at, clock.at + lease
        from jsonb_to_record(worker) w (id uuid, queue text, "group" text, origin jobs.origin, version text) cross join (select jobs.now() as at) clock
        on conflict (id) do update set (report, reported_at, present_until) = (excluded.report, excluded.reported_at, excluded.present_until);
    select jobs.notify_workers(worker->>'queue') where lease = '0';
end;

create function jobs.present_workers(queue text, group_name text default null) returns setof jsonb stable begin atomic
    select w.report || json_object('is_leaving': w.is_leaving, 'drain': case when w.report->>'drain' is not null then json_object(
               'handling_remaining': jobs.duration(greatest(w.reported_at + (w.report #>> '{drain,handling_remaining}')::interval - jobs.now(), '0')),
               'remaining': jobs.duration(w.reported_at + (w.report #>> '{drain,remaining}')::interval - jobs.now())) end returning jsonb)
    from jobs.live_worker w where w.queue = present_workers.queue and (group_name is null or w.stream_group = group_name) order by w.stream_group, w.id;
end;

create function jobs.origins(queue text, group_name text, version text default null) returns jsonb stable return (
    select coalesce(jsonb_agg(distinct w.origin), '[]') from (
        select w.origin, rank() over (order by case when w.present_until > jobs.now() then 'infinity' else w.present_until end desc) as turn from jobs.worker w
        where w.queue = origins.queue and w.stream_group = group_name and w.origin is not null and (origins.version is null or w.version = origins.version)) w where w.turn = 1);

-- --- [VERSIONS]

create function jobs.find_consumer(queue text, group_name text, version text, origin jobs.origin) returns jobs.consumer stable return (
    select row(case when l.leaves and count(*) filter (where not w.is_leaving and w.version = find_consumer.version) > 0 then null else find_consumer.version end,
               coalesce(array_agg(distinct w.version) filter (where w.version is not null), '{}'), not l.leaves or count(*) filter (where not w.is_leaving) = 0)::jobs.consumer
    from (select exists (select from jobs.draining_origin o where o.origin = find_consumer.origin) as leaves) l
        left join jobs.live_worker w on w.queue = find_consumer.queue and w.stream_group = group_name group by l.leaves);

create function jobs.is_available(waiting jobs.job, consumer jobs.consumer) returns boolean stable
    return case when waiting.routed or waiting.run_version = any(consumer.living_versions) then waiting.run_version = consumer.version else consumer.takes_new end
       and (waiting.ordering_key is null or jobs.is_next(waiting));

-- --- [DRAINS]

create function jobs.open_work() returns setof jsonb stable set enable_seqscan = off begin atomic
    with clock as materialized (select jobs.now() as at), counted as (
        select j.queue, j.stream_group, j.run_version as version, c.at, count(*) as runs, count(*) filter (where jobs.is_leased(j, c.at)) as leased,
               count(*) filter (where jobs.is_suspended(j, c.at)) as suspended,
               min(greatest(j.visible_at, c.at)) filter (where j.delivery is null and j.visible_at < 'infinity') as next_visible
        from clock c cross join jobs.job j where j.outcome is null and j.run_version is not null or j.delivery is not null group by j.queue, j.stream_group, j.run_version, c.at
    )
    select jsonb_build_object('queue', n.queue, 'group', nullif(n.stream_group, ''), 'version', n.version, 'leased', n.leased, 'suspended', n.suspended, 'waiting', n.runs - n.leased - n.suspended,
                              'next_visible', jobs.duration(n.next_visible - n.at), 'origins', jobs.origins(n.queue, n.stream_group, n.version)) from counted n;
end;

create function jobs.drain(leaving jsonb, returned jsonb default '[]') returns setof jsonb begin atomic
    delete from jobs.draining_origin d using jsonb_populate_recordset(null::jobs.origin, returned) o where d.origin = o;
    insert into jobs.draining_origin (origin, drained_at) select o, jobs.now() from jsonb_populate_recordset(null::jobs.origin, leaving) o
        on conflict (origin) do update set drained_at = excluded.drained_at;
    select jobs.notify_workers(w.queue) from (select distinct w.queue from jobs.worker w join jsonb_populate_recordset(null::jobs.origin, returned || leaving) o on w.origin = o) w;
    select w from jobs.open_work() w where leaving <> '[]';
end;
