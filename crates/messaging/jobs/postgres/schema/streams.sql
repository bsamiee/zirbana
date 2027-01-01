-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.cursor as (generation uuid, next_position bigint, stored_at numeric);

create table jobs.stream (
    stream         text primary key,
    generation     uuid not null default uuidv7(),
    next_position  bigint not null default 0,
    stored_bytes   bigint not null default 0,
    partition_size bigint not null check (partition_size > 0),
    max_bytes      bigint
) with (fillfactor = 70);

create table jobs.stream_start (
    stream    text primary key references jobs.stream on delete cascade,
    position  bigint not null default 0,
    stored_at timestamptz
) with (fillfactor = 70);

create table jobs.stream_buffer (
    id          uuid primary key,
    stream      text not null,
    key         jobs.message_key,
    payload     jobs.payload not null,
    headers     jobs.headers not null default '{}',
    sent_at     timestamptz not null,
    buffered_at timestamptz not null
);

create index stream_buffer_order on jobs.stream_buffer (stream, buffered_at, id);

create table jobs.stream_record (
    stream       text not null references jobs.stream on delete cascade,
    position     bigint not null,
    id           uuid not null,
    key          jobs.message_key,
    sent_at      timestamptz not null,
    stored_at    timestamptz not null,
    payload      jobs.payload not null,
    headers      jobs.headers not null,
    stored_bytes bigint not null,
    primary key (stream, position)
);

create table jobs.consumer_group (
    stream          text not null references jobs.stream on delete cascade,
    name            text not null check (name <> ''),
    position        bigint not null,
    unfinished_from bigint not null default 0,
    dropped_records bigint not null default 0,
    primary key (stream, name)
) with (fillfactor = 70);

create view jobs.reader as
    select q as queue, g as consumer_group, q.name, coalesce(g.name, '') as stream_group from jobs.queue q left join jobs.consumer_group g on g.stream = q.name
    where q.stored and q.stream = (g.name is not null);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [RECORDS]

create function jobs.stored_before(stream text, at_position bigint) returns timestamptz stable
    return coalesce((select r.stored_at from jobs.stream_record r where r.stream = stored_before.stream and r.position = at_position - 1),
                    (select t.stored_at from jobs.stream_start t where t.stream = stored_before.stream and t.position = at_position));

create function jobs.page(stream text, first bigint, most bigint) returns setof jobs.stream_record stable begin atomic
    select r.* from jobs.stream_record f join jobs.stream_record r on r.stream = f.stream and r.position >= f.position and r.position < f.position + most
        and jobs.fits(r.position - f.position + 1, r.stored_bytes - f.stored_bytes)
    where f.stream = page.stream and f.position = first order by r.position;
end;

create function jobs.first_kept(log jobs.stream, retention interval, max_bytes bigint, most bigint default null) returns bigint stable
    return (select coalesce((select r.position from jobs.stream_record r
                             where r.stream = t.stream and r.position >= t.position and r.position < least(t.position + most, log.next_position)
                               and r.sent_at >= statement_timestamp() - retention and (log.stored_bytes - r.stored_bytes >= max_bytes) is not true order by r.position limit 1),
                            least(t.position + most, log.next_position))
            from jobs.stream_start t where t.stream = log.stream);

-- --- [APPENDS]

create function jobs.has_buffered(stream text) returns boolean stable
    return (select exists (select from jobs.stream_buffer b where b.stream = q.name and b.buffered_at >= q.buffered_from) from jobs.queue q where q.name = has_buffered.stream and q.stored);

create function jobs.append_records(stream text) returns int language plpgsql set enable_seqscan = off set enable_bitmapscan = off as $$
declare
    is_free constant boolean := case when jobs.has_buffered(append_records.stream) then pg_try_advisory_xact_lock(jobs.lock_id('append', append_records.stream)) end;
    log jobs.stream;
    clock timestamptz;
    appended int;
begin
    if is_free is not true then
        return case when is_free is null then 0 end;
    end if;
    select h.* into log from jobs.queue q join jobs.stream h on h.stream = q.name where q.name = append_records.stream and q.stored
        for key share of q skip locked for no key update of h skip locked;
    clock := greatest(clock_timestamp(), jobs.stored_before(log.stream, log.next_position));
    with taken as materialized (
        select b.ctid, jobs.fits(row_number() over ordered, sum(pg_column_size(b.payload)) over ordered) as fits
        from (select b.ctid, b.id, b.payload, b.sent_at from jobs.stream_buffer b
              where b.stream = log.stream and b.buffered_at >= (select q.buffered_from from jobs.queue q where q.name = log.stream) order by b.buffered_at, b.id limit 1000) b
        window ordered as (order by b.sent_at, b.id)
    ), gone as (
        delete from jobs.stream_buffer b where b.ctid = any(array(select t.ctid from taken t where t.fits)) returning b.*
    ), stored as (
        insert into jobs.stream_record as r (stream, position, id, key, sent_at, stored_at, payload, headers, stored_bytes)
            select g.stream, log.next_position + row_number() over ordered - 1, g.id, g.key, g.sent_at, clock, g.payload, g.headers,
                   log.stored_bytes + sum(octet_length(g.payload::text) + octet_length(g.headers::text)) over ordered
            from gone g window ordered as (order by g.sent_at, g.id) returning r.position, r.stored_bytes
    )
    update jobs.stream h set next_position = s.position + 1, stored_bytes = s.stored_bytes from (select max(s.position) as position, max(s.stored_bytes) as stored_bytes from stored s) s
        where h.stream = log.stream and s.position >= 0 returning h.next_position - log.next_position into appended;
    return coalesce(appended, 0);
end $$;

create function jobs.append_past(stream text, last_position bigint default null) returns void language plpgsql set enable_seqscan = off set enable_bitmapscan = off as $$
declare
    append_lock constant bigint := jobs.lock_id('append', append_past.stream);
    appended int;
begin
    while (last_position < (select h.next_position from jobs.stream h where h.stream = append_past.stream)) is not true and jobs.has_buffered(append_past.stream) loop
        appended := jobs.append_records(append_past.stream);
        perform pg_advisory_lock_shared(append_lock), pg_advisory_unlock_shared(append_lock) where appended is null;
        perform from jobs.queue q join jobs.stream h on h.stream = q.name where q.name = append_past.stream and appended = 0 for key share of q for no key update of h;
    end loop;
end $$;

-- --- [CURSORS]

create function jobs.resolve_position(stream text, initial_position text) returns bigint language plpgsql strict as $$
begin
    perform jobs.refuse('JB003', format('stream %s begins at start, end or a position from 0 on, unlike %s', resolve_position.stream, initial_position)) where initial_position !~ '^(start|end|\d+)$';
    perform jobs.append_past(resolve_position.stream) where initial_position = 'end';
    return (select case initial_position when 'start' then t.position when 'end' then h.next_position else least(initial_position::numeric, 9223372036854775807)::bigint end
            from jobs.stream h join jobs.stream_start t using (stream) where h.stream = resolve_position.stream);
end $$;

create function jobs.cursor_at(log jobs.stream, at_position bigint) returns text stable
    return row(log.generation, at_position, extract(epoch from jobs.stored_before(log.stream, at_position)))::jobs.cursor::text;

create function jobs.stream_cursor(stream text, initial_position text default 'end') returns text language plpgsql as $$
declare
    named constant jobs.queue := jobs.find_queue(stream_cursor.stream, 'read', true);
    start constant bigint := jobs.resolve_position(named.name, initial_position);
begin
    return (select jobs.cursor_at(h, start) from jobs.stream h where h.stream = named.name);
end $$;

create function jobs.records(stream text, after_cursor text, most int default 100) returns json language plpgsql as $$
declare
    named constant jobs.queue := jobs.find_queue(records.stream, 'read', true);
    after jobs.cursor;
begin
    perform jobs.refuse('JB003', format('a stream cursor comes from `stream_cursor` or `records`, unlike %s', after_cursor)) where pg_input_is_valid(after_cursor, 'jobs.cursor') is not true;
    after := after_cursor;
    perform jobs.append_past(named.name, after.next_position);
    return (
        select case when known.is_kept and resume.at = after.next_position
                    then json_object('records': json_array(
                        select json_object('cursor': row(h.generation, r.position + 1, extract(epoch from r.stored_at))::jobs.cursor::text, 'position': r.position, 'id': r.id, 'key': r.key,
                                           'sent': r.sent_at, 'headers': r.headers, 'payload': r.payload) from jobs.page(h.stream, resume.at, most) r order by r.position))
                    else json_object('gap': json_object('lost': case when known.is_kept then resume.at - after.next_position end, 'resume': jobs.cursor_at(h, resume.at))) end
        from jobs.stream h join jobs.stream_start t using (stream) cross join lateral (
            select h.generation = after.generation and after.next_position <= h.next_position
               and (after.stored_at <> extract(epoch from jobs.stored_before(h.stream, after.next_position))) is not true as is_kept
        ) known cross join lateral (
            select greatest(t.position, case when known.is_kept then after.next_position when h.generation = after.generation then (
                select r.position + 1 from jobs.stream_record r
                where r.stream = h.stream and r.position < after.next_position and extract(epoch from r.stored_at) <= coalesce(after.stored_at, 'infinity') order by r.position desc limit 1) end) as at
        ) resume where h.stream = named.name);
end $$;

-- --- [GROUPS]

create function jobs.finished_through(reader jobs.consumer_group) returns bigint stable
    return (select coalesce(min(j.stream_position), reader.position) from jobs.job j
            where j.queue = reader.stream and j.stream_group = reader.name and j.stream_group <> '' and j.stream_position >= reader.unfinished_from and j.finished_at is null);

create function jobs.unread(reader jobs.consumer_group, most int) returns table (count bigint, oldest timestamptz) stable begin atomic
    select greatest(h.next_position - first.position, 0) + b.count, coalesce(r.sent_at, b.oldest)
    from jobs.stream h join jobs.stream_start t on t.stream = h.stream cross join lateral (select greatest(t.position, reader.position) as position) first
        left join jobs.stream_record r on r.stream = h.stream and r.position = first.position cross join lateral (
            select count(*), min(b.sent_at) as oldest from (
                select b.sent_at from jobs.stream_buffer b where b.stream = h.stream and b.buffered_at >= (select q.buffered_from from jobs.queue q where q.name = h.stream)
                order by b.buffered_at, b.id offset greatest(reader.position - h.next_position, 0) limit most) b) b
    where h.stream = reader.stream;
end;

create function jobs.unread_since(reader jobs.consumer_group) returns timestamptz stable
    return (select coalesce(u.oldest, case when reader.position < h.next_position then statement_timestamp() end) from jobs.stream h cross join jobs.unread(reader, 1) u
            where h.stream = reader.stream and reader.position < jobs.finished_through(reader) + h.partition_size);

create function jobs.ready_jobs(named jobs.queue, group_name text, consumer jobs.consumer, at timestamptz, most int) returns table (count bigint, oldest timestamptz) stable begin atomic
    select count(*), min(w.visible_at) from (
        select j.visible_at from jobs.job j
        where j.queue = named.name and j.stream_group = group_name and jobs.is_ready(j, named.visible_from, ready_jobs.at) and (consumer is null or jobs.is_available(j, consumer))
        order by j.visible_at limit most) w;
end;

create function jobs.hold_order(stream text, group_name text, ordering_key text, waits boolean default false) returns boolean
    return case when ordering_key is null then true
                when waits then num_nulls(pg_advisory_xact_lock_shared(jobs.lock_id('ordering', stream, group_name)),
                                          pg_advisory_xact_lock(jobs.lock_id('ordering', stream, group_name, ordering_key))) = 0
                when pg_try_advisory_xact_lock_shared(jobs.lock_id('ordering', stream, group_name))
                then pg_try_advisory_xact_lock(jobs.lock_id('ordering', stream, group_name, ordering_key))
                else false end;

create function jobs.feed_group(stream text, group_name text, consumer jobs.consumer, wanted int, initial_position text) returns void language plpgsql as $$
declare
    reader jobs.consumer_group;
    unfinished bigint;
    size bigint;
    first bigint;
begin
    insert into jobs.consumer_group (stream, name, position)
        select q.name, group_name, jobs.resolve_position(q.name, initial_position) from jobs.queue q
        where q.name = feed_group.stream and q.stream and q.stage = 'serving' and not exists (select from jobs.consumer_group g where g.stream = q.name and g.name = group_name)
        for key share skip locked
        on conflict do nothing;
    select g.* into reader from jobs.consumer_group g join jobs.queue q on q.name = g.stream
        where g.stream = feed_group.stream and g.name = group_name and not q.paused and q.stage = 'serving' and jobs.unread_since(g) is not null
          and (select r.count from jobs.ready_jobs(q, g.name, consumer, jobs.now(), wanted) r) < wanted
        for key share of q skip locked for update of g;
    if not found then
        return;
    end if;
    perform pg_advisory_xact_lock(jobs.lock_id('ordering', reader.stream, reader.name));
    perform jobs.append_records(h.stream) from jobs.stream h where h.stream = reader.stream and reader.position + wanted > h.next_position;
    unfinished := nullif(jobs.finished_through(reader), reader.position);
    select h.partition_size, greatest(reader.position, least(unfinished + h.partition_size, t.position)) into size, first
        from jobs.stream h join jobs.stream_start t using (stream) where h.stream = reader.stream;
    unfinished := coalesce(unfinished, first);
    with unread as (
        select r.*, r.key is not null and r.position > min(r.position) over (partition by r.key) as is_behind
        from jobs.page(reader.stream, first, least(greatest(wanted * 10, 1000), unfinished + size - first)) r
    ), fed as (
        insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at, stream_group, stream_position, ordering_key)
            select md5(concat_ws('/', clock.origin, u.id, u.position, reader.name))::uuid, u.stream, u.payload, u.headers,
                   case when u.is_behind or exists (select from jobs.job e where e.queue = u.stream and e.stream_group = reader.name and e.ordering_key = u.key and e.finished_at is null)
                        then 'infinity'
                        else clock.at + (u.position - first) * interval '1 microsecond' end,
                   u.sent_at, reader.name, u.position, u.key
            from unread u cross join (select i.origin, jobs.now() as at from jobs.installation i) clock order by u.position
    )
    update jobs.consumer_group g set position = first + (select count(*) from unread), unfinished_from = unfinished, dropped_records = g.dropped_records + first - reader.position
        where g.stream = reader.stream and g.name = reader.name;
end $$;

create function jobs.move_group(stream text, group_name text, initial_position text) returns text language plpgsql set enable_seqscan = off as $$
declare
    named constant jobs.queue := jobs.hold_queue(move_group.stream, 'change', true);
    target constant bigint := jobs.resolve_position(named.name, initial_position);
    idle bigint;
    obstacle text;
begin
    perform from jobs.consumer_group g where g.stream = named.name and g.name = group_name for update;
    if not found then
        return 'absent';
    end if;
    perform pg_advisory_xact_lock(jobs.lock_id('ordering', named.name, group_name));
    perform from jobs.job j where j.queue = named.name and j.stream_group = group_name and j.finished_at is null and not jobs.is_leased(j, jobs.now()) for update skip locked;
    get diagnostics idle = row_count;
    obstacle := (select case when count(*) filter (where j.finished_at is null) <> idle
                                  or bool_or(j.finished_at is null and exists (select from jobs.pending_effect e where e.job = j.id)) then 'busy'
                             when bool_or(jobs.is_unresolved(j) and j.stream_position >= coalesce(target, 0)) then 'held_dead_letters' end
                 from jobs.job j where j.queue = named.name and j.stream_group = group_name);
    if obstacle is not null then
        return obstacle;
    end if;
    delete from jobs.job j where j.queue = named.name and j.stream_group = group_name and (j.finished_at is null or j.stream_position >= coalesce(target, 0));
    merge into jobs.consumer_group g using (values (named.name, group_name)) m (stream, name) on (g.stream, g.name) = (m.stream, m.name)
        when matched and target is null then delete
        when matched then update set position = target, unfinished_from = target;
    perform jobs.notify_workers(named.name);
    return 'applied';
end $$;
