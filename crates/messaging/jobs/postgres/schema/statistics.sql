-- --- [OPERATIONS] ----------------------------------------------------------------------

create function jobs.backlog(most int) returns setof jsonb stable set enable_seqscan = off set enable_bitmapscan = off begin atomic
    with clock as materialized (select jobs.now() as at)
    select json_object(
        'queue': r.name, 'group': nullif(r.stream_group, ''), 'ready': available.count,
        'leased': (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_leased(j, clock.at)),
        'oldest_ready': case when available.count > 0 then jobs.duration(greatest(clock.at - ready.oldest, clock_timestamp() - unread.oldest, '0')) end,
        'next_visible': (select jobs.duration(j.visible_at - clock.at) from jobs.job j where not (r.queue).paused and j.queue = r.name and j.stream_group = r.stream_group and j.finished_at is null
                         and j.visible_at > clock.at and j.visible_at < 'infinity' and j.delivery is null order by j.visible_at limit 1),
        'mean_attempt': (select jobs.duration(sum(v.mean * v.weight) / sum(v.weight) * interval '1 second') from (
                             select extract(epoch from sum((w.report->>'handled')::interval)) / sum((w.report->>'settled')::bigint) as mean,
                                    power(0.5, row_number() over (order by max(w.present_until) desc)) as weight
                             from jobs.worker w where w.queue = r.name and w.stream_group = r.stream_group and w.report->>'settled' <> '0' group by w.version) v),
        'origins': jobs.origins(r.name, r.stream_group), 'workers': array(select jobs.present_workers(r.name, r.stream_group)) returning jsonb)
    from clock cross join jobs.reader r cross join jobs.ready_jobs(r.queue, r.stream_group, null, clock.at, most) ready
        left join jobs.unread(r.consumer_group, most) unread on true
        cross join lateral (select case when (r.queue).paused then 0 else least(ready.count + coalesce(unread.count, 0), most) end as count) available
    where (r.queue).stage = 'serving';
end;

create function jobs.statistics(queue_name text default null) returns json stable begin atomic
    with clock as materialized (select jobs.now() as at), reader as materialized (
        select r.*, (r.queue).paused, (r.queue).retired, open.unfinished, open.ready, jobs.duration(clock.at - open.oldest) as oldest_ready,
               (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_leased(j, clock.at)) as leased,
               (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_suspended(j, clock.at)) as suspended,
               (select count(*) from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and jobs.is_dead_letter(j, r.queue)) as dead
        from clock cross join jobs.reader r cross join lateral (
            select count(*) as unfinished, count(*) filter (where j.visible_at between (r.queue).visible_from and clock.at) as ready,
                   min(j.visible_at) filter (where j.visible_at between (r.queue).visible_from and clock.at) as oldest
            from jobs.job j where j.queue = r.name and j.stream_group = r.stream_group and j.finished_at is null) open
        where queue_name is null or r.name = queue_name
    )
    select json_object(
        'at': statement_timestamp(),
        'runs_schedules': (select i.schedules_from < 'infinity' from jobs.installation i),
        'queues': json_array(
            select json_object('name': r.name, 'paused': r.paused, 'retired': r.retired, 'ready': r.ready,
                               'delayed': r.unfinished - r.ready - r.leased - r.suspended, 'leased': r.leased, 'suspended': r.suspended, 'dead': r.dead, 'oldest_ready': r.oldest_ready)
            from reader r where r.stream_group = '' order by r.name),
        'streams': json_array(
            select json_object('name': q.name, 'paused': q.paused, 'retired': q.retired, 'next_position': h.next_position, 'partition_size': h.partition_size,
                               'pending': (select count(*) from jobs.stream_buffer b where b.stream = q.name))
            from jobs.stream h join jobs.queue q on q.name = h.stream where queue_name is null or q.name = queue_name order by q.name),
        'consumer_groups': json_array(
            select json_object('stream': r.name, 'name': r.stream_group, 'paused': r.paused, 'position': (r.consumer_group).position,
                               'oldest_unfinished': nullif(f.position, (r.consumer_group).position), 'dropped': (r.consumer_group).dropped_records, 'leased': r.leased, 'dead': r.dead,
                               'blocked': (r.consumer_group).position >= f.position + h.partition_size,
                               'lag': r.unfinished + greatest(h.next_position + (select count(*) from jobs.stream_buffer b where b.stream = h.stream) - (r.consumer_group).position, 0))
            from reader r join jobs.stream h on h.stream = r.name cross join lateral (select jobs.finished_through(r.consumer_group) as position) f order by r.name, r.stream_group),
        'outboxes': json_array(
            select json_object('queue': q.name, 'destination': q.destination, 'is_relayed': exists (
                                   select from pg_catalog.pg_locks l join pg_catalog.pg_database d on d.oid = l.database and d.datname = current_database()
                                   where l.locktype = 'advisory' and l.granted and l.objsubid = 1 and (l.classid::bigint << 32) | l.objid::bigint = jobs.lock_id('relay', q.destination)),
                               'pending': o.pending, 'conflicts': o.conflicts, 'oldest_pending': jobs.duration(statement_timestamp() - o.oldest))
            from jobs.queue q cross join lateral (
                select count(*) filter (where o.refusal is null) as pending, count(o.refusal) as conflicts, min(least(o.sent_at, statement_timestamp())) filter (where o.refusal is null) as oldest
                from jobs.outbox o where o.queue = q.name and (o.settled_at is null or o.refusal is not null)) o
            where (not q.stored or o.conflicts > 0) and (queue_name is null or q.name = queue_name) order by q.name),
        'workers': json_array(select w.worker from jobs.queue q cross join jobs.present_workers(q.name) with ordinality w (worker, turn)
                              where queue_name is null or q.name = queue_name order by q.name, w.turn));
end;
