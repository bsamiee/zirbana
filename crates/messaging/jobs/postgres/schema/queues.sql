create or replace function jobs.now() returns timestamptz language sql stable as $$
    select greatest(clock_timestamp() + i.clock_offset, i.clock_read_at) from jobs.installation i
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

create or replace function jobs.sending_queue(name text) returns jobs.queue language plpgsql as $$
begin
    perform jobs.prepare_write();
    return jobs.require_queue(sending_queue.name, (select q from jobs.queue q where q.name = sending_queue.name for key share));
end $$;

create or replace function jobs.authorize_send(name text) returns jobs.queue language plpgsql as $$
declare
    named jobs.queue := jobs.sending_queue(authorize_send.name);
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

create or replace function jobs.require_local_queue(name text, stream boolean) returns jobs.queue language plpgsql stable as $$
declare
    named jobs.queue := jobs.find_queue(require_local_queue.name);
begin
    if named.remote_app is not null then
        raise exception '% % is stored in the database of app %', case when named.stream then 'stream' else 'queue' end, named.name, named.remote_app using errcode = 'JB005';
    end if;
    if named.stream <> require_local_queue.stream then
        raise exception '% is a %', named.name, case when named.stream then 'stream' else 'queue' end using errcode = 'JB005';
    end if;
    return named;
end $$;

create or replace function jobs.digest(queue text, id uuid, signal text, key text, delay interval, message json, headers jsonb, key_retention interval default null)
    returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.signal, digest.key, extract(epoch from digest.delay), extract(epoch from digest.key_retention),
        digest.message::jsonb, digest.headers - array(select name from jsonb_object_keys(digest.headers) name where lower(name) in ('traceparent', 'tracestate')))::text, 'UTF8'))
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

create or replace function jobs.preferred_version(queue text, group_name text, previous text default null) returns text language sql stable as $$
    select v.version from jobs.worker_version v
    where v.queue = preferred_version.queue and v.stream_group = preferred_version.group_name and v.present_until > jobs.now()
    order by (v.version = preferred_version.previous) desc, v.first_leased_at desc, v.version desc limit 1
$$;

create or replace function jobs.is_ready_for(waiting jobs.job, version text) returns boolean language sql stable as $$
    select (waiting.ordering_key is null or waiting.delivery is not null
            or not exists (select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key
                               and e.finished_at is null and e.stream_position < waiting.stream_position)
           and not exists (select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key and e.delivery is not null))
       and case when waiting.routed then waiting.run_version = is_ready_for.version
                else jobs.preferred_version(waiting.queue, waiting.stream_group, waiting.run_version) is not distinct from is_ready_for.version end
$$;

create or replace function jobs.pending_effects(id uuid) returns setof jobs.workflow_step language sql stable as $$
    select s.* from jobs.workflow_step s where s.job = pending_effects.id and s.kind = 'effect' and s.result is null
$$;

create or replace function jobs.is_unresolved(finished jobs.job) returns boolean language sql immutable as $$
    select finished.has_pending_effects or finished.outcome >= 'failed' and finished.dead_letter_released_at is null
$$;

create or replace function jobs.is_expired(finished jobs.job, held jobs.queue) returns boolean language sql stable as $$
    select not jobs.is_unresolved(finished) and finished.finished_at <= statement_timestamp() - case when held.stream then interval '1 minute' else held.retention end
       and (finished.outcome < 'failed' or finished.finished_at <= statement_timestamp() - held.retention)
$$;

create or replace function jobs.is_dead_letter(finished jobs.job, held jobs.queue) returns boolean language sql stable as $$
    select (finished.has_pending_effects or finished.outcome >= 'failed') and not jobs.is_expired(finished, held)
$$;

create or replace function jobs.has_work(held jobs.queue) returns boolean language sql stable as $$
    select exists (
        select from jobs.job j where j.queue = held.name and j.finished_at is null
        union all select from jobs.job j where j.queue = held.name and jobs.is_dead_letter(j, held)
        union all select from jobs.stream_buffer b where b.stream = held.name
        union all select from jobs.stream_partition p join jobs.stream s on s.name = p.stream where p.stream = held.name and p.first_position < s.next_position)
$$;

create or replace function jobs.holds_records(held jobs.queue) returns boolean language sql stable as $$
    select held.pruned_through > held.receipts_pruned_through or jobs.has_work(held) or exists (
        select from jobs.job j where j.queue = held.name and (j.has_pending_effects or j.outcome >= 'failed')
        union all select from jobs.signal s where s.queue = held.name
        union all select from jobs.outbox o where o.queue = held.name
        union all select from jobs.inbox r where r.queue = held.name
        union all select from jobs.key_claim c where c.queue = held.name and c.expires_at > statement_timestamp()
        union all select from jobs.job j where j.queue = held.name and j.finished_at is not null and not jobs.is_unresolved(j) and not held.retired
        union all select from jobs.schedule s where s.queue = held.name and not held.retired
        union all select from jobs.stream s where s.name = held.name and s.next_position > 0 and not held.retired
        union all select from jobs.consumer_group g where g.stream = held.name and not held.retired)
$$;

create or replace function jobs.queues(wanted text default null) returns json language sql stable set enable_seqscan = off as $$
    select coalesce(json_object_agg(q.name, json_build_object(
               'name', q.name, 'address', q.address, 'senders', q.senders, 'app', q.remote_app, 'database', q.remote_database, 'is_stream', q.stream, 'route', q.route,
               'retention', (extract(epoch from q.retention) * 1000000)::bigint || 'us', 'stream', to_json(s), 'is_retired', q.retired, 'contents', array(
                   select c.contents from (values
                       ('work', jobs.has_work(q)), ('records', jobs.holds_records(q)),
                       ('expiring', exists (select from jobs.job j where j.queue = q.name and j.finished_at is not null and not jobs.is_unresolved(j)
                                            union all select from jobs.signal g where g.queue = q.name
                                            union all select from jobs.key_claim c where c.queue = q.name and c.expires_at > statement_timestamp())),
                       ('undelivered', exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null))
                   ) c (contents, is_held) where c.is_held))), '{}')
    from jobs.queue q left join jobs.stream s on s.name = q.name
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
begin
    select d.*, coalesce(d.is_stream, d.stream is not null) as streams into given
        from jsonb_to_record(definition) d (name text, address text, senders text[], app text, database text, is_stream boolean, retention interval, stream jsonb);
    insert into jobs.queue as q (name, address, stream, retention, senders, remote_app, remote_database)
        values (given.name, given.address, given.streams, given.retention, given.senders, given.app, given.database)
        on conflict (name) do update set address = excluded.address, stream = excluded.stream, retention = coalesce(excluded.retention, q.retention), senders = excluded.senders,
                                         remote_app = excluded.remote_app, remote_database = excluded.remote_database, retired = false
        returning old.* into held;
    if held.name is not null and (held.stream, coalesce(held.remote_database, held.remote_app)) is distinct from (given.streams, coalesce(given.database, given.app)) then
        perform from jobs.queue q where q.name = held.name for update;
        if (held.stream, held.remote_app, given.app is null) is distinct from (given.streams, '', false) and jobs.holds_records(held) then
            raise exception 'queue or stream % cannot change kind or destination while it holds records', held.name using errcode = 'JB005';
        end if;
        update jobs.queue q set route = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where q.name = held.name;
        delete from jobs.schedule s where s.queue = held.name;
        delete from jobs.consumer_group g where g.stream = held.name;
        perform jobs.drop_partitions(array(select p.relation from jobs.stream_partition p where p.stream = held.name));
        delete from jobs.stream s where s.name = held.name;
    end if;
    insert into jobs.stream (name, partition_size, max_bytes)
        select given.name, (given.stream->>'partition_size')::bigint, (given.stream->>'max_bytes')::bigint where given.stream is not null
        on conflict (name) do update set partition_size = excluded.partition_size, max_bytes = excluded.max_bytes;
    perform jobs.notify_workers('') from jobs.queue q where q.name = given.name and q is distinct from held;
end $$;

create or replace function jobs.declare_queues(definitions jsonb) returns json language plpgsql as $$
begin
    perform jobs.retire(q.name) from jobs.queue q where not q.retired and not exists (select from jsonb_array_elements(definitions) d where d->>'name' = q.name);
    perform jobs.define_queue(d) from jsonb_array_elements(definitions) d;
    return jobs.queues();
end $$;

create or replace function jobs.pause(queue text, paused boolean default true) returns boolean language sql as $$
    with changed as (update jobs.queue q set paused = pause.paused where q.name = pause.queue and q.paused <> pause.paused returning jobs.notify_workers(q.name))
    select exists (select from changed) from jobs.require_local_queue(pause.queue, null)
$$;

create or replace function jobs.retire(queue text) returns boolean language sql as $$
    with held as (select q.name from jobs.queue q where q.name = retire.queue and not q.retired for update),
         changed as (update jobs.queue q set retired = true, paused = false from held h where q.name = h.name returning jobs.notify_workers(q.name))
    select exists (select from changed) from jobs.find_queue(retire.queue)
$$;

create or replace function jobs.forget_destination(name text) returns void language plpgsql as $$
declare
    named jobs.queue := jobs.require_queue(forget_destination.name, (select q from jobs.queue q where q.name = forget_destination.name for update));
begin
    if named.remote_app is null then
        raise exception 'queue or stream % is stored in this database', forget_destination.name using errcode = 'JB005';
    end if;
    delete from jobs.outbox o where o.queue = forget_destination.name and o.acknowledged_at is not null;
    update jobs.outbox o set accepted_position = null where o.queue = forget_destination.name and o.accepted_position is not null;
    update jobs.queue q set remote_app = '', remote_database = null, route = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where q.name = named.name;
    perform jobs.notify_workers('');
end $$;
