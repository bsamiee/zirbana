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

create or replace function jobs.authorize_send(name text) returns jobs.queue language plpgsql stable as $$
declare
    named jobs.queue := jobs.find_queue(authorize_send.name);
begin
    if not (session_user = any(named.senders) or has_table_privilege(session_user, 'jobs.job', 'INSERT')) then
        raise exception 'role % sends to no % %', session_user, case when named.stream then 'stream' else 'queue' end, authorize_send.name using errcode = '42501';
    end if;
    return named;
end $$;

create or replace function jobs.require_local_queue(name text, stream boolean) returns jobs.queue language plpgsql stable as $$
declare
    named jobs.queue := jobs.find_queue(require_local_queue.name);
begin
    if named.remote_app is not null then
        raise exception '% % is stored in the database of app %', case when named.stream then 'stream' else 'queue' end, require_local_queue.name, named.remote_app
            using errcode = 'JB005';
    end if;
    if named.stream <> require_local_queue.stream then
        raise exception '% is a %', require_local_queue.name, case when named.stream then 'stream' else 'queue' end using errcode = 'JB005';
    end if;
    return named;
end $$;

create or replace function jobs.retention_horizon(remote_restore_window interval) returns interval language sql stable as $$
    select greatest(s.restore_window, retention_horizon.remote_restore_window, interval '1 day') from jobs.installation s
$$;

create or replace function jobs.visible_after(delay interval) returns timestamptz language sql as $$
    select greatest(clock_timestamp(), s.floor_sampled_at) + coalesce(visible_after.delay, '0') from jobs.installation s
$$;

create or replace function jobs.without_trace(headers jsonb) returns jsonb language sql immutable as $$
    select without_trace.headers - '{traceparent,tracestate}'::text[]
$$;

create or replace function jobs.digest(queue text, id uuid, signal text, key text, delay interval, message json, headers jsonb) returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.signal, digest.key, digest.delay, digest.message::jsonb, jobs.without_trace(digest.headers))::text, 'UTF8'))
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

create or replace function jobs.define_queue(name text, stream boolean, retention interval, senders text[], remote_app text default null, partition_size bigint default 200000, max_bytes bigint default null) returns void language sql as $$
    insert into jobs.queue (name, stream, retention, senders, remote_app)
        values (define_queue.name, define_queue.stream, coalesce(define_queue.retention, '7 days'), define_queue.senders, define_queue.remote_app)
        on conflict (name) do update set stream = excluded.stream, retention = coalesce(define_queue.retention, queue.retention), senders = excluded.senders, remote_app = excluded.remote_app;
    insert into jobs.stream (name, partition_size, max_bytes)
        select define_queue.name, define_queue.partition_size, define_queue.max_bytes where define_queue.stream and define_queue.remote_app is null
        on conflict (name) do update set partition_size = excluded.partition_size, max_bytes = excluded.max_bytes;
    select jobs.notify_workers('');
$$;

create or replace function jobs.finished_through(held jobs.consumer_group) returns bigint language sql stable as $$
    select coalesce(min(j.stream_position), held.position) from jobs.job j where j.queue = held.stream and j.stream_group = held.name and j.state = 'waiting'
$$;

create or replace function jobs.unblocks(ended jobs.job) returns boolean language sql stable as $$
    select unblocks.ended.ordering_key is not null or exists (
        select from jobs.consumer_group g join jobs.stream s on s.name = g.stream
        where g.stream = unblocks.ended.queue and g.name = unblocks.ended.stream_group and g.position - unblocks.ended.stream_position >= s.partition_size)
$$;

create or replace function jobs.has_unread(held jobs.consumer_group) returns boolean language sql stable as $$
    select held.position < s.next_position and held.position - jobs.finished_through(held) < s.partition_size from jobs.stream s where s.name = held.stream
$$;
