create or replace function jobs.append_records(stream text) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    target jobs.stream;
    first bigint;
    part text;
    given int;
begin
    select h.* into target from jobs.stream h
        where h.name = append_records.stream and exists (select from jobs.stream_buffer b where b.stream = h.name) for update skip locked;
    if not found then
        return 0;
    end if;
    for first in select generate_series(coalesce(max(p.end_position), target.next_position), target.next_position + target.partition_size - 1, target.partition_size)
                 from jobs.stream_partition p where p.stream = target.name loop
        part := format('stream_record_%s_%s', target.number, first);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', part);
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part, target.name, first, target.name, first + target.partition_size);
        insert into jobs.stream_partition (stream, first_position, end_position, relation) values (target.name, first, first + target.partition_size, format('jobs.%I', part)::regclass);
    end loop;
    with due as (select b.id from jobs.stream_buffer b where b.stream = target.name order by b.sent_at, b.id limit least(1000, target.partition_size)),
         gone as (delete from jobs.stream_buffer b using due d where b.id = d.id returning b.*)
    insert into jobs.stream_record (stream, position, id, key, sent_at, payload, headers)
        select g.stream, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.key, g.sent_at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update jobs.stream h set next_position = h.next_position + given where h.name = target.name;
    return given;
end $$;

create or replace function jobs.finished_through(held jobs.consumer_group) returns bigint language sql stable as $$
    select coalesce(min(j.stream_position), held.position) from jobs.job j where j.queue = held.stream and j.stream_group = held.name and j.stream_group <> '' and j.finished_at is null
$$;

create or replace function jobs.has_unread(held jobs.consumer_group) returns boolean language sql stable as $$
    select (held.position < s.next_position or exists (select from jobs.stream_buffer b where b.stream = s.name offset greatest(held.position - s.next_position, 0)))
       and held.position - jobs.finished_through(held) < s.partition_size
    from jobs.stream s where s.name = held.stream
$$;

create or replace function jobs.ordering_lock(stream text, group_name text, ordering_key text) returns bigint language sql stable as $$
    select hashtextextended(jsonb_build_array('jobs.ordering', ordering_lock.stream, ordering_lock.group_name, ordering_lock.ordering_key)::text, 0)
$$;

create or replace function jobs.resolve_position(stream text, from_start boolean, at_position bigint) returns bigint language plpgsql as $$
begin
    perform from jobs.stream h where h.name = resolve_position.stream and not resolve_position.from_start and resolve_position.at_position is null for update;
    while found and jobs.append_records(resolve_position.stream) > 0 loop
    end loop;
    return (select coalesce(resolve_position.at_position, case when resolve_position.from_start then (select min(r.position) from jobs.stream_record r where r.stream = h.name) end, h.next_position)
            from jobs.stream h where h.name = resolve_position.stream);
end $$;

create or replace function jobs.feed_group(stream text, group_name text, wanted int, from_start boolean, at_position bigint) returns void
    language plpgsql as $$
#variable_conflict use_column
declare
    held jobs.consumer_group;
    paused boolean;
    batch int;
begin
    select g.* into held from jobs.consumer_group g where g.stream = feed_group.stream and g.name = feed_group.group_name;
    if found and not jobs.has_unread(held) then
        return;
    end if;
    perform from jobs.queue q where q.name = feed_group.stream for key share;
    paused := (jobs.require_local_queue(feed_group.stream, true)).paused;
    perform jobs.append_records(h.name) from jobs.stream h where h.name = feed_group.stream and (held.position + feed_group.wanted <= h.next_position) is not true;
    select g.* into held from jobs.consumer_group g where g.stream = feed_group.stream and g.name = feed_group.group_name for update;
    if not found then
        insert into jobs.consumer_group as g (stream, name, position)
            values (feed_group.stream, feed_group.group_name, jobs.resolve_position(feed_group.stream, feed_group.from_start, feed_group.at_position))
            on conflict (stream, name) do select for update returning g.* into held;
    end if;
    if paused or not jobs.has_unread(held) then
        return;
    end if;
    batch := (select least(case when exists (select from jobs.job j join jobs.stream_record r on r.stream = held.stream and r.position = held.position
                                             where j.queue = held.stream and j.stream_group = held.name and j.ordering_key = r.key and j.finished_at is null)
                                then greatest(feed_group.wanted, 1000) else feed_group.wanted * 10 end, s.partition_size - held.position + jobs.finished_through(held))
              from jobs.stream s where s.name = held.stream);
    with unread as materialized (
        select r.*, md5(r.id::text || '/' || held.name)::uuid as job
        from jobs.stream_record r where r.stream = held.stream and r.position >= held.position order by r.position limit batch
    ), blocking as (
        update jobs.job j set visible_at = j.visible_at where j.id = any(array(
            select latest.id from (select distinct u.key from unread u where u.key is not null) k cross join lateral (
                select e.id from jobs.job e where e.queue = held.stream and e.stream_group = held.name and e.ordering_key = k.key and e.finished_at is null
                order by e.stream_position desc limit 1 for no key update skip locked) latest)) returning j.ordering_key
    ), unfed as (
        select distinct on (u.job) u.* from unread u where (select j.id from jobs.job j where j.id = u.job) is null order by u.job, u.position
    ), fed as (
        insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select u.job, u.stream, u.payload, u.headers,
                   case when u.key is not null and (row_number() over (partition by u.key order by u.position) > 1 or u.key in (select b.ordering_key from blocking b))
                        then 'infinity' else clock.at + row_number() over (order by u.position) * interval '1 microsecond' end,
                   u.sent_at, held.name, u.position, u.key
            from unfed u cross join (select jobs.now() as at) clock order by u.position
    )
    update jobs.consumer_group g
        set position = advanced.position, dropped_records = g.dropped_records + (advanced.position - held.position - advanced.retained)
        from (select coalesce(max(u.position) + 1, (select greatest(s.next_position, held.position) from jobs.stream s where s.name = held.stream)) as position, count(*) as retained
              from unread u) advanced
        where g.stream = held.stream and g.name = held.name;
end $$;

create or replace function jobs.move_group(stream text, group_name text, target bigint) returns boolean language sql as $$
    select from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name for update;
    with idle as (
        select j.id from jobs.job j
        where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null and (j.delivery is null or j.visible_at <= (select jobs.now())) for update skip locked
    ), free as (
        select g.* from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name
           and (select count(*) from idle) = (select count(*) from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null)
    ), passed as (
        select i.id from idle i union all
        select j.id from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is not null and j.stream_position >= coalesce(move_group.target, 0)
    ), cleared as (
        delete from jobs.job j using passed p where j.id = p.id and exists (select from free) and (j.delivery is null or j.visible_at <= (select jobs.now()))
    ), removed as (
        delete from jobs.consumer_group g using free f where move_group.target is null and g.stream = f.stream and g.name = f.name
    ), moved as (
        update jobs.consumer_group g set position = move_group.target from free f where move_group.target is not null and g.stream = f.stream and g.name = f.name returning g.stream
    )
    select exists (select from free) from (select count(*) from (select jobs.notify_workers(m.stream) from moved m) notified) woken
$$;
