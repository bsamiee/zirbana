create or replace function jobs.present_workers(queue text, group_name text default null) returns setof jsonb language sql stable as $$
    select jsonb_build_object(
        'id', w.id, 'queue', w.queue, 'group', nullif(w.stream_group, ''), 'version', w.version, 'origin', case when w.process is not null then jsonb_build_object('process', w.process, 'release', w.release) end,
        'replica', w.replica, 'slots', w.slots, 'settled', w.settled, 'handled', jobs.duration(w.handled), 'handling', w.handling, 'settling', w.settling, 'is_leasing', w.leasing, 'is_leaving', l.is_leaving,
        'drain', case when w.shutdown_until is not null then jsonb_build_object('handling_remaining', jobs.duration(greatest(w.handling_until - jobs.now(), '0')),
                                                                                'remaining', jobs.duration(w.shutdown_until - jobs.now())) end)
    from jobs.live_workers(present_workers.queue, present_workers.group_name) l cross join lateral (select (l.worker).*) w order by w.stream_group, w.shutdown_until, w.id
$$;

create or replace function jobs.origins(queue text, group_name text, version text default null) returns jsonb language sql stable as $$
    select coalesce(jsonb_agg(distinct jsonb_build_object('process', w.process, 'release', w.release)), '[]') from (
        select w.process, w.release, rank() over (order by case when w.present_until > jobs.now() then 'infinity' else w.present_until end desc) as turn from jobs.worker w
        where w.queue = origins.queue and w.stream_group = origins.group_name and w.process is not null and (origins.version is null or w.version = origins.version)) w where w.turn = 1
$$;

create or replace function jobs.record_worker(worker jsonb, lease interval) returns void language sql as $$
    insert into jobs.worker (id, queue, stream_group, process, release, replica, version, slots, settled, handled, handling, settling, leasing, handling_until, shutdown_until, present_until)
        select w.id, w.queue, coalesce(w."group", ''), w.origin->>'process', w.origin->>'release', w.replica, w.version, w.slots, w.settled, w.handled, w.handling, w.settling, w.is_leasing,
               clock.at + (w.drain->>'handling_remaining')::interval, clock.at + (w.drain->>'remaining')::interval, clock.at + record_worker.lease
        from jsonb_to_record(record_worker.worker) w (id uuid, queue text, "group" text, origin jsonb, replica text, version text, slots int, settled bigint, handled interval, handling uuid[], settling uuid[],
                                                      is_leasing boolean, drain jsonb) cross join (select jobs.now() as at) clock
        on conflict (id) do update set (slots, settled, handled, handling, settling, leasing, handling_until, shutdown_until, present_until)
            = (excluded.slots, excluded.settled, excluded.handled, excluded.handling, excluded.settling, excluded.leasing, excluded.handling_until, excluded.shutdown_until, excluded.present_until);
    select jobs.notify_workers(record_worker.worker->>'queue') where record_worker.lease = '0'
$$;

create or replace function jobs.open_work() returns setof jsonb language sql stable set enable_seqscan = off as $$
    with clock as materialized (select jobs.now() as at),
    run as (
        select j.queue, j.stream_group, j.run_version as version, j.delivery, j.visible_at, jobs.is_leased(j, c.at) as is_leased, jobs.is_suspended(j, c.at) as is_suspended
        from clock c cross join jobs.job j where j.finished_at is null and j.run_version is not null
        union all select j.queue, j.stream_group, null, j.delivery, j.visible_at, jobs.is_leased(j, c.at), false from clock c cross join jobs.job j where j.delivery is not null and j.run_version is null
    ), counted as (
        select r.queue, r.stream_group, r.version, count(*) as runs, count(*) filter (where r.is_leased) as leased, count(*) filter (where r.is_suspended) as suspended,
               min(r.visible_at) filter (where r.delivery is null and r.visible_at < 'infinity') as next_visible from run r group by r.queue, r.stream_group, r.version
    )
    select jsonb_build_object('queue', n.queue, 'group', nullif(n.stream_group, ''), 'version', n.version, 'leased', n.leased, 'suspended', n.suspended, 'waiting', n.runs - n.leased - n.suspended,
                              'next_visible', jobs.duration(greatest(n.next_visible - c.at, case when n.next_visible is not null then interval '0' end)),
                              'origins', jobs.origins(n.queue, n.stream_group, n.version))
    from counted n cross join clock c
$$;

create or replace function jobs.drain(leaving jsonb, returned jsonb default '[]') returns setof jsonb language sql as $$
    delete from jobs.draining_origin d using jsonb_to_recordset(drain.returned) o (process text, release text) where (d.process, d.release) = (o.process, o.release);
    insert into jobs.draining_origin (process, release, drained_at) select o.process, o.release, jobs.now() from jsonb_to_recordset(drain.leaving) o (process text, release text)
        on conflict (process, release) do update set drained_at = excluded.drained_at;
    select jobs.notify_workers(w.queue) from (select distinct w.queue from jobs.worker w join jsonb_to_recordset(drain.returned || drain.leaving) o (process text, release text) on (w.process, w.release) = (o.process, o.release)) w;
    select w from jobs.open_work() w where drain.leaving <> '[]'
$$;

create or replace function jobs.unread_records(held jobs.consumer_group, most int, out count bigint, out oldest timestamptz) language sql stable as $$
    select h.next_position - stored.first + buffered.count, coalesce((select r.sent_at from jobs.page(h.name, stored.first, least(h.next_position - stored.first, 1)) r), buffered.oldest)
    from jobs.stream h cross join lateral (select jobs.oldest_position(h.name, least(held.position, h.next_position)) as first) stored cross join lateral (
        select count(*), min(b.sent_at) as oldest from (select b.sent_at from jobs.stream_buffer b where b.stream = h.name order by b.buffered_at, b.id offset greatest(held.position - h.next_position, 0) limit unread_records.most) b) buffered
    where h.name = held.stream
$$;

create or replace function jobs.backlog(most int) returns setof jsonb language sql stable set enable_seqscan = off set enable_bitmapscan = off as $$
    select jsonb_build_object(
        'queue', r.name, 'group', nullif(r.stream_group, ''), 'ready', available.count, 'leased', (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_leased(j, clock.at)),
        'oldest_ready', case when available.count > 0 then jobs.duration(greatest(clock.at - ready.oldest, clock_timestamp() - unread.oldest, '0')) end,
        'next_visible', (select jobs.duration(j.visible_at - clock.at) from jobs.job j where not r.paused and j.queue = r.name and j.stream_group = r.stream_group and j.finished_at is null
                         and j.visible_at > clock.at and j.visible_at < 'infinity' and j.delivery is null order by j.visible_at limit 1),
        'mean_attempt', (select jobs.duration(sum(v.mean * v.weight) / sum(v.weight) * interval '1 second') from (
                             select extract(epoch from sum(w.handled)) / sum(w.settled) as mean, power(0.5, row_number() over (order by max(w.present_until) desc)) as weight
                             from jobs.worker w where w.queue = r.name and w.stream_group = r.stream_group and w.settled > 0 group by w.version) v),
        'origins', jobs.origins(r.name, r.stream_group), 'workers', array(select jobs.present_workers(r.name, r.stream_group)))
    from (select jobs.now() as at) clock cross join (
        select r.queue, r.held, (r.queue).name, (r.queue).paused, coalesce((r.held).name, '') as stream_group from jobs.readers() r where jobs.is_open(r.queue)
    ) r cross join lateral jobs.ready_jobs(r.queue, r.stream_group, null, clock.at, backlog.most) ready left join lateral jobs.unread_records(r.held, backlog.most) unread on true
        cross join lateral (select case when r.paused then 0 else least(ready.count + coalesce(unread.count, 0), backlog.most) end as count) available
$$;

create or replace function jobs.statistics(queue_name text default null) returns json language sql stable as $$
    with reader as materialized (
        select r.name, r.paused, r.retired, r.stream_group, r.held, ready.count as ready, jobs.duration(clock.at - ready.oldest) as oldest_ready, counts.*
        from (select jobs.now() as at) clock cross join (
            select r.queue, r.held, (r.queue).name, (r.queue).paused, (r.queue).retired, coalesce((r.held).name, '') as stream_group from jobs.readers(queue_name) r
        ) r cross join lateral jobs.ready_jobs(r.queue, r.stream_group, null, clock.at, null) ready cross join lateral (select
            (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and j.finished_at is null) as unfinished,
            (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_leased(j, clock.at)) as leased,
            (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_suspended(j, clock.at)) as suspended,
            (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_dead_letter(j, r.queue)) as dead) counts
    ), relay as materialized (
        select (l.classid::bigint << 32) | l.objid::bigint as id from pg_catalog.pg_locks l join pg_catalog.pg_database d on d.oid = l.database and d.datname = current_database()
        where l.locktype = 'advisory' and l.granted and l.objsubid = 1
    )
    select json_build_object(
        'at', statement_timestamp(),
        'runs_schedules', (select i.schedules_from < 'infinity' from jobs.installation i),
        'queues', array(select row_to_json(counts) from (
            select r.name, r.paused, r.retired, r.ready, r.unfinished - r.ready - r.leased - r.suspended as delayed, r.leased, r.suspended, r.dead, r.oldest_ready from reader r where r.stream_group = '') counts order by counts.name),
        'streams', array(select row_to_json(counts) from (
            select q.name, q.paused, q.retired, s.next_position, s.partition_size, (select count(*) from jobs.stream_buffer b where b.stream = q.name) as pending
            from jobs.stream s join jobs.queue q on q.name = s.name where queue_name is null or q.name = queue_name) counts order by counts.name),
        'consumer_groups', array(select row_to_json(counts) from (
            select r.name as stream, r.stream_group as name, r.paused, (r.held).position, nullif(jobs.finished_through(r.held), (r.held).position) as oldest_unfinished,
                   (r.held).dropped_records as dropped, r.leased, r.dead, (r.held).position >= jobs.feed_limit(r.held) as blocked,
                   r.unfinished + greatest(s.next_position + (select count(*) from jobs.stream_buffer b where b.stream = s.name) - (r.held).position, 0) as lag
            from reader r join jobs.stream s on s.name = r.name) counts order by counts.stream, counts.name),
        'outboxes', array(select row_to_json(counts) from (
            select q.name as queue, q.destination, jobs.lock_id('relay', q.destination) in (select r.id from relay r) as is_relayed, sent.pending, (select count(*) from jobs.outbox o where o.queue = q.name and o.conflicted_at is not null) as conflicts,
                   jobs.duration(statement_timestamp() - sent.oldest) as oldest_pending
            from jobs.queue q cross join lateral (
                select count(*) as pending, min(least(o.sent_at, statement_timestamp())) as oldest from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null) sent
            where (not q.stored or exists (select from jobs.outbox o where o.queue = q.name and o.conflicted_at is not null)) and (queue_name is null or q.name = queue_name)) counts order by counts.queue),
        'workers', array(select w.worker from jobs.queue q cross join lateral jobs.present_workers(q.name) with ordinality w (worker, turn) where queue_name is null or q.name = queue_name order by q.name, w.turn))
$$;
