create or replace function jobs.await_partitions(stream text, first bigint, most bigint) returns bigint language sql stable as $$
    select sum(pg_relation_size(p.relation)) from jobs.stream_partition p
    where p.stream = await_partitions.stream and not p.retired and p.end_position > await_partitions.first and p.first_position < await_partitions.first + await_partitions.most
$$;

create or replace function jobs.append_records(stream text) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    target jobs.stream;
    first bigint;
    part text;
    clock timestamptz;
    appended int;
begin
    select h.* into target from jobs.queue q join jobs.stream h on h.name = q.name
        where q.name = append_records.stream and q.stored and exists (select from jobs.stream_buffer b where b.stream = h.name) for key share of q skip locked for update of h skip locked;
    if not found then
        return 0;
    end if;
    clock := greatest(clock_timestamp(), jobs.stored_before(target.name, target.next_position));
    for first in select generate_series(coalesce(max(p.end_position), target.next_position), target.next_position + target.partition_size, target.partition_size)
                 from jobs.stream_partition p where p.stream = target.name loop
        part := format('stream_record_%s_%s', target.number, first);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', part);
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part, target.name, first, target.name, first + target.partition_size);
        insert into jobs.stream_partition (stream, first_position, end_position, relation) values (target.name, first, first + target.partition_size, format('jobs.%I', part)::regclass);
    end loop;
    perform jobs.await_partitions(target.name, target.next_position, target.partition_size);
    with taken as (
        select b.id from (
            select b.id, row_number() over ordered as turn, sum(pg_column_size(b.payload)) over ordered as bytes
            from (select * from jobs.stream_buffer b where b.stream = target.name order by b.sent_at, b.id limit least(1000, target.partition_size)) b
            window ordered as (order by b.sent_at, b.id)) b where jobs.fits(b.turn, b.bytes)
    ), gone as (
        delete from jobs.stream_buffer b where b.id = any(array(select t.id from taken t)) returning b.*
    ), stored as (
        insert into jobs.stream_record (stream, position, id, key, sent_at, stored_at, payload, headers)
            select g.stream, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.key, g.sent_at, clock, g.payload, g.headers from gone g
            returning position, sent_at
    ), noted as (
        update jobs.stream_partition p set newest_sent_at = greatest(p.newest_sent_at, (select max(s.sent_at) from stored s where s.position between p.first_position and p.end_position - 1)),
                                           preceding_stored_at = coalesce((select clock from stored s where s.position = p.first_position - 1), p.preceding_stored_at)
            where p.stream = target.name and p.end_position > target.next_position and p.first_position <= target.next_position + (select count(*) from stored)
    )
    update jobs.stream h set next_position = h.next_position + (select count(*) from stored) where h.name = target.name returning h.next_position - target.next_position into appended;
    return appended;
end $$;

create or replace function jobs.append_past(stream text, last_position bigint default null) returns void language plpgsql as $$
begin
    while exists (
        select from jobs.queue q join jobs.stream h on h.name = q.name
            where q.name = append_past.stream and q.stored and (append_past.last_position < h.next_position) is not true and exists (select from jobs.stream_buffer b where b.stream = h.name)
    ) loop
        continue when jobs.append_records(append_past.stream) > 0;
        begin
            perform from jobs.queue q where q.name = append_past.stream for key share;
            perform from jobs.stream h where h.name = append_past.stream for key share;
            raise lock_not_available;
        exception when lock_not_available then
            null;
        end;
    end loop;
end $$;

create or replace function jobs.oldest_position(stream text, from_position bigint default 0) returns bigint language sql stable as $$
    select coalesce((select min(greatest(p.first_position, oldest_position.from_position)) from jobs.stream_partition p
                     where p.stream = h.name and not p.retired and p.first_position < h.next_position and p.end_position > oldest_position.from_position), h.next_position)
    from jobs.stream h where h.name = oldest_position.stream
$$;

create or replace function jobs.resolve_position(stream text, from_start boolean, at_position bigint) returns bigint language plpgsql as $$
begin
    if resolve_position.at_position < 0 then
        raise exception 'positions of stream % begin at 0, unlike %', resolve_position.stream, resolve_position.at_position using errcode = 'JB003';
    end if;
    perform jobs.append_past(resolve_position.stream) where not resolve_position.from_start and resolve_position.at_position is null;
    return (select coalesce(resolve_position.at_position, case when resolve_position.from_start then jobs.oldest_position(h.name) end, h.next_position)
            from jobs.stream h where h.name = resolve_position.stream);
end $$;

create or replace function jobs.page(stream text, first bigint, most bigint) returns setof jobs.stream_record language plpgsql stable set plan_cache_mode = force_custom_plan as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    expected bigint := page.first;
    entry jobs.stream_record;
begin
    perform jobs.await_partitions(page.stream, page.first, page.most);
    for entry in select r.* from jobs.stream_record r where r.stream = page.stream and r.position >= page.first and r.position < page.first + page.most order by r.position loop
        budget := budget - octet_length(entry.payload::text);
        exit when entry.position <> expected or budget < 0 and expected > page.first;
        return next entry;
        expected := expected + 1;
    end loop;
end $$;

create or replace function jobs.stored_before(stream text, at_position bigint) returns timestamptz language sql stable as $$
    select coalesce((select p.preceding_stored_at from jobs.stream_partition p where p.stream = stored_before.stream and p.first_position = stored_before.at_position and not p.retired),
                    (select r.stored_at from jobs.page(stored_before.stream, stored_before.at_position - 1, 1) r))
$$;

create or replace function jobs.position_after(held jobs.stream, below bigint, stored_at timestamptz) returns bigint language sql stable as $$
    select case when position_after.stored_at is null then held.next_position
                else greatest(jobs.oldest_position(held.name), (select r.position + 1 from jobs.stream_record r where r.stream = held.name and r.position < position_after.below and r.stored_at <= position_after.stored_at
                                                                order by r.position desc limit 1)) end
$$;

create or replace function jobs.format_cursor(generation uuid, next_position bigint, stored_at timestamptz) returns text language sql stable as $$
    select concat_ws('/', format_cursor.generation, format_cursor.next_position, (extract(epoch from format_cursor.stored_at) * 1000000)::bigint)
$$;

create or replace function jobs.parse_cursor(stream_cursor text, out generation uuid, out next_position bigint, out stored_at timestamptz) language plpgsql immutable as $$
begin
    generation := split_part(stream_cursor, '/', 1);
    next_position := nullif(split_part(stream_cursor, '/', 2), '')::bigint;
    stored_at := timestamptz 'epoch' + nullif(split_part(stream_cursor, '/', 3), '')::bigint * interval '1 microsecond';
    if next_position < 0 or next_position is null then
        raise data_exception;
    end if;
exception when data_exception then
    raise exception 'a stream cursor comes from `stream_cursor` or `records`, unlike %', stream_cursor using errcode = 'JB003';
end $$;

create or replace function jobs.stream_cursor(stream text, from_start boolean default false, at_position bigint default null) returns text language plpgsql as $$
declare
    named constant jobs.queue := jobs.stored_queue(stream_cursor.stream, true);
    start constant bigint := jobs.resolve_position(named.name, stream_cursor.from_start, stream_cursor.at_position);
begin
    return (select jobs.format_cursor(h.generation, start, jobs.stored_before(h.name, start)) from jobs.stream h where h.name = named.name);
end $$;

create or replace function jobs.records(stream text, after_cursor text, most int default 100) returns json language plpgsql as $$
declare
    named constant jobs.queue := jobs.stored_queue(records.stream, true);
    after record;
begin
    select * into after from jobs.parse_cursor(after_cursor);
    perform jobs.append_past(named.name, after.next_position);
    return (
        select case when seen.is_stored and resume.at = after.next_position then json_build_object('records', (
                        select coalesce(json_agg(json_build_object('cursor', jobs.format_cursor(h.generation, r.position + 1, r.stored_at), 'position', r.position, 'id', r.id, 'key', r.key, 'sent', r.sent_at,
                                                                   'headers', r.headers, 'payload', r.payload) order by r.position), '[]') from jobs.page(h.name, resume.at, most) r))
                    else json_build_object('gap', json_build_object('lost', case when seen.is_stored then resume.at - after.next_position end,
                                                                    'resume', jobs.format_cursor(h.generation, resume.at, jobs.stored_before(h.name, resume.at)))) end
        from jobs.stream h cross join lateral (
            select h.generation = after.generation as is_same, h.generation = after.generation and after.next_position <= h.next_position
                                                               and (after.stored_at <> jobs.stored_before(h.name, after.next_position)) is not true as is_stored) seen
            cross join lateral (select case when seen.is_stored then jobs.oldest_position(h.name, after.next_position)
                                            when seen.is_same then jobs.position_after(h, after.next_position, after.stored_at)
                                            else jobs.oldest_position(h.name) end as at) resume
        where h.name = named.name);
end $$;

create or replace function jobs.finished_through(held jobs.consumer_group) returns bigint language sql stable as $$
    select coalesce(min(j.stream_position), held.position) from jobs.job j
    where j.queue = held.stream and j.stream_group = held.name and j.stream_group <> '' and j.stream_position >= held.unfinished_from and j.finished_at is null
$$;

create or replace function jobs.feed_limit(held jobs.consumer_group) returns bigint language sql stable as $$
    select jobs.finished_through(held) + (select s.partition_size from jobs.stream s where s.name = held.stream)
$$;

create or replace function jobs.unread_since(held jobs.consumer_group) returns timestamptz language sql stable as $$
    select least(case when held.position < s.next_position then coalesce(
                    (select p.newest_sent_at from jobs.stream_partition p where p.stream = s.name and not p.retired and p.end_position > held.position and p.first_position < s.next_position
                     order by p.first_position limit 1), statement_timestamp()) end,
                 (select b.sent_at from jobs.stream_buffer b where b.stream = s.name order by b.sent_at offset greatest(held.position - s.next_position, 0) limit 1))
    from jobs.stream s where s.name = held.stream and held.position < jobs.feed_limit(held)
$$;

create or replace function jobs.ordering_lock(stream text, group_name text, ordering_key text default null) returns bigint language sql stable as $$
    select hashtextextended(jsonb_build_array('jobs.ordering', ordering_lock.stream, ordering_lock.group_name, ordering_lock.ordering_key)::text, 0)
$$;

create or replace function jobs.hold_order(stream text, group_name text, ordering_key text, waits boolean default false) returns boolean language plpgsql as $$
declare
    group_lock constant bigint := jobs.ordering_lock(hold_order.stream, hold_order.group_name);
    key_lock constant bigint := jobs.ordering_lock(hold_order.stream, hold_order.group_name, hold_order.ordering_key);
begin
    case
        when hold_order.ordering_key is null then
            return true;
        when waits then
            perform pg_advisory_xact_lock_shared(group_lock);
            perform pg_advisory_xact_lock(key_lock);
            return true;
        when pg_try_advisory_xact_lock_shared(group_lock) then
            return pg_try_advisory_xact_lock(key_lock);
        else
            return false;
    end case;
end $$;

create or replace function jobs.ready_jobs(named jobs.queue, group_name text, consumer jobs.consumer, at timestamptz, most int, out count bigint, out oldest timestamptz) language sql stable as $$
    select count(*), min(w.visible_at) from (
        select j.visible_at from jobs.job j where j.queue = named.name and j.stream_group = ready_jobs.group_name and jobs.is_ready(j, named.visible_from, ready_jobs.at)
            and (ready_jobs.consumer is null or jobs.is_available(j, ready_jobs.consumer)) order by j.visible_at limit ready_jobs.most) w
$$;

create or replace function jobs.feed_group(stream text, group_name text, consumer jobs.consumer, wanted int, from_start boolean, at_position bigint) returns void
    language plpgsql as $$
#variable_conflict use_column
declare
    held jobs.consumer_group;
    unfinished bigint;
    size bigint;
    first bigint;
begin
    insert into jobs.consumer_group (stream, name, position)
        select q.name, feed_group.group_name, jobs.resolve_position(q.name, feed_group.from_start, feed_group.at_position) from jobs.queue q
        where q.name = feed_group.stream and q.stream and jobs.is_open(q) and not exists (select from jobs.consumer_group g where g.stream = q.name and g.name = feed_group.group_name)
        for key share skip locked
        on conflict do nothing;
    select g.* into held from jobs.consumer_group g join jobs.queue q on q.name = g.stream
        where g.stream = feed_group.stream and g.name = feed_group.group_name and not q.paused and jobs.is_open(q) and jobs.unread_since(g) is not null
          and (select r.count from jobs.ready_jobs(q, g.name, feed_group.consumer, jobs.now(), feed_group.wanted) r) < feed_group.wanted
        for key share of q skip locked for update of g;
    if not found then
        return;
    end if;
    perform pg_advisory_xact_lock(jobs.ordering_lock(held.stream, held.name));
    perform jobs.append_records(h.name) from jobs.stream h where h.name = held.stream and held.position + feed_group.wanted > h.next_position;
    unfinished := nullif(jobs.finished_through(held), held.position);
    size := (select s.partition_size from jobs.stream s where s.name = held.stream);
    first := greatest(held.position, least(unfinished + size, jobs.oldest_position(held.stream, held.position)));
    unfinished := coalesce(unfinished, first);
    with unread as (
        select r.*, r.key is not null and r.position > min(r.position) over (partition by r.key) as is_behind
        from jobs.page(held.stream, first, least(greatest(feed_group.wanted * 10, 1000), unfinished + size - first)) r
    ), fed as (
        insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select md5(concat_ws('/', clock.origin, u.id, u.position, held.name))::uuid, u.stream, u.payload, u.headers,
                   case when u.is_behind or exists (select from jobs.job e where e.queue = u.stream and e.stream_group = held.name and e.ordering_key = u.key and e.finished_at is null) then 'infinity'
                        else clock.at + (u.position - first) * interval '1 microsecond' end,
                   u.sent_at, held.name, u.position, u.key
            from unread u cross join (select i.origin, jobs.now() as at from jobs.installation i) clock order by u.position
    )
    update jobs.consumer_group g
        set position = first + unread_count.count, unfinished_from = unfinished, dropped_records = g.dropped_records + first - held.position
        from (select count(*) from unread) unread_count
        where g.stream = held.stream and g.name = held.name;
end $$;

create or replace function jobs.move_group(stream text, group_name text, target bigint) returns text language plpgsql set enable_seqscan = off as $$
declare
    named constant jobs.queue := jobs.open_queue(move_group.stream, true);
    idle bigint;
begin
    perform from jobs.consumer_group g where g.stream = named.name and g.name = move_group.group_name for update;
    if not found then
        return 'absent';
    end if;
    perform pg_advisory_xact_lock(jobs.ordering_lock(named.name, move_group.group_name));
    perform from jobs.job j where j.queue = named.name and j.stream_group = move_group.group_name and j.finished_at is null and not jobs.is_leased(j, jobs.now()) for update skip locked;
    get diagnostics idle = row_count;
    if (select count(*) <> idle or bool_or(exists (select from jobs.pending_effects(j.id))) from jobs.job j
        where j.queue = named.name and j.stream_group = move_group.group_name and j.finished_at is null) then
        return 'busy';
    end if;
    if exists (select from jobs.job j where j.queue = named.name and j.stream_group = move_group.group_name
                 and jobs.is_unresolved(j)
                 and j.stream_position >= coalesce(move_group.target, 0)) then
        return 'held_dead_letters';
    end if;
    delete from jobs.job j where j.queue = named.name and j.stream_group = move_group.group_name
                             and (j.finished_at is null or j.stream_position >= coalesce(move_group.target, 0));
    merge into jobs.consumer_group g using (values (named.name, move_group.group_name)) m (stream, name) on (g.stream, g.name) = (m.stream, m.name)
        when matched and move_group.target is null then delete
        when matched then update set position = move_group.target, unfinished_from = move_group.target;
    perform jobs.notify_workers(named.name);
    return 'applied';
end $$;
