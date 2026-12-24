create or replace function jobs.finished_through(held jobs.consumer_group) returns bigint language sql stable as $$
    select coalesce(min(j.stream_position), held.position) from jobs.job j where j.queue = held.stream and j.stream_group = held.name and j.finished_at is null
$$;

create or replace function jobs.unblocks(ended jobs.job) returns boolean language sql stable as $$
    select unblocks.ended.ordering_key is not null or exists (
        select from jobs.consumer_group g join jobs.stream s on s.name = g.stream
        where g.stream = unblocks.ended.queue and g.name = unblocks.ended.stream_group and g.position - unblocks.ended.stream_position >= s.partition_size)
$$;

create or replace function jobs.has_unread(held jobs.consumer_group) returns boolean language sql stable as $$
    select (held.position < s.next_position or exists (select from jobs.stream_buffer b where b.stream = s.name and held.position = s.next_position))
       and held.position - jobs.finished_through(held) < s.partition_size
    from jobs.stream s where s.name = held.stream
$$;

create or replace function jobs.append_records(stream text) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    target jobs.stream;
    tail bigint;
    horizon bigint;
    part text;
    given int;
begin
    select * into target from jobs.stream h where h.name = append_records.stream for update skip locked;
    if not found then
        return 0;
    end if;
    select coalesce(max(p.end_position), target.next_position),
           coalesce(min(p.end_position) filter (where p.end_position > target.next_position), target.next_position + target.partition_size) + 2 * target.partition_size into tail, horizon
        from jobs.stream_partition p where p.stream = target.name;
    while tail < horizon loop
        part := format('stream_record_%s_%s', target.number, tail);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', part);
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part, target.name, tail, target.name, tail + target.partition_size);
        insert into jobs.stream_partition (stream, first_position, end_position, relation) values (target.name, tail, tail + target.partition_size, format('jobs.%I', part)::regclass);
        tail := tail + target.partition_size;
    end loop;
    with due as (select b.id from jobs.stream_buffer b where b.stream = target.name order by b.sent_at, b.id limit least(1000, tail - target.next_position)),
         gone as (delete from jobs.stream_buffer b using due d where b.id = d.id returning b.*)
    insert into jobs.stream_record (stream, position, id, key, sent_at, payload, headers)
        select target.name, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.key, g.sent_at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    if given > 0 then
        update jobs.stream h set next_position = h.next_position + given where h.name = target.name;
        perform jobs.notify_workers(target.name);
    end if;
    return given;
end $$;

create or replace function jobs.resolve_position(stream text, from_start boolean, at_position bigint) returns bigint language sql stable as $$
    select coalesce(case when resolve_position.at_position is not null then greatest(resolve_position.at_position, 0) end,
                    case when resolve_position.from_start then (select min(l.position) from jobs.stream_record l where l.stream = resolve_position.stream) end, h.next_position)
    from jobs.stream h where h.name = resolve_position.stream
$$;

create or replace function jobs.feed_group(stream text, group_name text, wanted int, from_start boolean, at_position bigint) returns void language plpgsql as $$
#variable_conflict use_column
declare
    paused boolean := (jobs.require_local_queue(feed_group.stream, true)).paused;
    held jobs.consumer_group;
    first_retained bigint;
begin
    perform from jobs.queue q where q.name = feed_group.stream for key share;
    if exists (select from jobs.stream_buffer b where b.stream = feed_group.stream) then
        perform jobs.append_records(feed_group.stream);
    end if;
    insert into jobs.consumer_group as g (stream, name, position)
        values (feed_group.stream, feed_group.group_name, jobs.resolve_position(feed_group.stream, feed_group.from_start, feed_group.at_position))
        on conflict (stream, name) do select for update returning g.* into held;
    if paused or not jobs.has_unread(held) then
        return;
    end if;
    first_retained := coalesce((select min(r.position) from jobs.stream_record r where r.stream = feed_group.stream and r.position >= held.position),
                               (select s.next_position from jobs.stream s where s.name = feed_group.stream));
    with unread as materialized (
        select r.* from jobs.stream_record r where r.stream = feed_group.stream and r.position >= first_retained order by r.position limit feed_group.wanted
    ), fed as (
        insert into jobs.job as j (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select md5(r.id::text || '/' || held.name)::uuid, r.stream, r.payload, r.headers, jobs.now(), r.sent_at, held.name, r.position, r.key from unread r
        on conflict (id) do update set attempt = 0, replayed = 0, visible_at = excluded.visible_at, finished_at = null, outcome = null where j.finished_at is not null
    )
    update jobs.consumer_group g
        set position = advanced.position, dropped_records = g.dropped_records + (advanced.position - held.position - advanced.retained)
        from (select coalesce(max(r.position) + 1, first_retained) as position, count(*) as retained from unread r) advanced
        where g.stream = feed_group.stream and g.name = feed_group.group_name;
end $$;

create or replace function jobs.move_group(stream text, group_name text, target bigint) returns boolean language sql as $$
    select from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name for update;
    with idle as (
        select j.id from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null and (j.delivery is null or j.visible_at <= jobs.now()) for update skip locked
    ), free as (
        select g.* from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name
           and (select count(*) from idle) = (select count(*) from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null)
    ), cleared as (
        delete from jobs.job j using free g where j.queue = g.stream and j.stream_group = g.name and (j.finished_at is null or move_group.target is null)
    ), removed as (
        delete from jobs.consumer_group g using free f where move_group.target is null and g.stream = f.stream and g.name = f.name
    ), moved as (
        update jobs.consumer_group g set position = move_group.target from free f where move_group.target is not null and g.stream = f.stream and g.name = f.name returning g.stream
    )
    select exists (select from free) from (select count(*) from (select jobs.notify_workers(m.stream) from moved m) notified) woken
$$;
