create or replace function jobs.standbys_behind(lsn pg_lsn) returns text[] language plpgsql as $$
declare
    behind text[];
    hidden bigint;
begin
    if not pg_has_role('pg_read_all_stats', 'USAGE') and pg_has_role('pg_read_all_stats', 'MEMBER WITH ADMIN OPTION') then
        begin
            grant pg_read_all_stats to current_user with inherit true;
        exception when unique_violation then null;
        end;
    end if;
    select coalesce(array_agg(r.application_name order by r.pid), '{}'), count(*) filter (where r.state is null) into behind, hidden from pg_catalog.pg_stat_replication r
    where r.state is distinct from 'backup' and (r.state = 'streaming' and r.write_lsn is not null and r.replay_lsn is null) is not true and (r.flush_lsn >= standbys_behind.lsn) is not true
      and not exists (select from pg_catalog.pg_replication_slots s where s.active_pid = r.pid and s.slot_type = 'logical');
    if hidden > 0 then
        raise insufficient_privilege using message = format('login "%s" cannot see how far the standbys of its server are', current_user), hint = 'Grant it pg_read_all_stats.';
    end if;
    return behind;
end $$;

create or replace function jobs.residence(named jobs.queue) returns jsonb language sql stable as $$
    with place as (
        select case when named.stored then jsonb_build_object('storage', jsonb_build_object('retention', jobs.microseconds(named.retention) || 'us', 'stream', (select to_jsonb(s) from jobs.stream s where s.name = named.name)))
                    else jsonb_build_object('destination', named.destination, 'is_stream', named.stream) end as place
    )
    select case
        when named.stored and named.moving is null then jsonb_build_object('stored', p.place)
        when named.stored and named.receiver is not null then jsonb_build_object('closing', p.place || jsonb_build_object('id', named.route, 'target', named.moving))
        when named.stored then jsonb_build_object('copied', p.place || jsonb_build_object('id', named.route, 'source', named.moving))
        when named.moving is null then jsonb_build_object('remote', p.place || jsonb_build_object('receiver', named.receiver))
        when named.receiver = named.moving then jsonb_build_object('frozen', p.place || jsonb_build_object('id', named.route, 'target', named.moving))
        else jsonb_build_object('reserved', p.place || jsonb_build_object('id', named.route, 'source', named.moving)) end
    from place p
$$;

create or replace function jobs.holdings(name text) returns json language sql stable as $$
    select json_build_object(
        'unfinished', (select count(*) from jobs.job j where j.queue = q.name and j.finished_at is null),
        'dead_letters', (select count(*) from jobs.job j where j.queue = q.name and jobs.is_dead_letter(j, q)),
        'finished', (select count(*) from jobs.job j where j.queue = q.name and j.finished_at is not null and not jobs.is_dead_letter(j, q)),
        'steps', (select count(*) from jobs.workflow_step s join jobs.job j on j.id = s.job where j.queue = q.name),
        'signals', (select count(*) from jobs.signal s where s.queue = q.name),
        'keys', (select count(*) from jobs.key_claim c where c.queue = q.name),
        'schedules', (select count(*) from jobs.schedule s where s.queue = q.name),
        'receipts', (select count(*) from jobs.inbox r where r.queue = q.name),
        'records', (select count(*) from jobs.stream_record r where r.stream = q.name) + (select count(*) from jobs.stream_buffer b where b.stream = q.name),
        'groups', (select count(*) from jobs.consumer_group g where g.stream = q.name))
    from jobs.find_queue(holdings.name) q
$$;

create or replace function jobs.losses(name text, retention interval, max_bytes bigint) returns json language sql stable as $$
    with held as (
        select q, jobs.stored_after(q, losses.retention) as shortened from jobs.find_queue(losses.name) q
    ), finished as (
        select jobs.is_dead_letter(j, h.q) as is_dead_letter from held h join jobs.job j on j.queue = (h.q).name and j.finished_at is not null
        where jobs.is_expired(j, h.shortened) and not jobs.is_expired(j, h.q)
    ), part as (
        select p.stream, p.first_position, p.end_position, sum(pg_total_relation_size(p.relation)) over (order by p.first_position desc) > losses.max_bytes as is_beyond
        from jobs.stream_partition p where p.stream = losses.name and not p.retired
    )
    select json_build_object(
        'finished', (select count(*) from finished f where not f.is_dead_letter), 'dead_letters', (select count(*) from finished f where f.is_dead_letter),
        'signals', (select count(*) from jobs.signal s where s.queue = (h.q).name and s.sent_at + losses.retention < jobs.now() and s.expires_at >= jobs.now()),
        'records', (select count(*) from part p join jobs.stream_record r on r.stream = p.stream and r.position >= p.first_position and r.position < p.end_position
                    where p.is_beyond or r.sent_at < statement_timestamp() - losses.retention and r.sent_at >= statement_timestamp() - (h.q).retention))
    from held h
$$;

create or replace function jobs.stored_after(named jobs.queue, retention interval) returns jobs.queue language plpgsql immutable as $$
begin
    named.retention := stored_after.retention;
    return named;
end $$;

create or replace function jobs.live_leases(name text) returns setof json language sql stable as $$
    select json_build_object('job', j.id, 'delivery', j.delivery, 'group', nullif(j.stream_group, ''), 'version', j.lease_version, 'process', w.process, 'release', w.release,
                             'remaining', jobs.microseconds(j.visible_at - jobs.now()) || 'us')
    from jobs.job j left join lateral (
        select w.process, w.release from jobs.worker w where w.queue = j.queue and w.stream_group = j.stream_group and j.id = any(w.handling || w.settling) order by w.present_until desc limit 1) w on true
    where j.queue = live_leases.name and jobs.is_leased(j, jobs.now()) order by j.visible_at, j.id
$$;

create or replace function jobs.clear_queue(name text) returns void language plpgsql as $$
begin
    delete from jobs.key_claim c where c.queue = clear_queue.name;
    delete from jobs.job j where j.queue = clear_queue.name;
    delete from jobs.signal s where s.queue = clear_queue.name;
    delete from jobs.schedule s where s.queue = clear_queue.name;
    delete from jobs.inbox r where r.queue = clear_queue.name;
    delete from jobs.consumer_group g where g.stream = clear_queue.name;
    delete from jobs.stream_buffer b where b.stream = clear_queue.name;
    update jobs.stream_partition p set retired = true where p.stream = clear_queue.name and not p.retired;
    delete from jobs.stream s where s.name = clear_queue.name;
end $$;

create or replace function jobs.reserve_queue(name text, stream boolean, source uuid, former uuid[]) returns boolean language plpgsql as $$
declare
    own constant uuid := (select i.origin from jobs.installation i);
    held jobs.queue;
begin
    insert into jobs.queue (name, stream, stored, receiver) values (reserve_queue.name, reserve_queue.stream, false, own) on conflict do nothing;
    select q.* into held from jobs.queue q where q.name = reserve_queue.name for update;
    if held.moving is not null or (held.stored or held.stream <> reserve_queue.stream or coalesce(held.receiver <> all(reserve_queue.former || reserve_queue.source || own), false)) and jobs.holds_records(held) then
        return false;
    end if;
    perform jobs.clear_queue(held.name) where held.stored;
    update jobs.queue q set stored = false, stream = reserve_queue.stream, receiver = own, recoverable_since = null, route = default, moving = reserve_queue.source where q.name = held.name;
    perform jobs.notify_workers('');
    return true;
end $$;

create or replace function jobs.withdraw_reservation(name text, id uuid, former text) returns boolean language plpgsql as $$
declare
    held jobs.queue;
begin
    select q.* into held from jobs.queue q where q.name = withdraw_reservation.name and q.route = withdraw_reservation.id and not q.stored and q.receiver <> q.moving for update;
    if not found then
        return false;
    end if;
    merge into jobs.queue q using (select exists (select from jobs.outbox o where o.queue = held.name) as is_sending) s on q.name = held.name
        when matched and held.destination is null and not s.is_sending then delete
        when matched then update set moving = null, route = default, receiver = held.moving, destination = coalesce(withdraw_reservation.former, held.destination), retired = held.retired or held.destination is null;
    perform jobs.notify_workers('');
    return true;
end $$;

create or replace function jobs.freeze_queue(name text, id uuid, destination text, receiver uuid) returns text language plpgsql as $$
declare
    held jobs.queue;
begin
    perform jobs.prepare_write();
    select q.* into held from jobs.queue q where q.name = freeze_queue.name for update;
    if (jobs.is_open(held) or held.receiver = held.moving and held.receiver = freeze_queue.receiver) is not true then
        return 'refused';
    end if;
    if held.stored then
        perform from jobs.stream s where s.name = held.name for update;
        update jobs.job j set delivery = null where j.id = any(array(
            select e.id from jobs.job e where e.queue = held.name and e.delivery is not null and e.visible_at <= jobs.now() order by e.id for update)) and j.visible_at <= jobs.now();
        if exists (select from jobs.job j where j.queue = held.name and j.delivery is not null) then
            update jobs.queue q set moving = freeze_queue.receiver, receiver = freeze_queue.receiver, route = freeze_queue.id where q.name = held.name;
            return 'closed';
        end if;
        while jobs.append_records(held.name) > 0 loop
        end loop;
    end if;
    update jobs.queue q set stored = false, moving = freeze_queue.receiver, destination = freeze_queue.destination, receiver = freeze_queue.receiver, route = freeze_queue.id where q.name = held.name;
    perform jobs.notify_workers(''), jobs.notify_workers(held.name);
    return 'frozen';
end $$;

create or replace function jobs.thaw_queue(name text, id uuid) returns boolean language plpgsql as $$
declare
    named jobs.queue;
begin
    perform jobs.prepare_write();
    perform from jobs.queue q where q.name = thaw_queue.name for update;
    update jobs.queue q set stored = true, moving = null, destination = null, receiver = null, recoverable_since = null, route = default
        where q.name = thaw_queue.name and q.route = thaw_queue.id and q.receiver = q.moving returning q.* into named;
    if not found then
        return false;
    end if;
    perform jobs.deliver_waiting(named), jobs.notify_workers('');
    return true;
end $$;

create or replace function jobs.departure(name text, id uuid) returns json language sql stable as $$
    select json_build_object('clock', jobs.now(), 'paused', q.paused, 'former', q.former || jsonb_build_object(i.origin, q.route),
        'stream', (select json_build_object('generation', s.generation, 'next_position', s.next_position) from jobs.stream s where s.name = q.name),
        'partitions', coalesce((select json_agg(json_build_object('first_position', p.first_position, 'end_position', p.end_position, 'newest_sent_at', p.newest_sent_at, 'preceding_stored_at', p.preceding_stored_at) order by p.first_position)
                                from jobs.stream_partition p where p.stream = q.name and not p.retired and p.first_position < p.end_position), '[]'),
        'senders', coalesce((select json_agg(json_build_object('origin', h.origin, 'accepted', h.accepted->q.name, 'pruned', h.pruned->q.name, 'reported_at', h.reported_at->q.name))
                             from jobs.inbox_position h where h.accepted ? q.name or h.pruned ? q.name), '[]'))
    from jobs.installation i cross join jobs.queue q where q.name = departure.name and q.route = departure.id and not q.stored and q.receiver = q.moving
$$;

create or replace function jobs.departing_rows(name text, shift interval) returns table (relation text, first_position bigint, columns text, query text) language sql stable as $$
    with moved (turn, relation, first_position, source, condition, shifted) as (
        select t.turn, c.relname, null::bigint, t.relation, t.condition, t.shifted from (values
            (1, 'jobs.job'::regclass, 'r.queue = %L', '{visible_at, deadline}'::text[]),
            (2, 'jobs.workflow_step', 'r.job in (select j.id from jobs.job j where j.queue = %L)', '{deadline}'),
            (3, 'jobs.key_claim', 'r.queue = %L', '{expires_at}'),
            (4, 'jobs.signal', 'r.queue = %L', '{sent_at, expires_at}'),
            (5, 'jobs.schedule', 'r.queue = %L', '{}'),
            (6, 'jobs.inbox', 'r.queue = %L', '{}'),
            (7, 'jobs.consumer_group', 'r.stream = %L', '{}')) t (turn, relation, condition, shifted) join pg_catalog.pg_class c on c.oid = t.relation
        union all select 8, 'stream_record', p.first_position, p.relation, 'r.stream = %L', '{}'
            from jobs.stream_partition p where p.stream = departing_rows.name and not p.retired and p.first_position < p.end_position
    )
    select m.relation, m.first_position, a.columns, format('select %s from %s r where ' || m.condition, a.expressions, m.source, departing_rows.name)
    from moved m cross join lateral (
        select string_agg(quote_ident(a.attname), ', ' order by a.attnum) as columns,
               string_agg(format(case when a.attname = any(m.shifted) then 'r.%I + interval %L' else 'r.%I' end, a.attname, departing_rows.shift), ', ' order by a.attnum) as expressions
        from pg_catalog.pg_attribute a where a.attrelid = m.source and a.attnum > 0 and not a.attisdropped) a
    order by m.turn, m.first_position
$$;

create or replace function jobs.prepare_arrival(definition jsonb, id uuid, departure json) returns table (shift interval, first_position bigint, relation text) language plpgsql as $$
declare
    named jobs.queue;
    stored jobs.stream;
    part record;
begin
    perform jobs.prepare_write();
    select q.* into named from jobs.queue q
        where q.name = prepare_arrival.definition->>'name' and q.route = prepare_arrival.id and not q.stored and q.receiver <> q.moving for update;
    if not found then
        return;
    end if;
    perform jobs.forget_partitions();
    if exists (select from jobs.stream_partition p join json_to_recordset(departure->'partitions') d (first_position bigint, end_position bigint)
                   on int8range(p.first_position, p.end_position) && int8range(d.first_position, d.end_position) where p.stream = named.name) then
        raise exception 'the former records of stream % still leave this database', named.name using errcode = '55006';
    end if;
    shift := jobs.now() - (departure->>'clock')::timestamptz;
    return next;
    insert into jobs.stream (name, generation, next_position, partition_size, max_bytes)
        select named.name, s.generation, s.next_position, (definition->'stream'->>'partition_size')::bigint, (definition->'stream'->>'max_bytes')::bigint
        from json_to_record((departure->>'stream')::json) s (generation uuid, next_position bigint) where s.generation is not null returning * into stored;
    for part in select p.first_position from json_to_recordset(departure->'partitions') p (first_position bigint) loop
        first_position := part.first_position;
        relation := format('stream_record_%s_%s', stored.number, part.first_position);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', relation);
        return next;
    end loop;
end $$;

create or replace function jobs.forget_senders(name text) returns void language sql as $$
    select from jobs.inbox_position h where h.accepted ? forget_senders.name or h.pruned ? forget_senders.name order by h.origin for update;
    update jobs.inbox_position h set accepted = h.accepted - forget_senders.name, pruned = h.pruned - forget_senders.name, reported_at = h.reported_at - forget_senders.name where h.accepted ? forget_senders.name or h.pruned ? forget_senders.name
$$;

create or replace function jobs.complete_arrival(definition jsonb, departure json) returns void language plpgsql as $$
declare
    stored_name constant text := definition->>'name';
    named jobs.queue;
    stored jobs.stream;
    part record;
begin
    select s.* into stored from jobs.stream s where s.name = stored_name;
    for part in select p.*, format('stream_record_%s_%s', stored.number, p.first_position) as relation
                from json_to_recordset(departure->'partitions') p (first_position bigint, end_position bigint, newest_sent_at timestamptz, preceding_stored_at timestamptz) order by p.first_position loop
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part.relation, stored.name, part.first_position, stored.name, part.end_position);
        insert into jobs.stream_partition (stream, first_position, end_position, relation, newest_sent_at, preceding_stored_at)
            values (stored.name, part.first_position, part.end_position, format('jobs.%I', part.relation)::regclass, part.newest_sent_at, part.preceding_stored_at);
    end loop;
    perform from jobs.inbox_position h where h.accepted ? stored_name or h.pruned ? stored_name or h.origin in (select d.origin from json_to_recordset(departure->'senders') d (origin uuid)) order by h.origin for update;
    perform jobs.forget_senders(stored_name);
    insert into jobs.inbox_position as h (origin, position, accepted, pruned, reported_at)
        select d.origin, coalesce(d.accepted, 0), jsonb_strip_nulls(jsonb_build_object(stored_name, d.accepted)), jsonb_strip_nulls(jsonb_build_object(stored_name, d.pruned)),
               jsonb_strip_nulls(jsonb_build_object(stored_name, d.reported_at))
        from json_to_recordset(departure->'senders') d (origin uuid, accepted bigint, pruned bigint, reported_at timestamptz) order by d.origin
        on conflict (origin) do update set position = greatest(h.position, excluded.position), accepted = h.accepted || excluded.accepted, pruned = h.pruned || excluded.pruned,
                                           reported_at = h.reported_at || excluded.reported_at;
    update jobs.queue q set stored = true, destination = null, receiver = null, recoverable_since = null, address = d.address, senders = d.senders, retention = d.retention,
                            former = (departure->'former')::jsonb - i.origin::text, paused = (departure->>'paused')::boolean, retired = false, visible_from = default
        from jobs.installation i, jsonb_to_record(definition) d (address text, senders text[], retention interval) where q.name = stored_name returning q.* into named;
    perform jobs.deliver_waiting(named), jobs.notify_workers('');
end $$;

create or replace function jobs.release_queue(name text, id uuid) returns boolean language plpgsql as $$
begin
    perform jobs.prepare_write();
    perform from jobs.queue q where q.name = release_queue.name and q.route = release_queue.id and not q.stored and q.receiver = q.moving for update;
    if not found then
        return false;
    end if;
    perform jobs.clear_queue(release_queue.name), jobs.forget_senders(release_queue.name);
    update jobs.queue q set moving = null where q.name = release_queue.name;
    perform jobs.notify_workers('');
    return true;
end $$;

create or replace function jobs.finish_move(name text, id uuid) returns boolean language sql as $$
    select jobs.prepare_write();
    with finished as (update jobs.queue q set moving = null where q.name = finish_move.name and q.route = finish_move.id and q.stored and q.moving is not null returning jobs.notify_workers(q.name))
    select exists (select from finished)
$$;

create or replace function jobs.forget_move(name text) returns boolean language plpgsql as $$
declare
    named constant jobs.queue := jobs.require_queue(forget_move.name, (select q from jobs.queue q where q.name = forget_move.name for update));
begin
    return case
        when named.moving is null then false
        when named.receiver = named.moving then jobs.thaw_queue(named.name, named.route)
        when named.stored then jobs.finish_move(named.name, named.route)
        else jobs.withdraw_reservation(named.name, named.route, null) end;
end $$;
