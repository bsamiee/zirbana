create or replace function zirbana.doomed() returns table (stream text, low bigint, detach text) language sql as $$
    with parts as (
        select p.stream, p.low, p.high, p.relation, h.next, h.allocation, q.retention,
               i.inhrelid is null as detached, coalesce(i.inhdetachpending, false) as pending, pg_total_relation_size(p.relation) as bytes
        from zirbana.partition p join zirbana.head h on h.stream = p.stream join zirbana.queue q on q.name = p.stream
        left join pg_inherits i on i.inhrelid = p.relation and i.inhparent = 'zirbana.log'::regclass
    ), ranked as (
        select p.*, sum(p.bytes) over (partition by p.stream order by p.low desc) as newer_bytes from parts p
    )
    select r.stream, r.low,
           case when r.detached then null
                when r.pending then format('alter table zirbana.log detach partition %s finalize', r.relation)
                else format('alter table zirbana.log detach partition %s concurrently', r.relation) end
    from ranked r
    where r.detached or r.pending
       or (r.high <= r.next
           and (coalesce((select l.at from zirbana.log l where l.stream = r.stream and l.position >= r.low and l.position < r.high order by l.position desc limit 1), '-infinity')
                    < clock_timestamp() - r.retention
                or r.newer_bytes > r.allocation))
    order by r.stream, r.low
$$;

create or replace function zirbana.dropped(stream text, low bigint) returns bigint language plpgsql as $$
declare
    held zirbana.partition;
    unread bigint;
begin
    delete from zirbana.partition p where p.stream = dropped.stream and p.low = dropped.low returning * into held;
    if not found then
        raise exception 'stream % holds no log table from position %', dropped.stream, dropped.low using errcode = 'undefined_table';
    end if;
    if exists (select from pg_inherits i where i.inhrelid = held.relation and i.inhparent = 'zirbana.log'::regclass) then
        raise exception 'partition % is still attached to the log', held.relation using errcode = 'object_not_in_prerequisite_state';
    end if;
    execute format('select count(*) from %s where position >= (select min(r.position) from zirbana.reader r where r.stream = %L)',
                   held.relation, dropped.stream) into unread;
    update zirbana.head h set dropped = h.dropped + unread where h.stream = dropped.stream;
    execute format('drop table %s', held.relation);
    return unread;
end $$;

create or replace function zirbana.sweep(out jobs int, out events int, out outbox int, out log int) language plpgsql as $$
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
    reach bigint;
    removed int;
    unread int;
begin
    for ended in select j.id, pg_column_size(j.*) as size from zirbana.job j join zirbana.queue q on q.name = j.queue
                 where j.state <> 'waiting' and j.finished_at <= clock_timestamp() - q.retention order by j.finished_at loop
        exit when spent > 0 and spent + ended.size > budget;
        finished := finished || ended.id;
        spent := spent + ended.size;
    end loop;
    delete from zirbana.job j where j.id = any(finished);
    get diagnostics jobs = row_count;
    spent := 0;
    for receipt in select r.job, r.delivery, pg_column_size(r.*) as size from zirbana.settlement r
                   where r.recorded_at < statement_timestamp() - zirbana.horizon(null)
                   order by r.recorded_at for update skip locked loop
        exit when spent > 0 and spent + receipt.size > budget;
        settled := settled || receipt.job;
        deliveries := deliveries || receipt.delivery;
        spent := spent + receipt.size;
    end loop;
    delete from zirbana.settlement s using unnest(settled, deliveries) due (job, delivery) where (s.job, s.delivery) = (due.job, due.delivery);
    spent := 0;
    for emission in select e.queue, e.name, pg_column_size(e.*) as size from zirbana.event e join zirbana.queue q on q.name = e.queue
                    where e.at < clock_timestamp() - q.retention
                      and not exists (select from zirbana.op o join zirbana.job j on j.id = o.job
                                      where j.queue = e.queue and j.state = 'waiting' and o.kind = 'wait' and o.phase = 'pending' and o.name = e.name)
                    order by e.at loop
        exit when spent > 0 and spent + emission.size > budget;
        queues := queues || emission.queue;
        names := names || emission.name;
        spent := spent + emission.size;
    end loop;
    delete from zirbana.event e using unnest(queues, names) d (queue, name) where e.queue = d.queue and e.name = d.name;
    get diagnostics events = row_count;
    spent := 0;
    for acked in select o.id, pg_column_size(o.*) as size from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                 where o.acked_at < clock_timestamp() - zirbana.horizon(q.home_window) order by o.acked_at loop
        exit when spent > 0 and spent + acked.size > budget;
        sends := sends || acked.id;
        spent := spent + acked.size;
    end loop;
    with gone as (delete from zirbana.outbox o where o.id = any(sends) returning o.queue, o.position)
    select coalesce(array_agg(g.queue), '{}'), coalesce(array_agg(g.position), '{}') into cleared, positions from gone g;
    outbox := cardinality(positions);
    update zirbana.queue q set mark = greatest(q.mark, least(d.deleted, coalesce((select min(o.position) - 1 from zirbana.outbox o where o.queue = q.name), d.deleted)))
        from (select u.queue, max(u.position) as deleted from unnest(cleared, positions) u (queue, position) group by u.queue) d where q.name = d.queue;
    log := 0;
    for logged in select h.stream, h.next, coalesce((select max(p.low) from zirbana.partition p where p.stream = h.stream and p.low <= h.next and p.high > h.next), h.next) as low, q.retention from zirbana.head h join zirbana.queue q on q.name = h.stream
                  where q.receiver is null order by h.stream for update of h loop
        spent := 0;
        reach := null;
        for entry in select l.position, l.at, pg_column_size(l.*) as size from zirbana.log l
                     where l.stream = logged.stream and l.position >= logged.low and l.position < logged.next order by l.position loop
            exit when entry.at >= clock_timestamp() - logged.retention or (spent > 0 and spent + entry.size > budget);
            reach := entry.position;
            spent := spent + entry.size;
        end loop;
        with gone as (delete from zirbana.log l where l.stream = logged.stream and l.position >= logged.low and l.position <= reach returning l.position)
        select count(*), count(*) filter (where g.position >= (select min(r.position) from zirbana.reader r where r.stream = logged.stream))
            into removed, unread from gone g;
        update zirbana.head h set dropped = h.dropped + unread where h.stream = logged.stream and unread > 0;
        log := log + removed;
    end loop;
end $$;
