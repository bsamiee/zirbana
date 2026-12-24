create or replace function jobs.detect_lost_client() returns void language sql as $$
    select set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true)
$$;

create or replace function jobs.operation_id() returns uuid language plpgsql as $$
declare
    job text := nullif(current_setting('jobs_operation.job', true), '');
    sent int;
begin
    if job is null then
        return uuidv7();
    end if;
    sent := current_setting('jobs_operation.sent', true)::int + 1;
    perform set_config('jobs_operation.sent', sent::text, true);
    return md5(concat_ws('/', job, current_setting('jobs_operation.position', true), sent))::uuid;
end $$;

create or replace function jobs.set_operation_context(job uuid, step int) returns void language sql as $$
    select jobs.detect_lost_client();
    select set_config('jobs_operation.sent', case when current_setting('jobs_operation.job', true) = set_operation_context.job::text
                                                   and current_setting('jobs_operation.position', true) = set_operation_context.step::text
                                                  then current_setting('jobs_operation.sent', true) else '0' end, true),
           set_config('jobs_operation.job', set_operation_context.job::text, true), set_config('jobs_operation.position', set_operation_context.step::text, true)
$$;

create or replace function jobs.enqueue(job_id uuid, queue_name text, message json, headers jsonb, dedup_key text, delay interval, sent_at timestamptz) returns uuid language plpgsql as $$
declare
    got uuid := (select j.id from jobs.job j where j.id = job_id);
begin
    if got is null then
        insert into jobs.job as j (id, queue, message, headers, key, visible_at, enqueued_at)
            values (job_id, queue_name, enqueue.message, enqueue.headers, dedup_key, jobs.now() + coalesce(delay, '0'), sent_at)
            on conflict (queue, key) where finished_at is null and key is not null do select returning j.id into got;
        if got = job_id then
            perform jobs.notify_workers(queue_name);
        end if;
    end if;
    return got;
end $$;

create or replace function jobs.enqueue_outbox(id uuid, queue text, message json, headers jsonb, key text, signal text, delay interval) returns void language sql as $$
    insert into jobs.outbox (id, queue, message, headers, key, signal, delay, digest)
        values (enqueue_outbox.id, enqueue_outbox.queue, enqueue_outbox.message, enqueue_outbox.headers, enqueue_outbox.key, enqueue_outbox.signal, enqueue_outbox.delay,
                jobs.digest(enqueue_outbox.queue, enqueue_outbox.id, enqueue_outbox.signal, enqueue_outbox.key, enqueue_outbox.delay, enqueue_outbox.message, enqueue_outbox.headers))
        on conflict do nothing;
    select jobs.notify_relay(enqueue_outbox.queue);
$$;

create or replace function jobs.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}') returns uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue := jobs.authorize_send(send.name);
    made uuid := jobs.operation_id();
begin
    if send.delay < interval '0' or named.stream and send.delay is not null then
        raise exception '% % takes no delay of %', case when named.stream then 'stream' else 'queue' end, send.name, send.delay using errcode = 'JB003';
    end if;
    if named.remote_app is not null then
        perform jobs.enqueue_outbox(made, send.name, send.message, send.headers, send.key, null, send.delay);
        return made;
    end if;
    perform send.message::jsonb;
    if named.stream then
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at) values (made, send.name, send.key, send.message, send.headers, clock_timestamp()) on conflict do nothing;
        perform jobs.notify_workers(send.name);
        return made;
    end if;
    return jobs.enqueue(made, send.name, send.message, send.headers, send.key, send.delay, clock_timestamp());
end $$;

create or replace function jobs.enqueue_scheduled(name text, due timestamptz, first boolean, schedule_name text default '') returns timestamptz language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    named jobs.queue;
begin
    if due > clock_timestamp() + interval '1 minute' then
        return null;
    end if;
    perform from jobs.queue q where q.name = enqueue_scheduled.name for key share;
    named := jobs.require_local_queue(enqueue_scheduled.name, false);
    insert into jobs.schedule as s (queue, name, last_scheduled_at) values (enqueue_scheduled.name, schedule_name, due)
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where not first and s.last_scheduled_at < excluded.last_scheduled_at;
    if not found then
        return (select s.last_scheduled_at from jobs.schedule s where s.queue = enqueue_scheduled.name and s.name = schedule_name);
    end if;
    if not named.retired then
        perform jobs.enqueue(uuidv7(), named.name, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, greatest(due - clock_timestamp(), '0'), clock_timestamp());
    end if;
    return due;
end $$;

create or replace function jobs.is_ready_for(waiting jobs.job, version text) returns boolean language sql stable as $$
    select (waiting.ordering_key is null or not exists (
                select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key
                    and e.finished_at is null and e.stream_group <> '' and e.stream_position < waiting.stream_position))
       and (waiting.run_version is null or is_ready_for.version is null or waiting.run_version = is_ready_for.version or not exists (
                select from jobs.worker_version c left join jobs.worker_version o on o.queue = c.queue and o.version = is_ready_for.version
                where c.queue = waiting.queue and c.first_leased_at > coalesce(o.first_leased_at, 'infinity')))
$$;

create or replace function jobs.lease(name text, attempts int, wanted int, lease interval, version text, group_name text default '', from_start boolean default null, at_position bigint default null)
    returns table (id uuid, delivery uuid, attempt int, enqueued_at timestamptz, headers jsonb, message json, stream_position bigint) language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    named jobs.queue := jobs.require_local_queue(lease.name, lease.group_name <> '');
    observed timestamptz := jobs.now();
    taken int;
begin
    return query
    with candidates as (
        select w.id, w.visible_at, w.attempt >= lease.attempts as exhausted, octet_length(w.message::text)::bigint as bytes
        from jobs.job w
        where not named.paused and w.queue = lease.name and w.stream_group = lease.group_name and w.finished_at is null
          and w.visible_at between named.visible_from and observed and jobs.is_ready_for(w, lease.version)
        order by w.visible_at, w.id limit (lease.wanted::bigint * 4) for update skip locked
    ), exhausted as (
        update jobs.job j set outcome = 'attempts', finished_at = clock_timestamp(), delivery = null from candidates c where j.id = c.id and c.exhausted
    ), ranked as (
        select c.*, row_number() over ordered as turn, sum(c.bytes) over ordered as spent from candidates c where not c.exhausted window ordered as (order by c.visible_at, c.id)
    ), claimed as (
        update jobs.job j
        set attempt = j.attempt + 1, delivery = uuidv7(), visible_at = observed + lease.lease, replayed = 0, lease_version = lease.version,
            run_version = case when j.run_version is not null then lease.version end
        from ranked r where j.id = r.id and r.turn <= lease.wanted and (r.turn = 1 or r.spent <= pg_size_bytes(current_setting('work_mem')))
        returning j.*, r.turn
    ), versioned as (
        insert into jobs.worker_version (queue, version, first_leased_at) select distinct c.queue, lease.version, observed from claimed c where lease.version is not null on conflict do nothing
    )
    select c.id, c.delivery, c.attempt, c.enqueued_at, c.headers::jsonb, c.message, c.stream_position from claimed c order by c.stream_position, c.turn;
    get diagnostics taken = row_count;
    if lease.from_start is not null and taken < lease.wanted then
        perform jobs.feed_group(lease.name, lease.group_name, lease.wanted - taken, lease.from_start, lease.at_position);
        return query select * from jobs.lease(lease.name, lease.attempts, lease.wanted - taken, lease.lease, lease.version, lease.group_name);
    end if;
end $$;

create or replace function jobs.next_visible(name text, version text, group_name text default '') returns bigint language sql as $$
    select case when exists (select from jobs.consumer_group g where g.stream = q.name and g.name = next_visible.group_name and jobs.has_unread(g)) then 0
                else (select (extract(epoch from w.visible_at - jobs.now()) * 1000000)::bigint from jobs.job w
                      where w.queue = q.name and w.stream_group = next_visible.group_name and w.finished_at is null and w.visible_at >= q.visible_from and jobs.is_ready_for(w, next_visible.version)
                      order by w.visible_at limit 1) end
    from jobs.queue q where q.name = next_visible.name and not q.paused
$$;

create or replace function jobs.has_unread_steps(held jobs.job) returns boolean language sql stable as $$
    select exists (select from jobs.workflow_step o where o.job = held.id and o.position > held.replayed)
$$;

create or replace function jobs.update_deliveries(ids uuid[], deliveries uuid[], changes text[], delays interval[]) returns setof jobs.lease_status language sql set lock_timeout = '1s' as $$
    with asked as (select * from unnest(update_deliveries.ids, update_deliveries.deliveries, update_deliveries.changes, update_deliveries.delays) with ordinality a (id, delivery, requested, delay, n)),
         held as (select j.id, a.delay, case when a.requested = 'done' and jobs.has_unread_steps(j) then 'diverged' else a.requested end as change
                  from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked),
         renewed as (update jobs.job j set visible_at = jobs.now() + h.delay from held h where j.id = h.id and h.change = 'renew'),
         returned as (update jobs.job j set visible_at = jobs.now() + coalesce(h.delay, '0'), attempt = j.attempt - (h.change = 'release')::int, settled = j.delivery, delivery = null
                      from held h where j.id = h.id and h.change in ('retry', 'release') returning j.queue),
         ended as (update jobs.job j set outcome = h.change::jobs.job_outcome, finished_at = clock_timestamp(), settled = j.delivery, delivery = null
                   from held h where j.id = h.id and h.change not in ('renew', 'retry', 'release') returning j.queue, jobs.unblocks(j) as wakes),
         woken as (select jobs.notify_workers(w.queue) from (select queue from returned union select queue from ended where wakes) w)
    select case when h.id is not null or j.settled = a.delivery and (a.requested = 'renew' or (a.requested = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when j.delivery = a.delivery then 'busy' else 'lost' end::jobs.lease_status
    from asked a left join held h on h.id = a.id left join jobs.job j on j.id = a.id cross join (select count(*) from woken) woke order by a.n
$$;

create or replace function jobs.lock_leased_job(job uuid, delivery uuid) returns jobs.job language plpgsql as $$
declare
    got jobs.job;
begin
    select * into got from jobs.job j where j.id = lock_leased_job.job for update;
    if got.delivery is distinct from lock_leased_job.delivery or got.delivery is null then
        raise exception 'delivery % of job % no longer holds its lease', lock_leased_job.delivery, lock_leased_job.job using errcode = 'JB001';
    end if;
    return got;
end $$;

create or replace function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql as $$
begin
    perform from jobs.job j where j.id = complete.id for update;
    if exists (select from jobs.job j where j.id = complete.id and j.settled = complete.delivery and j.outcome = 'done') then
        return false;
    end if;
    if jobs.has_unread_steps(jobs.lock_leased_job(complete.id, complete.delivery)) then
        raise exception 'job % completes before it replayed all of its recorded operations', complete.id using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(complete.id, 0);
    perform jobs.update_deliveries(array[complete.id], array[complete.delivery], array['done'], array[null::interval]);
    return true;
end $$;
