create or replace function jobs.now() returns timestamptz language sql stable as $$
    select greatest(clock_timestamp() + i.clock_offset, i.clock_read_at) from jobs.installation i
$$;

create or replace function jobs.find_queue(name text) returns jobs.queue language plpgsql stable as $$
declare
    named jobs.queue;
begin
    select * into named from jobs.queue q where q.name = find_queue.name;
    if not found then
        raise exception 'queue or stream % is not known in this database', find_queue.name using errcode = 'JB002';
    end if;
    return named;
end $$;

create or replace function jobs.authorize_send(name text) returns jobs.queue language plpgsql as $$
declare
    named jobs.queue;
begin
    perform jobs.detect_lost_client();
    select * into named from jobs.queue q where q.name = authorize_send.name for key share;
    if not found then
        named := jobs.find_queue(authorize_send.name);
    end if;
    if not (session_user = any(named.senders) or has_table_privilege(session_user, 'jobs.job', 'INSERT')) then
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

create or replace function jobs.digest(queue text, id uuid, signal text, key text, delay interval, message json, headers jsonb) returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.signal, digest.key, digest.delay, digest.message::jsonb,
        digest.headers - array(select name from jsonb_object_keys(digest.headers) name where lower(name) in ('traceparent', 'tracestate')))::text, 'UTF8'))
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

create or replace function jobs.takes_new(queue text, version text) returns boolean language sql stable as $$
    select not exists (select from jobs.worker_version own join jobs.worker_version other on other.queue = own.queue and other.first_leased_at > own.first_leased_at and other.present_until > jobs.now()
                       where own.queue = takes_new.queue and own.version = takes_new.version)
$$;

create or replace function jobs.is_ready_for(waiting jobs.job, version text) returns boolean language sql stable as $$
    select (waiting.ordering_key is null or not exists (
                select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key
                    and e.finished_at is null and e.stream_position < waiting.stream_position))
       and (is_ready_for.version is null or waiting.run_version = is_ready_for.version or not exists (
                select from jobs.worker_version other left join jobs.worker_version own on own.queue = other.queue and own.version = is_ready_for.version
                where other.queue = waiting.queue and other.version <> is_ready_for.version and other.present_until > jobs.now()
                    and (other.version = waiting.run_version or other.first_leased_at > own.first_leased_at)))
$$;

create or replace function jobs.holds_records(held jobs.queue) returns boolean language sql stable as $$
    select held.pruned_through > held.receipts_pruned_through or exists (
        select from jobs.job j where j.queue = held.name and j.finished_at is null
        union all select from jobs.job j where j.queue = held.name and j.outcome >= 'failed'
        union all select from jobs.signal s where s.queue = held.name
        union all select from jobs.outbox o where o.queue = held.name
        union all select from jobs.inbox r where r.queue = held.name
        union all select from jobs.stream_buffer b where b.stream = held.name
        union all select from jobs.stream_partition p join jobs.stream s on s.name = p.stream where p.stream = held.name and p.first_position < s.next_position
        union all select from jobs.job j where j.queue = held.name and j.outcome < 'failed' and not held.retired
        union all select from jobs.schedule s where s.queue = held.name and not held.retired
        union all select from jobs.stream s where s.name = held.name and s.next_position > 0 and not held.retired
        union all select from jobs.consumer_group g where g.stream = held.name and not held.retired)
$$;

create or replace function jobs.drop_partitions(relations regclass[]) returns void language plpgsql as $$
declare
    dropped regclass;
begin
    for dropped in delete from jobs.stream_partition p where p.relation = any(drop_partitions.relations) returning p.relation loop
        execute format('drop table %s', dropped);
    end loop;
end $$;

create or replace function jobs.define_queue(name text, stream boolean, retention interval, senders text[], remote_app text, partition_size bigint, max_bytes bigint, remote_database jsonb)
    returns void language plpgsql as $$
#variable_conflict use_column
declare
    held jobs.queue;
begin
    insert into jobs.queue as q (name, stream, retention, senders, remote_app, remote_database)
        values (define_queue.name, define_queue.stream, define_queue.retention, define_queue.senders, define_queue.remote_app, define_queue.remote_database)
        on conflict (name) do update set stream = excluded.stream, retention = coalesce(excluded.retention, q.retention), senders = excluded.senders,
                                         remote_app = excluded.remote_app, remote_database = excluded.remote_database, retired = false
        returning old.* into held;
    if (held.stream, coalesce(held.remote_database, to_jsonb(held.remote_app))) is distinct from (define_queue.stream, coalesce(define_queue.remote_database, to_jsonb(define_queue.remote_app)))
       and held.name is not null then
        perform from jobs.queue q where q.name = held.name for update;
        if (held.stream, held.remote_app, define_queue.remote_app is null) is distinct from (define_queue.stream, '', false) and jobs.holds_records(held) then
            raise exception 'queue or stream % cannot change kind or destination while it holds records', held.name using errcode = 'JB005';
        end if;
        delete from jobs.schedule s where s.queue = held.name;
        delete from jobs.consumer_group g where g.stream = held.name;
        perform jobs.drop_partitions(array(select p.relation from jobs.stream_partition p where p.stream = held.name));
        delete from jobs.stream s where s.name = held.name;
    end if;
    insert into jobs.stream (name, partition_size, max_bytes)
        select define_queue.name, define_queue.partition_size, define_queue.max_bytes where define_queue.stream and define_queue.remote_app is null
        on conflict (name) do update set partition_size = excluded.partition_size, max_bytes = excluded.max_bytes;
    perform jobs.notify_workers('');
end $$;

create or replace function jobs.pause(queue text, paused boolean default true) returns boolean language sql as $$
    with changed as (update jobs.queue q set paused = pause.paused where q.name = pause.queue and q.paused <> pause.paused returning jobs.notify_workers(q.name))
    select exists (select from changed) from jobs.require_local_queue(pause.queue, null)
$$;

create or replace function jobs.forget_destination(name text) returns void language plpgsql as $$
begin
    if (jobs.find_queue(forget_destination.name)).remote_app is null then
        raise exception 'queue or stream % is stored in this database', forget_destination.name using errcode = 'JB005';
    end if;
    delete from jobs.outbox o where o.queue = forget_destination.name and o.acknowledged_at is not null;
    update jobs.outbox o set accepted_position = null where o.queue = forget_destination.name and o.accepted_position is not null;
    update jobs.queue q set remote_app = '', remote_database = null, receipts_pruned_through = q.pruned_through where q.name = forget_destination.name;
    perform jobs.notify_workers('');
end $$;
