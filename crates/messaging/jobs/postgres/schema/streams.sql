create or replace function jobs.append_records(stream text) returns int language plpgsql as $$
declare
    target jobs.stream;
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken uuid[] := '{}';
    bound bigint;
    tail bigint;
    horizon bigint;
    part text;
    entry record;
    given int;
begin
    perform jobs.require_local_queue(append_records.stream, true);
    select * into target from jobs.stream h where h.name = append_records.stream for update;
    select coalesce(max(p.end_position), target.next_position),
           coalesce(min(p.end_position) filter (where p.end_position > target.next_position), target.next_position + target.partition_size) + 2 * target.partition_size into tail, horizon
        from jobs.stream_partition p where p.stream = append_records.stream;
    while tail < horizon loop
        bound := tail + target.partition_size;
        part := format('stream_record_%s_%s', target.number, tail);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', part);
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part, append_records.stream, tail, append_records.stream, bound);
        insert into jobs.stream_partition (stream, first_position, end_position, relation) values (append_records.stream, tail, bound, format('jobs.%I', part)::regclass);
        tail := bound;
    end loop;
    for entry in select i.id, octet_length(i.payload::text)::bigint + octet_length(i.headers::text) + pg_column_size(i.id) + pg_column_size(i.sent_at) as size
                 from jobs.stream_buffer i where i.stream = append_records.stream order by i.sent_at, i.id loop
        exit when cardinality(taken) = tail - target.next_position or (spent > 0 and spent + entry.size > budget);
        taken := taken || entry.id;
        spent := spent + entry.size;
    end loop;
    with gone as (delete from jobs.stream_buffer i where i.id = any(taken) returning i.id, i.key, i.sent_at, i.payload, i.headers)
    insert into jobs.stream_record (stream, position, id, key, sent_at, payload, headers)
        select append_records.stream, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.key, g.sent_at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update jobs.stream h set next_position = h.next_position + given where h.name = append_records.stream;
    if given > 0 then
        perform jobs.notify_workers(append_records.stream);
    end if;
    return given;
end $$;

create or replace function jobs.resolve_position(stream text, from_start boolean, at_position bigint) returns bigint language sql stable as $$
    select coalesce(case when resolve_position.at_position is not null then greatest(resolve_position.at_position, 0) end,
                    case when resolve_position.from_start then (select min(l.position) from jobs.stream_record l where l.stream = resolve_position.stream) end, h.next_position)
    from jobs.stream h where h.name = resolve_position.stream
$$;

create or replace function jobs.lease_records(stream text, group_name text, attempts int, wanted int, lease interval, version text, from_start boolean, at_position bigint)
    returns table (id uuid, delivery uuid, attempt int, enqueued_at timestamptz, headers jsonb, message json, stream_position bigint) language plpgsql as $$
#variable_conflict use_column
declare
    held jobs.consumer_group;
    first_retained bigint;
    taken int;
begin
    return query select * from jobs.lease(lease_records.stream, lease_records.attempts, lease_records.wanted, lease_records.lease, lease_records.version, lease_records.group_name);
    get diagnostics taken = row_count;
    if taken = lease_records.wanted then
        return;
    end if;
    perform from jobs.queue q where q.name = lease_records.stream for key share;
    perform jobs.require_local_queue(lease_records.stream, true);
    insert into jobs.consumer_group (stream, name, position)
        values (lease_records.stream, lease_records.group_name, jobs.resolve_position(lease_records.stream, lease_records.from_start, lease_records.at_position)) on conflict do nothing;
    select * into held from jobs.consumer_group g where g.stream = lease_records.stream and g.name = lease_records.group_name for update;
    if not jobs.has_unread(held) or (select q.paused from jobs.queue q where q.name = lease_records.stream) then
        return;
    end if;
    first_retained := coalesce((select min(r.position) from jobs.stream_record r where r.stream = lease_records.stream and r.position >= held.position),
                               (select s.next_position from jobs.stream s where s.name = lease_records.stream));
    with unread as materialized (
        select r.* from jobs.stream_record r where r.stream = lease_records.stream and r.position >= first_retained order by r.position limit lease_records.wanted - taken
    ), fed as (
        insert into jobs.job as j (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select md5(r.id::text || '/' || held.name)::uuid, r.stream, r.payload, r.headers, jobs.visible_after(null), r.sent_at, held.name, r.position, r.key from unread r
        on conflict (id) do update set state = 'waiting', attempt = 0, delivery = null, lease_until = null, replayed = 0, visible_at = excluded.visible_at, finished_at = null, dead_cause = null, cancelled = false
            where j.state <> 'waiting'
    )
    update jobs.consumer_group g
        set position = advanced.position, dropped_records = g.dropped_records + (advanced.position - held.position - advanced.retained)
        from (select coalesce(max(r.position) + 1, first_retained) as position, count(*) as retained from unread r) advanced
        where g.stream = lease_records.stream and g.name = lease_records.group_name;
    return query select * from jobs.lease(lease_records.stream, lease_records.attempts, lease_records.wanted - taken, lease_records.lease, lease_records.version, lease_records.group_name);
end $$;

create or replace function jobs.clear_group(stream text, group_name text) returns boolean language plpgsql as $$
begin
    perform jobs.require_local_queue(clear_group.stream, true);
    perform from jobs.consumer_group g where g.stream = clear_group.stream and g.name = clear_group.group_name for update;
    if not found or (select count(*) from jobs.job j where j.queue = clear_group.stream and j.stream_group = clear_group.group_name and j.state = 'waiting')
                  > (with idle as (select from jobs.job j where j.queue = clear_group.stream and j.stream_group = clear_group.group_name and j.state = 'waiting'
                                   and (j.lease_until is null or j.lease_until <= clock_timestamp()) for update skip locked)
                     select count(*) from idle) then
        return false;
    end if;
    delete from jobs.job j where j.queue = clear_group.stream and j.stream_group = clear_group.group_name and j.state = 'waiting';
    return true;
end $$;

create or replace function jobs.seek(stream text, group_name text, from_start boolean, at_position bigint) returns boolean language plpgsql as $$
begin
    if not jobs.clear_group(seek.stream, seek.group_name) then
        return false;
    end if;
    update jobs.consumer_group g set position = jobs.resolve_position(seek.stream, seek.from_start, seek.at_position) where g.stream = seek.stream and g.name = seek.group_name;
    perform jobs.notify_workers(seek.stream);
    return true;
end $$;

create or replace function jobs.delete_group(stream text, group_name text) returns boolean language plpgsql as $$
begin
    if not jobs.clear_group(delete_group.stream, delete_group.group_name) then
        return false;
    end if;
    delete from jobs.job j where j.queue = delete_group.stream and j.stream_group = delete_group.group_name;
    delete from jobs.consumer_group g where g.stream = delete_group.stream and g.name = delete_group.group_name;
    return true;
end $$;
