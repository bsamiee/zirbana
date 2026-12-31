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
        select q, jsonb_populate_record(q, jsonb_build_object('retention', losses.retention)) as shortened from jobs.find_queue(losses.name) q
    ), finished as (
        select jobs.is_dead_letter(j, h.q) as is_dead_letter from held h join jobs.job j on j.queue = (h.q).name and j.finished_at is not null
        where jobs.is_expired(j, h.shortened) and not jobs.is_expired(j, h.q)
    ), part as (
        select r.sent_at, s.stored_bytes - t.bytes - sum(r.bytes) over (order by r.position) >= losses.max_bytes as is_beyond
        from jobs.stream s join jobs.stream_start t on t.stream = s.name join jobs.stream_record r on r.stream = s.name and r.position >= t.position where s.name = losses.name
    )
    select json_build_object(
        'finished', (select count(*) from finished f where not f.is_dead_letter), 'dead_letters', (select count(*) from finished f where f.is_dead_letter),
        'signals', (select count(*) from jobs.signal s where s.queue = (h.q).name and s.sent_at + losses.retention < jobs.now() and s.expires_at >= jobs.now()),
        'records', (select count(*) from part p where p.is_beyond or p.sent_at < statement_timestamp() - losses.retention and p.sent_at >= statement_timestamp() - (h.q).retention))
    from held h
$$;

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
    delete from jobs.stream_record r where r.stream = clear_queue.name;
    delete from jobs.stream_start t where t.stream = clear_queue.name;
    delete from jobs.stream s where s.name = clear_queue.name;
end $$;

create or replace function jobs.reserve_queue(name text, route uuid, stream boolean, source uuid, former uuid[]) returns void language plpgsql as $$
declare
    known constant uuid[] := (select reserve_queue.former || reserve_queue.source || i.origin from jobs.installation i);
    read constant uuid := coalesce(reserve_queue.route, uuidv7());
    held jobs.queue;
begin
    insert into jobs.queue as q (name, stream, stage, route) values (reserve_queue.name, reserve_queue.stream, 'sending', read) on conflict on constraint queue_pkey do select for update returning q.* into held;
    if held.route = read and held.stage in ('sending', 'serving') and (held.stage = 'sending' and held.stream = reserve_queue.stream and (held.peer = any(known)) is not false or not jobs.holds_records(held)) then
        perform jobs.clear_queue(held.name) where held.stored;
        update jobs.queue q set stage = 'reserved', stream = reserve_queue.stream, peer = reserve_queue.source, recoverable_since = null, route = default where q.name = held.name;
        perform jobs.notify_workers('');
    end if;
end $$;

create or replace function jobs.freeze_queue(name text, route uuid, id uuid, destination text, receiver uuid) returns json language plpgsql as $$
declare
    held jobs.queue;
    leases json := '[]';
begin
    perform jobs.prepare_write();
    select q.* into held from jobs.queue q where q.name = freeze_queue.name and q.route in (freeze_queue.route, freeze_queue.id)
        and (q.stage = 'serving' or q.stage in ('closing', 'frozen') and q.peer = freeze_queue.receiver) for update;
    if held.stored then
        perform from jobs.stream s where s.name = held.name for update;
        update jobs.job j set delivery = null where j.id = any(array(
            select e.id from jobs.job e where e.queue = held.name and e.delivery is not null and e.visible_at <= jobs.now() order by e.id for update)) and j.visible_at <= jobs.now();
        leases := (select coalesce(json_agg(l), '[]') from jobs.live_leases(held.name) l);
        while json_array_length(leases) = 0 and jobs.append_records(held.name) > 0 loop
        end loop;
    end if;
    update jobs.queue q set (stage, destination) = (select 'closing'::jobs.stage, null where json_array_length(leases) > 0 union all select 'frozen', freeze_queue.destination limit 1),
                            peer = freeze_queue.receiver, route = freeze_queue.id where q.name = held.name;
    perform jobs.notify_workers(''), jobs.notify_workers(held.name) where found and json_array_length(leases) = 0;
    return leases;
end $$;

create or replace function jobs.departure(name text, id uuid) returns json language sql as $$
    select json_build_object('clock', jobs.now(), 'paused', q.paused, 'former', q.former || jsonb_build_object(i.origin, q.route))
    from jobs.installation i cross join jobs.queue q where q.name = departure.name and q.route = departure.id and q.stage = 'frozen' for key share of q
$$;

create or replace function jobs.departing_rows(name text, shift interval) returns table (relation text, columns text, query text) language sql stable as $$
    select c.relname, a.columns, format('select %s from %s r where ' || t.condition, a.expressions, t.relation, departing_rows.name)
    from (values
        (1, 'jobs.job'::regclass, 'r.queue = %L', '{visible_at, deadline}'::text[]),
        (2, 'jobs.workflow_step', 'r.job in (select j.id from jobs.job j where j.queue = %L)', '{deadline}'),
        (3, 'jobs.key_claim', 'r.queue = %L', '{expires_at}'),
        (4, 'jobs.signal', 'r.queue = %L', '{sent_at, expires_at}'),
        (5, 'jobs.schedule', 'r.queue = %L', '{}'),
        (6, 'jobs.inbox', 'r.queue = %L', '{}'),
        (7, 'jobs.inbox_position', 'r.queue = %L', '{}'),
        (8, 'jobs.stream', 'r.name = %L', '{}'),
        (9, 'jobs.stream_start', 'r.stream = %L', '{}'),
        (10, 'jobs.stream_record', 'r.stream = %L', '{}'),
        (11, 'jobs.consumer_group', 'r.stream = %L', '{}')) t (turn, relation, condition, shifted) join pg_catalog.pg_class c on c.oid = t.relation cross join lateral (
        select string_agg(quote_ident(a.attname), ', ' order by a.attnum) as columns,
               string_agg(format(case when a.attname = any(t.shifted) then 'r.%I + interval %L' else 'r.%I' end, a.attname, departing_rows.shift), ', ' order by a.attnum) as expressions
        from pg_catalog.pg_attribute a where a.attrelid = t.relation and a.attnum > 0 and not a.attisdropped) a
    order by t.turn
$$;

create or replace function jobs.prepare_arrival(name text, id uuid, clock timestamptz) returns interval language plpgsql as $$
begin
    perform jobs.prepare_write();
    perform from jobs.queue q where q.name = prepare_arrival.name and q.route = prepare_arrival.id and q.stage = 'reserved' for update;
    if not found then
        return null;
    end if;
    delete from jobs.inbox_position h where h.queue = prepare_arrival.name;
    return jobs.now() - prepare_arrival.clock;
end $$;

create or replace function jobs.complete_arrival(definition jsonb, departure jsonb) returns void language sql as $$
    update jobs.stream s set partition_size = d.partition_size, max_bytes = d.max_bytes from jsonb_to_record(complete_arrival.definition->'stream') d (partition_size bigint, max_bytes bigint)
        where s.name = complete_arrival.definition->>'name';
    update jobs.queue q set stage = 'arrived', route = default, destination = null, recoverable_since = null, address = d.address, senders = d.senders, retention = d.retention, former = (complete_arrival.departure->'former') - i.origin::text,
                            paused = (complete_arrival.departure->>'paused')::boolean, retired = false, visible_from = default
        from jobs.installation i, jsonb_to_record(complete_arrival.definition) d (name text, address text, senders text[], retention interval) where q.name = d.name;
    select jobs.deliver_waiting(q), jobs.notify_workers('') from jobs.queue q where q.name = complete_arrival.definition->>'name'
$$;

create or replace function jobs.release_queue(name text, id uuid) returns void language plpgsql as $$
begin
    perform jobs.prepare_write();
    update jobs.queue q set stage = 'sending', route = default where q.name = release_queue.name and q.route = release_queue.id and q.stage = 'frozen';
    if found then
        perform jobs.clear_queue(release_queue.name), jobs.notify_workers('');
        delete from jobs.inbox_position h where h.queue = release_queue.name;
    end if;
end $$;

create or replace function jobs.forget(name text, route uuid, destination text default null) returns boolean language plpgsql as $$
declare
    held jobs.queue;
begin
    perform jobs.prepare_write();
    select q.* into held from jobs.queue q where q.name = forget.name and q.route = forget.route and q.stage <> 'serving' for update;
    case held.stage
        when 'sending' then
            delete from jobs.outbox o where o.queue = held.name and o.acknowledged_at is not null;
            update jobs.outbox o set accepted_position = null where o.queue = held.name and o.accepted_position is not null;
            update jobs.queue q set destination = null, peer = null, recoverable_since = null, route = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default
                where q.name = held.name;
        when 'reserved' then
            merge into jobs.queue q using (select exists (select from jobs.outbox o where o.queue = held.name) as is_sending) s on q.name = held.name
                when matched and held.destination is null and not s.is_sending then delete
                when matched then update set stage = 'sending', destination = coalesce(forget.destination, held.destination), route = default, retired = held.retired or held.destination is null;
        when 'frozen', 'closing', 'arrived' then
            update jobs.queue q set stage = 'serving', peer = null, destination = null, recoverable_since = null, route = default where q.name = held.name returning q.* into held;
            perform jobs.deliver_waiting(held);
        else
            return false;
    end case;
    perform jobs.notify_workers('');
    return true;
end $$;
