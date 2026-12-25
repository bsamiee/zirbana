create or replace function jobs.detect_lost_client() returns void language sql as $$
    select set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true)
$$;

create or replace function jobs.operation_id() returns uuid language plpgsql as $$
declare
    operation text := nullif(current_setting('jobs_operation.id', true), '');
    sent int;
begin
    if operation is null then
        return uuidv7();
    end if;
    sent := current_setting('jobs_operation.sent', true)::int + 1;
    perform set_config('jobs_operation.sent', sent::text, true);
    return md5(concat_ws('/', operation, sent))::uuid;
end $$;

create or replace function jobs.set_operation_context(job uuid, step int) returns void language sql as $$
    select jobs.detect_lost_client();
    select set_config('jobs_operation.sent', '0', true), set_config('jobs_operation.id', o.id, true)
        from concat_ws('/', set_operation_context.job, set_operation_context.step) o (id) where current_setting('jobs_operation.id', true) is distinct from o.id
$$;

create or replace function jobs.enqueue(job_id uuid, queue_name text, message json, headers jsonb, dedup_key text, delay interval, sent_at timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
begin
    insert into jobs.job as j (id, queue, message, headers, key, visible_at, enqueued_at)
        select job_id, queue_name, enqueue.message, enqueue.headers, dedup_key, jobs.now() + coalesce(delay, '0'), sent_at
        where not exists (select from jobs.job e where e.id = job_id)
        on conflict (queue, key) where finished_at is null and key is not null do select returning j.id into got;
    perform jobs.notify_workers(queue_name) where got = job_id;
    return coalesce(got, job_id);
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
    if send.delay not between interval '0' and interval '365000 days' or named.stream and send.delay is not null then
        raise exception '% % takes no delay of %', case when named.stream then 'stream' else 'queue' end, send.name, send.delay using errcode = 'JB003';
    end if;
    if octet_length(send.key) > 1024 then
        raise exception 'a key of % bytes is longer than the 1024 bytes % can store', octet_length(send.key), send.name using errcode = 'JB003';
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

create or replace function jobs.enqueue_scheduled(queue_name text, schedule_name text, due timestamptz default null) returns table (last_scheduled_at timestamptz, clock timestamptz)
    language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    observed timestamptz := clock_timestamp();
begin
    perform jobs.require_local_queue(queue_name, false);
    insert into jobs.schedule as s (queue, name, last_scheduled_at)
        select q.name, schedule_name, due from jobs.queue q where q.name = queue_name and due <= observed + interval '1 minute' for key share
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where s.last_scheduled_at < excluded.last_scheduled_at;
    perform jobs.enqueue(uuidv7(), q.name, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), jsonb_strip_nulls(jsonb_build_object('schedule', nullif(schedule_name, ''))),
                         null, greatest(due - observed, '0'), observed)
        from jobs.queue q where found and q.name = queue_name and not q.retired;
    return query select (select s.last_scheduled_at from jobs.schedule s where s.queue = queue_name and s.name = schedule_name), observed;
end $$;

create or replace function jobs.finish(job uuid, outcome jobs.job_outcome, reason text) returns void language plpgsql as $$
declare
    ended record;
begin
    update jobs.job j set outcome = finish.outcome, finished_at = clock_timestamp(), failure = finish.reason, settled = coalesce(j.delivery, j.settled), delivery = null
        where j.id = finish.job and (j.ordering_key is null or pg_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) is not null)
        returning j.queue, j.stream_group, j.stream_position, j.ordering_key into ended;
    if ended.stream_position is not null then
        update jobs.job j set visible_at = jobs.now()
            where j.visible_at = 'infinity' and j.id = (
                select n.id from jobs.job n
                where n.queue = ended.queue and n.stream_group = ended.stream_group and n.ordering_key = ended.ordering_key and n.finished_at is null
                order by n.stream_position limit 1);
        perform jobs.notify_workers(ended.queue)
            from jobs.consumer_group g join jobs.stream s on s.name = g.stream
            where g.stream = ended.queue and g.name = ended.stream_group and (ended.ordering_key is not null or g.position - ended.stream_position >= s.partition_size);
    end if;
end $$;

create or replace function jobs.keep_present(queue text, version text, lease interval) returns void language sql strict as $$
    insert into jobs.worker_version as v (queue, version, first_leased_at, present_until)
        select keep_present.queue, keep_present.version, clock.at, clock.at + keep_present.lease from (select jobs.now() as at) clock
        where not exists (select from jobs.worker_version p
                          where p.queue = keep_present.queue and p.version = keep_present.version and p.present_until > clock.at + keep_present.lease / 2)
        on conflict (queue, version) do update set present_until = greatest(v.present_until, excluded.present_until)
$$;

create or replace function jobs.lease(name text, deliveries uuid[], attempts int, lease interval, version text, group_name text default '', from_start boolean default null, at_position bigint default null)
    returns table (id uuid, delivery uuid, attempt int, enqueued_at timestamptz, headers jsonb, message json, stream_position bigint)
    language plpgsql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
#variable_conflict use_column
declare
    named jobs.queue := jobs.require_local_queue(lease.name, lease.group_name <> '');
    observed timestamptz;
    due uuid[];
    exhausted uuid[];
    missing int;
begin
    perform pg_advisory_xact_lock(uuid_hash_extended(lease.deliveries[1], 0));
    perform jobs.keep_present(named.name, lease.version, lease.lease);
    loop
        observed := jobs.now();
        select array_agg(c.id order by c.turn) filter (where not c.is_exhausted and (c.turn = 1 or c.bytes <= pg_size_bytes(current_setting('work_mem')))),
               array_agg(c.id) filter (where c.is_exhausted), cardinality(lease.deliveries) - count(*) filter (where not c.is_exhausted)
            into due, exhausted, missing
            from (select l.id, l.is_exhausted, row_number() over ordered as turn, sum(l.bytes) over ordered as bytes
                  from (select w.id, w.visible_at, w.attempt >= lease.attempts as is_exhausted, case when cardinality(lease.deliveries) > 1 then octet_length(w.message::text) end as bytes
                        from jobs.job w
                        where not named.paused and w.queue = named.name and w.stream_group = lease.group_name and w.finished_at is null
                          and w.visible_at between named.visible_from and observed and (coalesce(w.ordering_key, w.run_version) is null or jobs.is_ready_for(w, lease.version))
                        order by w.visible_at, w.id limit cardinality(lease.deliveries) for update skip locked) l
                  window ordered as (order by l.visible_at, l.id)) c;
        exit when exhausted is null and (missing = 0 or lease.from_start is null) or clock_timestamp() > statement_timestamp() + lease.lease / 2;
        update jobs.job j set delivery = null where j.id = any(exhausted);
        perform jobs.finish(j.id, 'attempts', j.failure) from jobs.job j where j.id = any(exhausted) order by j.ordering_key;
        perform jobs.feed_group(named.name, lease.group_name, missing, lease.from_start, lease.at_position) where lease.from_start is not null;
        lease.from_start := null;
    end loop;
    return query
    with claimed as (
        update jobs.job j set attempt = j.attempt + 1, delivery = c.delivery, visible_at = observed + lease.lease, replayed = 0, lease_version = lease.version
        from unnest(due, lease.deliveries) with ordinality c (id, delivery, turn) where j.id = c.id and j.id = any(due) returning j.*, c.turn
    )
    select c.id, c.delivery, c.attempt, c.enqueued_at, c.headers::jsonb, c.message, c.stream_position from claimed c order by c.stream_position, c.turn;
end $$;

create or replace function jobs.recover_lease(name text, deliveries uuid[], lease interval, group_name text default '')
    returns table (id uuid, delivery uuid, attempt int, enqueued_at timestamptz, headers jsonb, message json, stream_position bigint)
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    select pg_advisory_xact_lock(uuid_hash_extended(recover_lease.deliveries[1], 0));
    with taken as (
        select w.id, clock.until
        from jobs.require_local_queue(recover_lease.name, recover_lease.group_name <> '') q cross join (select jobs.now() + recover_lease.lease as until) clock
            join jobs.job w on w.queue = q.name and w.stream_group = recover_lease.group_name and w.finished_at is null and w.visible_at between q.visible_from and clock.until
        where w.delivery = any(recover_lease.deliveries)
        order by w.visible_at desc limit cardinality(recover_lease.deliveries) for update of w
    ), renewed as (
        update jobs.job j set visible_at = t.until from taken t where j.id = t.id returning j.*
    )
    select r.id, r.delivery, r.attempt, r.enqueued_at, r.headers::jsonb, r.message, r.stream_position from renewed r
        order by r.stream_position, array_position(recover_lease.deliveries, r.delivery)
$$;

create or replace function jobs.next_visible(name text, version text, group_name text default '') returns bigint language sql set enable_seqscan = off as $$
    select case when exists (select from jobs.consumer_group g where g.stream = q.name and g.name = next_visible.group_name and jobs.has_unread(g)) then 0
                else (select (extract(epoch from w.visible_at - jobs.now()) * 1000000)::bigint from jobs.job w
                      where w.queue = q.name and w.stream_group = next_visible.group_name and w.finished_at is null
                        and w.visible_at >= q.visible_from and w.visible_at < 'infinity'
                        and (coalesce(w.ordering_key, w.run_version) is null or jobs.is_ready_for(w, next_visible.version))
                      order by w.visible_at limit 1) end
    from jobs.queue q where q.name = next_visible.name and not q.paused
$$;

create or replace function jobs.has_unread_steps(job uuid, replayed int) returns boolean language sql stable as $$
    select exists (select from jobs.workflow_step o where o.job = has_unread_steps.job and o.position > has_unread_steps.replayed)
$$;

create or replace function jobs.update_deliveries(ids uuid[], deliveries uuid[], changes text[], delays interval[], reasons text[]) returns setof jobs.lease_status
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    with asked as (
        select * from unnest(update_deliveries.ids, update_deliveries.deliveries, update_deliveries.changes, update_deliveries.delays, update_deliveries.reasons)
            with ordinality a (id, delivery, change, delay, reason, turn)
    ), held as (
        select j.id, j.ordering_key, a.delay, a.reason, case when a.change = 'done' and jobs.has_unread_steps(j.id, j.replayed) then 'diverged' else a.change end as change
        from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked
    ), renewed as (
        update jobs.job j set visible_at = jobs.now() + h.delay from held h where j.id = h.id and h.change = 'renew' returning j.queue, j.lease_version, h.delay
    ), returned as (
        update jobs.job j set visible_at = jobs.now() + coalesce(h.delay, '0'), attempt = j.attempt - (h.change = 'release')::int, settled = j.delivery, delivery = null,
                              failure = case h.change when 'retry' then h.reason else j.failure end
        from held h where j.id = h.id and h.change in ('retry', 'release') returning j.queue
    ), present as (
        select jobs.keep_present(r.queue, r.lease_version, max(r.delay)) from renewed r group by r.queue, r.lease_version
    ), woken as (
        select jobs.notify_workers(r.queue) from (select distinct queue from returned) r
    ), ended as (
        select jobs.finish(h.id, h.change::jobs.job_outcome, h.reason) from held h where h.change not in ('renew', 'retry', 'release') order by h.ordering_key
    )
    select case when h.change = a.change or j.settled = a.delivery and (a.change = 'renew' or (a.change = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when h.change = 'diverged' or j.settled = a.delivery and a.change = 'done' and j.outcome = 'diverged' then 'diverged'
                when j.delivery = a.delivery then 'busy' else 'lost' end::jobs.lease_status
    from asked a left join held h on h.id = a.id left join jobs.job j on j.id = a.id
        cross join (select count(*) from present) p cross join (select count(*) from woken) w cross join (select count(*) from ended) e
    order by a.turn
$$;

create or replace function jobs.lock_leased_job(job uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform from jobs.job j where j.id = lock_leased_job.job and j.delivery = lock_leased_job.delivery for update;
    if not found then
        raise exception 'delivery % of job % no longer holds its lease', lock_leased_job.delivery, lock_leased_job.job using errcode = 'JB001';
    end if;
end $$;

create or replace function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql set enable_seqscan = off as $$
declare
    got record;
begin
    select j.replayed, j.settled = complete.delivery and j.outcome = 'done' as is_done into got from jobs.job j where j.id = complete.id for update;
    if got.is_done then
        return false;
    end if;
    perform jobs.lock_leased_job(complete.id, complete.delivery);
    if jobs.has_unread_steps(complete.id, got.replayed) then
        raise exception 'job % completes before it replayed all of its recorded operations', complete.id using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(complete.id, 0);
    perform jobs.finish(complete.id, 'done', null);
    return true;
end $$;

create or replace function jobs.cancel(queue text, id uuid) returns boolean language sql as $$
    select pg_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) from jobs.job j
        where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null and j.ordering_key is not null and j.visible_at = 'infinity';
    with withdrawn as (update jobs.job j set delivery = null where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null returning j.id)
    select count(*) > 0 from (select jobs.finish(w.id, 'cancelled', null) from withdrawn w) ended
$$;

create or replace function jobs.replay(id uuid) returns text language plpgsql as $$
declare
    replayed text;
begin
    update jobs.job j set attempt = 0, replayed = 0, visible_at = jobs.now(), finished_at = null, outcome = null, failure = null from jobs.queue q
        where j.id = replay.id and q.name = j.queue and q.remote_app is null and j.outcome >= 'failed' and j.finished_at > statement_timestamp() - q.retention returning j.queue into replayed;
    perform jobs.notify_workers(replayed) where found;
    return case when replayed is null then 'unavailable' else 'queued' end;
exception when unique_violation then
    return 'key_in_use';
end $$;
