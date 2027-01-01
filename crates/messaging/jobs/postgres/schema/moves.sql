-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [DEPARTURE]

create function jobs.standbys_behind(lsn pg_lsn) returns text[] language plpgsql as $$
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

create function jobs.live_leases(name text) returns setof json stable begin atomic
    with clock as materialized (select jobs.now() as at)
    select json_object('job': j.id, 'delivery': j.delivery, 'group': nullif(j.stream_group, ''), 'version': j.lease_version, 'process': (w.origin).process, 'release': (w.origin).release,
                       'remaining': jobs.duration(j.visible_at - c.at))
    from clock c cross join jobs.job j left join lateral (
        select w.origin from jobs.worker w where w.queue = j.queue and w.stream_group = j.stream_group and ((w.report->'handling') || (w.report->'settling')) ? j.id::text
        order by w.present_until desc limit 1) w on true
    where j.queue = live_leases.name and jobs.is_leased(j, c.at) order by j.visible_at, j.id;
end;

create function jobs.freeze_queue(name text, route uuid, id uuid, destination text, receiver uuid) returns json language plpgsql as $$
declare
    held jobs.queue;
    leases json := '[]';
    is_idle boolean;
begin
    perform jobs.prepare_write(), pg_advisory_xact_lock(jobs.lock_id('append', freeze_queue.name));
    select q.* into held from jobs.queue q where q.name = freeze_queue.name and q.route in (freeze_queue.route, freeze_queue.id)
        and (q.stage = 'serving' or q.stage in ('closing', 'frozen') and q.peer = freeze_queue.receiver) for update;
    if held.stored then
        update jobs.job j set delivery = null where j.id = any(array(
            select e.id from jobs.job e where e.queue = held.name and e.delivery is not null and e.visible_at <= jobs.now() order by e.id for update)) and j.visible_at <= jobs.now();
        leases := json_array(select l from jobs.live_leases(held.name) l);
        while json_array_length(leases) = 0 and jobs.append_records(held.name) > 0 loop
        end loop;
    end if;
    is_idle := json_array_length(leases) = 0;
    update jobs.queue q set stage = case when is_idle then 'frozen' else 'closing' end::jobs.stage, destination = case when is_idle then freeze_queue.destination end,
                            peer = freeze_queue.receiver, route = freeze_queue.id
        where q.name = held.name;
    perform jobs.notify_workers(''), jobs.notify_workers(held.name) where found and is_idle;
    return leases;
end $$;

create function jobs.departure(name text, id uuid) returns json begin atomic
    select json_object('clock': jobs.now(), 'paused': q.paused, 'former': q.former || jsonb_build_object(i.origin, q.route))
    from jobs.installation i cross join jobs.queue q where q.name = departure.name and q.route = departure.id and q.stage = 'frozen' for key share of q;
end;

create function jobs.departing_rows(name text, shift interval) returns table (relation text, columns text, query text) stable begin atomic
    select c.relname, string_agg(quote_ident(a.attname), ', ' order by a.attnum), format('SELECT %s FROM %s r WHERE %s', string_agg(
               format(case when a.attname = any('{visible_at, deadline, expires_at}') or t.relation = 'jobs.signal'::regclass and a.attname = 'sent_at'
                           then 'r.%I + INTERVAL %L' else 'r.%I' end, a.attname, shift),
               ', ' order by a.attnum), t.relation, coalesce(max(format('r.%I = %L', a.attname, departing_rows.name)) filter (where a.attname in ('queue', 'stream')),
                                                             format('r.job IN (SELECT j.id FROM jobs.job j WHERE j.queue = %L)', departing_rows.name)))
    from unnest(array['jobs.job', 'jobs.workflow_step', 'jobs.key_claim', 'jobs.signal', 'jobs.schedule', 'jobs.inbox_position', 'jobs.inbox', 'jobs.stream', 'jobs.stream_start', 'jobs.stream_record',
                      'jobs.consumer_group']::regclass[]) with ordinality t (relation, turn)
        join pg_catalog.pg_class c on c.oid = t.relation join pg_catalog.pg_attribute a on a.attrelid = t.relation and a.attnum > 0 and not a.attisdropped
    group by c.relname, t.turn, t.relation order by t.turn;
end;

create function jobs.release_queue(name text, id uuid) returns void begin atomic
    select jobs.prepare_write();
    with released as (
        update jobs.queue q set stage = 'sending', route = default where q.name = release_queue.name and q.route = release_queue.id and q.stage = 'frozen' returning q.name
    ), cleared as (
        delete from jobs.inbox_position p using released r where p.queue = r.name
    )
    select jobs.clear_queue(r.name), jobs.notify_workers('') from released r;
end;

-- --- [ARRIVAL]

create function jobs.reserve_queue(name text, route uuid, stream boolean, source uuid, former uuid[]) returns void language plpgsql as $$
declare
    known constant uuid[] := (select reserve_queue.former || source || i.origin from jobs.installation i);
    read constant uuid := coalesce(reserve_queue.route, uuidv7());
    held jobs.queue;
begin
    insert into jobs.queue as q (name, stream, stage, route)
        values (reserve_queue.name, reserve_queue.stream, 'sending', read) on conflict on constraint queue_pkey do select for update returning q.* into held;
    if held.route = read and held.stage in ('sending', 'serving')
        and (held.stage = 'sending' and held.stream = reserve_queue.stream and (held.peer = any(known)) is not false or not jobs.holds_records(held)) then
        perform jobs.clear_queue(held.name) where held.stored;
        update jobs.queue q set stage = 'reserved', stream = reserve_queue.stream, peer = source, recoverable_since = null, route = default where q.name = held.name;
        perform jobs.notify_workers('');
    end if;
end $$;

create function jobs.prepare_arrival(name text, id uuid, clock timestamptz) returns interval begin atomic
    select jobs.prepare_write();
    with reserved as (
        select q.name from jobs.queue q where q.name = prepare_arrival.name and q.route = prepare_arrival.id and q.stage = 'reserved' for update
    ), cleared as (
        delete from jobs.inbox_position p using reserved r where p.queue = r.name
    )
    select jobs.now() - clock from reserved r;
end;

create function jobs.complete_arrival(definition jsonb, departure jsonb) returns void begin atomic
    update jobs.stream h set partition_size = d.partition_size, max_bytes = d.max_bytes
        from jsonb_to_record(definition->'stream') d (partition_size bigint, max_bytes bigint) where h.stream = definition->>'name';
    update jobs.queue q set stage = 'arrived', route = default, destination = null, recoverable_since = null, address = d.address, senders = d.senders, retention = d.retention,
                            former = l.former - i.origin::text, paused = l.paused, retired = false, visible_from = default
        from jobs.installation i, jsonb_to_record(definition) d (name text, address text, senders text[], retention interval),
             jsonb_to_record(departure) l (former jsonb, paused boolean)
        where q.name = d.name;
    select jobs.deliver_waiting(q), jobs.notify_workers('') from jobs.queue q where q.name = definition->>'name';
end;

-- --- [RECOVERY]

create function jobs.forget(name text, route uuid, destination text default null) returns boolean language plpgsql as $$
declare
    held jobs.queue;
begin
    perform jobs.prepare_write();
    select q.* into held from jobs.queue q where q.name = forget.name and q.route = forget.route and q.stage <> 'serving' for update;
    case held.stage
        when 'sending' then
            delete from jobs.outbox o where o.queue = held.name and o.settled_at is not null and o.refusal is null;
            update jobs.queue q set destination = null, peer = null, recoverable_since = null, route = default,
                                    pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default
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
