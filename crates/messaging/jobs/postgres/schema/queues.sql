create or replace function jobs.now() returns timestamptz language sql stable as $$
    select greatest(clock_timestamp() + i.clock_offset, i.clock_read_at) from jobs.installation i
$$;

create or replace function jobs.microseconds(length interval) returns bigint language sql immutable as $$
    select (extract(epoch from length) * 1000000)::bigint
$$;

create or replace function jobs.duration(length interval) returns text language sql immutable as $$
    select jobs.microseconds(length) || 'us'
$$;

create or replace function jobs.fits(turn bigint, bytes bigint) returns boolean language sql stable as $$
    select fits.turn = 1 or fits.bytes <= pg_size_bytes(current_setting('work_mem'))
$$;

create or replace function jobs.require_queue(name text, named jobs.queue) returns jobs.queue language plpgsql immutable as $$
begin
    if named.name is null then
        raise exception 'queue or stream % is not known in this database', require_queue.name using errcode = 'JB002';
    end if;
    return named;
end $$;

create or replace function jobs.find_queue(name text) returns jobs.queue language sql stable as $$
    select jobs.require_queue(find_queue.name, (select q from jobs.queue q where q.name = find_queue.name))
$$;

create or replace function jobs.hold_queue(name text) returns jobs.queue language plpgsql as $$
begin
    perform jobs.prepare_write();
    return jobs.require_queue(hold_queue.name, (select q from jobs.queue q where q.name = hold_queue.name for key share));
end $$;

create or replace function jobs.is_open(named jobs.queue) returns boolean language sql immutable as $$
    select named.stored and named.moving is null
$$;

create or replace function jobs.require_stored(named jobs.queue, stream boolean, opens boolean) returns jobs.queue language plpgsql immutable as $$
declare
    kind constant text := case when named.stream then 'stream' else 'queue' end;
begin
    case
        when named.stream <> require_stored.stream then
            raise exception '% is a %', named.name, kind using errcode = 'JB005';
        when named.moving is not null and (opens or not named.stored) then
            raise exception '% % moves to another database', kind, named.name using errcode = '55006';
        when not named.stored then
            raise exception '% % is stored in %', kind, named.name, coalesce(named.destination, 'no known database') using errcode = 'JB005';
        else
            return named;
    end case;
end $$;

create or replace function jobs.stored_queue(name text, stream boolean default null) returns jobs.queue language sql stable as $$
    select jobs.require_stored(jobs.find_queue(stored_queue.name), stored_queue.stream, false)
$$;

create or replace function jobs.open_queue(name text, stream boolean default null) returns jobs.queue language sql as $$
    select jobs.require_stored(jobs.hold_queue(open_queue.name), open_queue.stream, true)
$$;

create or replace function jobs.authorize_send(name text) returns jobs.queue language plpgsql as $$
declare
    named jobs.queue := jobs.hold_queue(authorize_send.name);
begin
    if not (has_table_privilege(session_user, 'jobs.job', 'INSERT') or exists (
        select from pg_catalog.pg_roles where rolname = any(named.senders) and pg_has_role(session_user, oid, 'USAGE')
    )) then
        raise exception 'role % sends to no % %', session_user, case when named.stream then 'stream' else 'queue' end, named.name using errcode = '42501';
    end if;
    if named.retired then
        raise exception 'queue or stream % has retired', named.name using errcode = 'JB006';
    end if;
    return named;
end $$;

create or replace function jobs.digest(queue text, id uuid, signal text, key text, delay interval, message json, headers jsonb, key_retention interval default null, deadline interval default null)
    returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.signal, digest.key, extract(epoch from digest.delay), extract(epoch from digest.key_retention),
        extract(epoch from digest.deadline), digest.message::jsonb, digest.headers - array(select name from jsonb_object_keys(digest.headers) name where lower(name) in ('traceparent', 'tracestate')))::text, 'UTF8'))
$$;

create or replace function jobs.channel(queue text) returns text language sql stable as $$
    select md5(concat_ws('/', 'jobs.ready', channel.queue))
$$;

create or replace function jobs.notify_workers(queue text) returns void language sql as $$
    select pg_notify(jobs.channel(notify_workers.queue), notify_workers.queue)
$$;

create or replace function jobs.notify_relay(remote_queue text) returns void language sql as $$
    select pg_notify(jobs.channel(null), notify_relay.remote_queue)
$$;

create or replace function jobs.live_workers(queue text, group_name text) returns table (worker jobs.worker, is_leaving boolean) language sql stable as $$
    select w, w.shutdown_until is not null or d.process is not null
    from jobs.worker w left join jobs.draining_origin d on (d.process, d.release) = (w.process, w.release)
    where w.queue = live_workers.queue and (live_workers.group_name is null or w.stream_group = live_workers.group_name) and w.present_until > jobs.now()
$$;

create or replace function jobs.find_consumer(queue text, group_name text, version text, process text, release text) returns jobs.consumer language sql stable as $$
    select row(find_consumer.version, coalesce(array_agg(distinct (l.worker).version) filter (where (l.worker).version is not null), '{}'),
               coalesce(array_agg(distinct (l.worker).version) filter (where not l.is_leaving), '{}'),
               exists (select from jobs.draining_origin o where (o.process, o.release) = (find_consumer.process, find_consumer.release)))::jobs.consumer
    from jobs.live_workers(find_consumer.queue, find_consumer.group_name) l
$$;

create or replace function jobs.takes_new(consumer jobs.consumer) returns boolean language sql immutable as $$
    select not consumer.is_leaving or cardinality(consumer.staying_versions) = 0
$$;

create or replace function jobs.can_take(waiting jobs.job, consumer jobs.consumer) returns boolean language sql immutable as $$
    select case when waiting.routed or waiting.run_version = any(consumer.living_versions)
                then waiting.run_version = consumer.version and (consumer.is_leaving and waiting.run_version = any(consumer.staying_versions)) is not true
                else jobs.takes_new(consumer) end
$$;

create or replace function jobs.is_next(waiting jobs.job) returns boolean language sql stable as $$
    select waiting.delivery is not null or not exists (
        select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key and e.finished_at is null
            and (e.stream_position < waiting.stream_position or e.delivery is not null) and e.id <> waiting.id)
$$;

create or replace function jobs.is_available(waiting jobs.job, consumer jobs.consumer) returns boolean language sql stable as $$
    select jobs.can_take(waiting, consumer) and (waiting.ordering_key is null or jobs.is_next(waiting))
$$;

create or replace function jobs.is_ready(waiting jobs.job, visible_from timestamptz, at timestamptz) returns boolean language sql immutable as $$
    select waiting.finished_at is null and waiting.visible_at between is_ready.visible_from and is_ready.at
$$;

create or replace function jobs.is_leased(held jobs.job, at timestamptz) returns boolean language sql immutable as $$
    select held.delivery is not null and held.visible_at > is_leased.at
$$;

create or replace function jobs.is_suspended(waiting jobs.job, at timestamptz) returns boolean language sql immutable as $$
    select waiting.suspended and waiting.visible_at > is_suspended.at
$$;

create or replace function jobs.pending_effects(id uuid) returns setof jobs.workflow_step language sql stable as $$
    select s.* from jobs.workflow_step s where s.job = pending_effects.id and s.kind = 'effect' and s.result is null
$$;

create or replace function jobs.is_dead(finished jobs.job) returns boolean language sql immutable as $$
    select finished.has_pending_effects or finished.outcome >= 'failed'
$$;

create or replace function jobs.is_unresolved(finished jobs.job) returns boolean language sql immutable as $$
    select finished.has_pending_effects or finished.outcome >= 'failed' and finished.dead_letter_released_at is null
$$;

create or replace function jobs.is_expired(finished jobs.job, held jobs.queue) returns boolean language sql stable as $$
    select not jobs.is_unresolved(finished) and finished.finished_at <= statement_timestamp() - case when held.stream then interval '1 minute' else held.retention end
       and (finished.outcome < 'failed' or finished.finished_at <= statement_timestamp() - held.retention)
$$;

create or replace function jobs.is_dead_letter(finished jobs.job, held jobs.queue) returns boolean language sql stable as $$
    select jobs.is_dead(finished) and not jobs.is_expired(finished, held)
$$;

create or replace function jobs.readers(name text default null) returns table (queue jobs.queue, held jobs.consumer_group) language sql stable as $$
    select q, g from jobs.queue q left join jobs.consumer_group g on g.stream = q.name where q.stored and q.stream = (g.name is not null) and (readers.name is null or q.name = readers.name)
$$;

create or replace function jobs.has_work(held jobs.queue) returns boolean language sql stable as $$
    select exists (
        select from jobs.job j where j.queue = held.name and j.finished_at is null
        union all select from jobs.job j where j.queue = held.name and jobs.is_dead_letter(j, held)
        union all select from jobs.stream_buffer b where b.stream = held.name
        union all select from jobs.stream_partition p join jobs.stream s on s.name = p.stream where p.stream = held.name and not p.retired and p.first_position < s.next_position)
$$;

create or replace function jobs.holds_history(held jobs.queue) returns boolean language sql stable as $$
    select held.pruned_through > held.receipts_pruned_through or exists (
        select from jobs.job j where j.queue = held.name and jobs.is_dead(j)
        union all select from jobs.signal s where s.queue = held.name
        union all select from jobs.outbox o where o.queue = held.name
        union all select from jobs.inbox r where r.queue = held.name
        union all select from jobs.key_claim c where c.queue = held.name and c.expires_at > jobs.now()
        union all select from jobs.job j where j.queue = held.name and j.finished_at is not null and not jobs.is_unresolved(j) and not held.retired
        union all select from jobs.schedule s where s.queue = held.name and not held.retired
        union all select from jobs.stream s where s.name = held.name and s.next_position > 0 and not held.retired
        union all select from jobs.consumer_group g where g.stream = held.name and not held.retired)
$$;

create or replace function jobs.holds_records(held jobs.queue) returns boolean language sql stable as $$
    select jobs.has_work(held) or jobs.holds_history(held)
$$;

create or replace function jobs.queues(wanted text default null) returns jsonb language sql stable set enable_seqscan = off as $$
    select coalesce(jsonb_object_agg(q.name, jsonb_build_object(
               'name', q.name, 'address', q.address, 'senders', q.senders, 'residence', jobs.residence(q), 'former', q.former, 'is_retired', q.retired, 'contents', array(
                   select c.contents from (values
                       ('work', work.is_left), ('records', work.is_left or jobs.holds_history(q)),
                       ('expiring', exists (select from jobs.job j where j.queue = q.name and j.finished_at is not null and not jobs.is_unresolved(j)
                                            union all select from jobs.signal g where g.queue = q.name
                                            union all select from jobs.key_claim c where c.queue = q.name and c.expires_at > jobs.now())),
                       ('schedules', exists (select from jobs.schedule s where s.queue = q.name)),
                       ('undelivered', exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null))
                   ) c (contents, is_held) where c.is_held))), '{}')
    from jobs.queue q cross join lateral (select jobs.has_work(q) as is_left) work
    where queues.wanted is null or q.name = queues.wanted
$$;

create or replace function jobs.drop_partitions(relations regclass[]) returns void language plpgsql as $$
declare
    dropped regclass;
begin
    for dropped in delete from jobs.stream_partition p where p.relation = any(drop_partitions.relations) returning p.relation loop
        execute format('drop table %s', dropped);
    end loop;
end $$;

create or replace function jobs.define_queue(definition jsonb) returns void language plpgsql as $$
declare
    given record;
    held jobs.queue;
    is_new boolean;
    changes boolean;
begin
    select d.name, d.address, d.senders, d.destination, (d.receiver->>'origin')::uuid as receiver, d.receiver->'former' as former, d.retention, d.stream,
           d.is_stream is null as stored, coalesce(d.is_stream, d.stream is not null) as streams into given
        from jsonb_to_record(definition) d (name text, address text, senders text[], destination text, receiver jsonb, is_stream boolean, retention interval, stream jsonb);
    insert into jobs.queue (name, stream, stored, destination, receiver, retention) values (given.name, given.streams, given.stored, given.destination, given.receiver, given.retention)
        on conflict (name) do nothing;
    is_new := found;
    select q.* into held from jobs.queue q where q.name = given.name for no key update;
    if held.moving is not null then
        raise exception 'queue or stream % moves to another database', held.name using errcode = '55006';
    end if;
    changes := (held.stream, held.stored, held.destination) is distinct from (given.streams, given.stored, given.destination) or coalesce(held.receiver <> given.receiver, false);
    if changes then
        perform from jobs.queue q where q.name = held.name for update;
        if (held.stream = given.streams and not held.stored and (held.receiver is null or not given.stored and (held.receiver = given.receiver or given.former ? held.receiver::text))) is not true then
            if jobs.holds_records(held) then
                raise exception 'queue or stream % cannot change kind or destination while it holds records', held.name using errcode = 'JB005';
            end if;
            update jobs.queue q set former = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where q.name = held.name;
            delete from jobs.schedule s where s.queue = held.name;
            delete from jobs.consumer_group g where g.stream = held.name;
            update jobs.stream_partition p set retired = true where p.stream = held.name;
            delete from jobs.stream s where s.name = held.name;
        end if;
    end if;
    update jobs.queue q set address = given.address, senders = given.senders, stream = given.streams, stored = given.stored, destination = given.destination, retired = false,
                            receiver = coalesce(given.receiver, case when given.destination = q.destination then q.receiver end),
                            recoverable_since = case when given.destination = q.destination then q.recoverable_since end,
                            retention = coalesce(given.retention, case when given.destination = q.destination then q.retention end), route = case when changes then uuidv7() else q.route end
        where q.name = held.name;
    insert into jobs.stream (name, next_position, partition_size, max_bytes)
        select given.name, coalesce((select max(p.end_position) from jobs.stream_partition p where p.stream = given.name), 0), (given.stream->>'partition_size')::bigint, (given.stream->>'max_bytes')::bigint
        where given.stream is not null
        on conflict (name) do update set partition_size = excluded.partition_size, max_bytes = excluded.max_bytes;
    perform jobs.deliver_waiting(q) from jobs.queue q where q.name = given.name and q.stored and not held.stored;
    perform jobs.notify_workers('') from jobs.queue q where q.name = given.name and (is_new or q is distinct from held);
end $$;

create or replace function jobs.declare_queues(definitions jsonb) returns jsonb language plpgsql as $$
begin
    perform jobs.retire(q.name) from jobs.queue q
        where not q.retired and q.moving is null and not exists (select from jsonb_array_elements(definitions) d where d->>'name' = q.name);
    perform jobs.define_queue(d) from jsonb_array_elements(definitions) d;
    return jobs.queues();
end $$;

create or replace function jobs.lease_lock(queue text) returns bigint language sql immutable as $$
    select hashtextextended(jsonb_build_array('jobs.lease', lease_lock.queue)::text, 0)
$$;

create or replace function jobs.pause(queue text, paused boolean default true) returns boolean language sql as $$
    select jobs.prepare_write();
    select jobs.require_stored(jobs.require_queue(pause.queue, (select q from jobs.queue q where q.name = pause.queue for no key update)), null, true);
    select pg_advisory_xact_lock(jobs.lease_lock(pause.queue));
    with changed as (update jobs.queue q set paused = pause.paused where q.name = pause.queue and q.paused <> pause.paused returning jobs.notify_workers(q.name))
    select exists (select from changed)
$$;

create or replace function jobs.retire(queue text) returns boolean language plpgsql as $$
declare
    named constant jobs.queue := jobs.require_queue(retire.queue, (select q from jobs.queue q where q.name = retire.queue for update));
begin
    if named.moving is not null then
        raise exception 'queue or stream % moves to another database', named.name using errcode = '55006';
    end if;
    update jobs.queue q set retired = true, paused = false where q.name = named.name and not q.retired;
    perform jobs.notify_workers(named.name) where found;
    return found;
end $$;
