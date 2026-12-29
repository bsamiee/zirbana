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
    with gone as (
        delete from jobs.stream_buffer b where b.id = any(array(
            select d.id from jobs.stream_buffer d where d.stream = target.name order by d.sent_at, d.id limit least(1000, target.partition_size))) returning b.*
    )
    insert into jobs.stream_record (stream, position, id, key, sent_at, payload, headers)
        select g.stream, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.key, g.sent_at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update jobs.stream h set next_position = h.next_position + given where h.name = target.name;
    return given;
end $$;

create or replace function jobs.finished_through(held jobs.consumer_group) returns bigint language sql stable as $$
    select coalesce(min(j.stream_position), held.position) from jobs.job j
    where j.queue = held.stream and j.stream_group = held.name and j.stream_group <> '' and j.stream_position >= held.unfinished_from and j.finished_at is null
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
    return (select coalesce(resolve_position.at_position, case when resolve_position.from_start then (select min(p.first_position) from jobs.stream_partition p where p.stream = h.name) end, h.next_position)
            from jobs.stream h where h.name = resolve_position.stream);
end $$;

create or replace function jobs.feed_group(stream text, group_name text, wanted int, from_start boolean, at_position bigint) returns void
    language plpgsql as $$
#variable_conflict use_column
declare
    held jobs.consumer_group;
    unfinished bigint;
    first bigint;
    batch int;
begin
    insert into jobs.consumer_group (stream, name, position)
        select q.name, feed_group.group_name, jobs.resolve_position(q.name, feed_group.from_start, feed_group.at_position) from jobs.queue q
        where q.name = feed_group.stream and q.stream and not exists (select from jobs.consumer_group g where g.stream = q.name and g.name = feed_group.group_name) for key share
        on conflict do nothing;
    select g.* into held from jobs.consumer_group g join jobs.queue q on q.name = g.stream
        where g.stream = feed_group.stream and g.name = feed_group.group_name and not q.paused and jobs.has_unread(g) for update of g for key share of q;
    if not found then
        return;
    end if;
    unfinished := nullif(jobs.finished_through(held), held.position);
    perform jobs.append_records(h.name) from jobs.stream h where h.name = held.stream and held.position + feed_group.wanted > h.next_position;
    select greatest(held.position, least(unfinished + s.partition_size, coalesce(
        (select min(p.first_position) from jobs.stream_partition p where p.stream = s.name and p.end_position > held.position), s.next_position)))
        into first from jobs.stream s where s.name = held.stream;
    unfinished := coalesce(unfinished, first);
    batch := (select least(case when exists (select from jobs.job j join jobs.stream_record r on r.stream = held.stream and r.position = first
                                             where j.queue = held.stream and j.stream_group = held.name and j.ordering_key = r.key and j.finished_at is null)
                                then greatest(feed_group.wanted, 1000) else feed_group.wanted * 10 end, s.partition_size - first + unfinished)
              from jobs.stream s where s.name = held.stream);
    with unread as (
        select r.*, r.key is not null and r.position > min(r.position) over (partition by r.key) as is_behind
        from jobs.stream_record r where r.stream = held.stream and r.position >= first and r.position < first + batch
    ), blocking as (
        update jobs.job j set visible_at = j.visible_at where j.id = any(array(
            select latest.id from (select distinct u.key from unread u where u.key is not null) k cross join lateral (
                select e.id from jobs.job e where e.queue = held.stream and e.stream_group = held.name and e.ordering_key = k.key and e.finished_at is null
                order by e.stream_position desc limit 1 for no key update skip locked) latest)) returning j.ordering_key
    ), fed as (
        insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select md5(concat_ws('/', u.id, u.position, held.name))::uuid, u.stream, u.payload, u.headers,
                   case when u.is_behind or u.key in (select b.ordering_key from blocking b) then 'infinity' else clock.at + (u.position - first) * interval '1 microsecond' end,
                   u.sent_at, held.name, u.position, u.key
            from unread u cross join (select jobs.now() as at) clock order by u.position
    )
    update jobs.consumer_group g
        set position = advanced.position, unfinished_from = unfinished, dropped_records = g.dropped_records + (advanced.position - held.position - advanced.retained)
        from (select coalesce(max(u.position) + 1, first) as position, count(*) as retained
              from unread u) advanced
        where g.stream = held.stream and g.name = held.name;
end $$;

create or replace function jobs.move_group(stream text, group_name text, target bigint) returns text language plpgsql set enable_seqscan = off as $$
declare
    idle bigint;
begin
    perform jobs.require_local_queue(move_group.stream, true);
    perform from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name for update;
    if not found then
        return 'absent';
    end if;
    perform from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null
        and (j.delivery is null or j.visible_at <= jobs.now()) for update skip locked;
    get diagnostics idle = row_count;
    if (select count(*) <> idle or bool_or(exists (select from jobs.pending_effects(j.id))) from jobs.job j
        where j.queue = move_group.stream and j.stream_group = move_group.group_name and j.finished_at is null) then
        return 'busy';
    end if;
    if exists (select from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name
                 and j.outcome >= 'cancelled' and (j.outcome >= 'failed' and j.dead_letter_released_at is null or exists (select from jobs.pending_effects(j.id)))
                 and j.stream_position >= coalesce(move_group.target, 0)) then
        return 'held_dead_letters';
    end if;
    delete from jobs.job j where j.queue = move_group.stream and j.stream_group = move_group.group_name
                             and (j.finished_at is null or j.stream_position >= coalesce(move_group.target, 0));
    update jobs.consumer_group g set position = move_group.target, unfinished_from = move_group.target where g.stream = move_group.stream and g.name = move_group.group_name and move_group.target is not null;
    delete from jobs.consumer_group g where g.stream = move_group.stream and g.name = move_group.group_name and move_group.target is null;
    perform jobs.notify_workers(move_group.stream);
    return 'applied';
end $$;
