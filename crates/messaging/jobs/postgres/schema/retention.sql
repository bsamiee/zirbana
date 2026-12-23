create or replace function jobs.expired_partitions() returns table (stream text, first_position bigint, detach text) language sql as $$
    with parts as (
        select p.stream, p.first_position, p.end_position, p.relation, h.next_position, h.max_bytes, q.retention,
               i.inhrelid is null as detached, coalesce(i.inhdetachpending, false) as pending, pg_total_relation_size(p.relation) as bytes
        from jobs.stream_partition p join jobs.stream h on h.name = p.stream join jobs.queue q on q.name = p.stream
        left join pg_inherits i on i.inhrelid = p.relation and i.inhparent = 'jobs.stream_record'::regclass
    ), ranked as (
        select p.*, sum(p.bytes) over (partition by p.stream order by p.first_position desc) as newer_bytes from parts p
    )
    select r.stream, r.first_position,
           case when r.detached then null
                when r.pending then format('alter table jobs.stream_record detach partition %s finalize', r.relation)
                else format('alter table jobs.stream_record detach partition %s concurrently', r.relation) end
    from ranked r
    where r.detached or r.pending
       or (r.end_position <= r.next_position
           and (not exists (select from jobs.stream_record l where l.stream = r.stream and l.position >= r.first_position and l.position < r.end_position
                            and l.sent_at >= statement_timestamp() - r.retention)
                or r.newer_bytes > r.max_bytes))
    order by r.stream, r.first_position
$$;

create or replace function jobs.drop_partition(stream text, first_position bigint) returns bigint language plpgsql as $$
declare
    held jobs.stream_partition;
    unread bigint;
begin
    delete from jobs.stream_partition p where p.stream = drop_partition.stream and p.first_position = drop_partition.first_position returning * into held;
    if not found then
        raise exception 'stream % holds no partition from position %', drop_partition.stream, drop_partition.first_position using errcode = 'undefined_table';
    end if;
    if exists (select from pg_inherits i where i.inhrelid = held.relation and i.inhparent = 'jobs.stream_record'::regclass) then
        raise exception 'partition % is still attached', held.relation using errcode = 'object_not_in_prerequisite_state';
    end if;
    execute format('select count(*) from %s where position >= (select min(r.position) from jobs.consumer_group r where r.stream = %L)',
                   held.relation, drop_partition.stream) into unread;
    update jobs.stream h set dropped_records = h.dropped_records + unread where h.name = drop_partition.stream;
    execute format('drop table %s', held.relation);
    return unread;
end $$;

create or replace function jobs.delete_expired(out deleted_jobs int, out deleted_signals int, out deleted_messages int, out deleted_records int) language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    finished uuid[] := '{}';
    sends uuid[] := '{}';
    queues text[] := '{}';
    names text[] := '{}';
    settled uuid[] := '{}';
    deliveries uuid[] := '{}';
    cleared text[];
    positions bigint[];
    ended record;
    receipt record;
    acked record;
    emission record;
    logged record;
    entry record;
    expired_through bigint;
    removed int;
    unread int;
begin
    for ended in select j.id, pg_column_size(j.*) as size from jobs.job j join jobs.queue q on q.name = j.queue
                 where j.state <> 'waiting' and j.finished_at <= clock_timestamp() - q.retention
                 order by j.finished_at for update of j skip locked loop
        exit when spent > 0 and spent + ended.size > budget;
        finished := finished || ended.id;
        spent := spent + ended.size;
    end loop;
    delete from jobs.job j where j.id = any(finished);
    get diagnostics deleted_jobs = row_count;
    spent := 0;
    for receipt in select r.job, r.delivery, pg_column_size(r.*) as size from jobs.attempt_result r
                   where r.recorded_at < statement_timestamp() - jobs.retention_horizon(null)
                   order by r.recorded_at for update skip locked loop
        exit when spent > 0 and spent + receipt.size > budget;
        settled := settled || receipt.job;
        deliveries := deliveries || receipt.delivery;
        spent := spent + receipt.size;
    end loop;
    delete from jobs.attempt_result s using unnest(settled, deliveries) due (job, delivery) where (s.job, s.delivery) = (due.job, due.delivery);
    spent := 0;
    for emission in select e.queue, e.name, pg_column_size(e.*) as size from jobs.signal e join jobs.queue q on q.name = e.queue
                    where e.sent_at < clock_timestamp() - q.retention
                      and not exists (select from jobs.workflow_step o join jobs.job j on j.id = o.job
                                      where j.queue = e.queue and j.state = 'waiting' and o.kind = 'wait' and o.status = 'pending' and o.name = e.name)
                    order by e.sent_at for update of e skip locked loop
        exit when spent > 0 and spent + emission.size > budget;
        queues := queues || emission.queue;
        names := names || emission.name;
        spent := spent + emission.size;
    end loop;
    delete from jobs.signal e using unnest(queues, names) d (queue, name) where e.queue = d.queue and e.name = d.name;
    get diagnostics deleted_signals = row_count;
    spent := 0;
    for acked in with retiring as materialized (
                     select q.name, q.remote_restore_window from jobs.queue q where exists (
                         select from jobs.outbox o where o.queue = q.name and o.acknowledged_at < clock_timestamp() - jobs.retention_horizon(q.remote_restore_window)
                     ) for no key update skip locked
                 ) select o.id, pg_column_size(o.*) as size from jobs.outbox o join retiring q on q.name = o.queue
                 where o.acknowledged_at < clock_timestamp() - jobs.retention_horizon(q.remote_restore_window)
                 order by o.acknowledged_at for update of o skip locked loop
        exit when spent > 0 and spent + acked.size > budget;
        sends := sends || acked.id;
        spent := spent + acked.size;
    end loop;
    with gone as (delete from jobs.outbox o where o.id = any(sends) returning o.queue, o.position)
    select coalesce(array_agg(g.queue), '{}'), coalesce(array_agg(g.position), '{}') into cleared, positions from gone g;
    deleted_messages := cardinality(positions);
    update jobs.queue q set pruned_through = greatest(q.pruned_through, d.deleted)
        from (select u.queue, max(u.position) as deleted from unnest(cleared, positions) u (queue, position) group by u.queue) d where q.name = d.queue;
    deleted_records := 0;
    for logged in select h.name as stream, h.next_position, q.retention,
                         coalesce((select max(p.first_position) from jobs.stream_partition p
                                   where p.stream = h.name and p.first_position <= h.next_position and p.end_position > h.next_position), h.next_position) as first_position
                  from jobs.stream h join jobs.queue q on q.name = h.name
                  where q.remote_app is null order by h.name for update of h loop
        spent := 0;
        expired_through := null;
        for entry in select l.position, l.sent_at, pg_column_size(l.*) as size from jobs.stream_record l
                     where l.stream = logged.stream and l.position >= logged.first_position and l.position < logged.next_position order by l.position loop
            exit when entry.sent_at >= clock_timestamp() - logged.retention or (spent > 0 and spent + entry.size > budget);
            expired_through := entry.position;
            spent := spent + entry.size;
        end loop;
        with gone as (delete from jobs.stream_record l where l.stream = logged.stream and l.position >= logged.first_position and l.position <= expired_through returning l.position)
        select count(*), count(*) filter (where g.position >= (select min(r.position) from jobs.consumer_group r where r.stream = logged.stream))
            into removed, unread from gone g;
        update jobs.stream h set dropped_records = h.dropped_records + unread where h.name = logged.stream and unread > 0;
        deleted_records := deleted_records + removed;
    end loop;
end $$;
