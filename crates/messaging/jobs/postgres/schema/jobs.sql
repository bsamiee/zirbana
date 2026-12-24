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
    select set_config('jobs_operation.sent', case when current_setting('jobs_operation.job', true) = set_operation_context.job::text
                                                   and current_setting('jobs_operation.position', true) = set_operation_context.step::text
                                                  then current_setting('jobs_operation.sent', true) else '0' end, true),
           set_config('jobs_operation.job', set_operation_context.job::text, true), set_config('jobs_operation.position', set_operation_context.step::text, true)
$$;

create or replace function jobs.enqueue(job_id uuid, queue_name text, message json, headers jsonb, dedup_key text, delay interval, sent_at timestamptz) returns uuid language plpgsql as $$
declare
    prior jobs.job;
    got uuid;
begin
    select * into prior from jobs.job j where j.id = job_id;
    if not found then
        insert into jobs.job as j (id, queue, message, headers, key, visible_at, enqueued_at)
            values (job_id, queue_name, enqueue.message, enqueue.headers, dedup_key, jobs.visible_after(delay), sent_at)
            on conflict (queue, key) where state = 'waiting' and key is not null do select returning j.id into got;
        if got = job_id then
            perform jobs.notify_workers(queue_name);
        end if;
        return got;
    end if;
    if (prior.queue, prior.key, prior.message::jsonb, jobs.without_trace(prior.headers)) is distinct from (queue_name, dedup_key, enqueue.message::jsonb, jobs.without_trace(enqueue.headers)) then
        raise exception 'job % already holds a different send', job_id using errcode = 'JB004';
    end if;
    return job_id;
end $$;

create or replace function jobs.enqueue_outbox(id uuid, queue text, message json, headers jsonb, key text, signal text, delay interval) returns void language plpgsql as $$
#variable_conflict use_column
declare
    held uuid;
begin
    insert into jobs.outbox as o (id, queue, message, headers, key, signal, delay, digest)
        values (enqueue_outbox.id, enqueue_outbox.queue, enqueue_outbox.message, enqueue_outbox.headers, enqueue_outbox.key, enqueue_outbox.signal, enqueue_outbox.delay,
                jobs.digest(enqueue_outbox.queue, enqueue_outbox.id, enqueue_outbox.signal, enqueue_outbox.key, enqueue_outbox.delay, enqueue_outbox.message, enqueue_outbox.headers))
        on conflict (id) do select where o.digest = excluded.digest returning o.id into held;
    if held is null then
        raise exception 'outbox message % already holds a different send', enqueue_outbox.id using errcode = 'JB004';
    end if;
    perform jobs.notify_relay(enqueue_outbox.queue);
end $$;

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

create or replace function jobs.enqueue_scheduled(name text, due timestamptz, first boolean, schedule_name text default '') returns timestamptz language plpgsql as $$
#variable_conflict use_column
declare
    named jobs.queue;
begin
    perform from jobs.queue q where q.name = enqueue_scheduled.name for key share;
    named := jobs.require_local_queue(enqueue_scheduled.name, false);
    insert into jobs.schedule as s (queue, name, last_scheduled_at) values (enqueue_scheduled.name, schedule_name, due)
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where not first and s.last_scheduled_at < excluded.last_scheduled_at;
    if not found then
        return (select s.last_scheduled_at from jobs.schedule s where s.queue = enqueue_scheduled.name and s.name = schedule_name);
    end if;
    if not named.retired then
        perform jobs.enqueue(uuidv7(), named.name, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, null, clock_timestamp());
    end if;
    return due;
end $$;

create or replace function jobs.lock_leased_job(job uuid, delivery uuid) returns jobs.job language plpgsql as $$
declare
    got jobs.job;
begin
    select * into got from jobs.job j where j.id = lock_leased_job.job for update;
    if (found and got.delivery is not distinct from lock_leased_job.delivery and got.lease_until > clock_timestamp()) is not true then
        raise exception 'delivery % of job % no longer holds its lease', lock_leased_job.delivery, lock_leased_job.job using errcode = 'JB001';
    end if;
    return got;
end $$;

create or replace function jobs.dead_letters(name text, wanted int, caused text default null, after_at timestamptz default null, after_id uuid default null)
    returns table (id uuid, attempt int, cause text, enqueued timestamptz, finished timestamptz, headers jsonb, payload json, stream_group text, stream_position bigint)
    language sql as $$
    select j.id, j.attempt, j.dead_cause::text, j.enqueued_at, j.finished_at,
           j.headers::jsonb, j.message, nullif(j.stream_group, ''), j.stream_position
    from jobs.job j join jobs.queue q on q.name = j.queue
    where q.name = dead_letters.name and q.remote_app is null and j.state = 'dead' and j.finished_at > statement_timestamp() - q.retention
      and (dead_letters.caused is null or j.dead_cause::text = dead_letters.caused)
      and (dead_letters.after_at is null or (j.finished_at, j.id) > (dead_letters.after_at, dead_letters.after_id))
    order by j.finished_at, j.id limit dead_letters.wanted
$$;

create or replace function jobs.replay(id uuid) returns text language plpgsql as $$
declare
    replayed text;
begin
    update jobs.job j set state = 'waiting', attempt = 0, replayed = 0, finished_at = null,
                            visible_at = jobs.visible_after(null), dead_cause = null
    from jobs.queue q
    where j.id = replay.id and q.name = j.queue and q.remote_app is null
      and j.state = 'dead' and j.finished_at > clock_timestamp() - q.retention returning j.queue into replayed;
    if found then
        perform jobs.notify_workers(replayed);
        return 'queued';
    end if;
    return 'unavailable';
exception when unique_violation then
    return 'key_in_use';
end $$;

create or replace function jobs.route_to_version(name text, version text) returns void language sql as $$
    insert into jobs.worker_version (queue, version, first_leased_at)
        select q.name, route_to_version.version, greatest(clock_timestamp(),
            (select max(c.first_leased_at) + interval '1 microsecond' from jobs.worker_version c where c.queue = q.name))
        from jobs.require_local_queue(route_to_version.name, false) q
        on conflict (queue, version) do update set first_leased_at = excluded.first_leased_at;
    select jobs.notify_workers(route_to_version.name);
$$;

create or replace function jobs.is_latest(name text, version text) returns boolean language sql stable as $$
    select is_latest.version is not null and not exists (
        select from jobs.worker_version c where c.queue = is_latest.name and c.version <> is_latest.version
            and c.first_leased_at > coalesce((select o.first_leased_at from jobs.worker_version o where o.queue = is_latest.name and o.version = is_latest.version), 'infinity'))
$$;

create or replace function jobs.is_first(waiting jobs.job) returns boolean language sql stable as $$
    select waiting.ordering_key is null or not exists (
        select from jobs.job e where e.queue = waiting.queue and e.stream_group = waiting.stream_group and e.ordering_key = waiting.ordering_key
            and e.state = 'waiting' and e.stream_group <> '' and e.stream_position < waiting.stream_position)
$$;

create or replace function jobs.lease(name text, attempts int, wanted int, lease interval, version text, group_name text default '')
    returns table (id uuid, delivery uuid, attempt int, enqueued_at timestamptz, headers jsonb, message json, stream_position bigint) language plpgsql as $$
#variable_conflict use_column
declare
    named jobs.queue := jobs.require_local_queue(lease.name, lease.group_name <> '');
    latest boolean := jobs.is_latest(lease.name, lease.version);
    observed timestamptz := clock_timestamp();
begin
    return query
    with candidates as (
        select w.id, w.visible_at, w.attempt >= lease.attempts as exhausted, case when w.attempt < lease.attempts then octet_length(w.message::text)::bigint end as bytes
        from jobs.job w
        where not named.paused and w.queue = lease.name and w.stream_group = lease.group_name and w.state = 'waiting' and w.visible_at between named.visible_from and observed
          and (w.delivery is null or w.lease_until <= observed)
          and (w.run_version is null or w.run_version = lease.version or latest) and jobs.is_first(w)
        order by w.visible_at, w.id limit (lease.wanted::bigint * 4) for update skip locked
    ), ranked as (
        select c.*, count(c.bytes) over ordered as eligible, sum(c.bytes) over ordered as spent
        from candidates c window ordered as (order by c.visible_at, c.id)
    ), claimed as (
        update jobs.job j
        set attempt = j.attempt + case when r.exhausted then 0 else 1 end,
            state = case when r.exhausted then 'dead' else 'waiting' end::jobs.job_state,
            dead_cause = case when r.exhausted then 'attempts' end::jobs.dead_letter_cause,
            finished_at = case when r.exhausted then observed end,
            delivery = case when not r.exhausted then uuidv7() end,
            lease_until = case when not r.exhausted then observed + lease.lease end,
            visible_at = case when r.exhausted then j.visible_at else jobs.visible_after(lease.lease) end,
            replayed = 0, lease_version = lease.version,
            run_version = case when j.run_version is not null and not r.exhausted then lease.version else j.run_version end
        from ranked r where j.id = r.id and (r.exhausted or r.eligible <= lease.wanted and (r.eligible = 1 or r.spent <= pg_size_bytes(current_setting('work_mem'))))
        returning j.id, j.delivery, j.attempt, j.enqueued_at, j.headers::jsonb as headers, j.message, j.stream_position, r.visible_at as prior
    )
    select c.id, c.delivery, c.attempt, c.enqueued_at, c.headers, c.message, c.stream_position from claimed c
    where c.delivery is not null order by c.stream_position, c.prior, c.id;
    if lease.version is not null and found then
        insert into jobs.worker_version (queue, version, first_leased_at) values (lease.name, lease.version, observed) on conflict do nothing;
    end if;
end $$;

create or replace function jobs.next_visible(name text, version text, group_name text default '') returns table (due bigint, unread boolean) language sql stable as $$
    select (select (extract(epoch from w.visible_at - clock_timestamp()) * 1000000)::bigint
            from jobs.job w
            where w.queue = q.name and w.stream_group = next_visible.group_name and w.state = 'waiting' and w.visible_at >= q.visible_from and jobs.is_first(w)
              and (w.run_version is null or w.run_version = next_visible.version or jobs.is_latest(q.name, next_visible.version))
            order by w.visible_at limit 1),
           exists (select from jobs.consumer_group g where g.stream = q.name and g.name = next_visible.group_name and jobs.has_unread(g))
    from jobs.queue q where q.name = next_visible.name and not q.paused
$$;

create or replace function jobs.cancel(name text, id uuid) returns boolean language plpgsql as $$
declare
    unblocked boolean;
begin
    update jobs.job j set state = 'done', cancelled = true, finished_at = clock_timestamp(), delivery = null, lease_until = null
        where j.queue = cancel.name and j.id = cancel.id and j.state = 'waiting' returning jobs.unblocks(j) into unblocked;
    if unblocked then
        perform jobs.notify_workers(cancel.name);
    end if;
    return unblocked is not null;
end $$;

create or replace function jobs.renew(ids uuid[], deliveries uuid[], lease interval) returns setof jobs.lease_status language sql as $$
    with asked as (select * from unnest(renew.ids, renew.deliveries) with ordinality a (id, delivery, n)),
         held as (select j.id, j.lease_until > clock_timestamp() as live from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked),
         moved as (update jobs.job j set lease_until = clock_timestamp() + renew.lease, visible_at = jobs.visible_after(renew.lease) from held h where j.id = h.id and h.live)
    select case when h.live or exists (select from jobs.attempt_result r where r.job = a.id and r.delivery = a.delivery) then 'applied'
                when h.id is null and exists (select from jobs.job j where j.id = a.id and j.delivery = a.delivery) then 'busy'
                else 'lost' end::jobs.lease_status
    from asked a left join held h on h.id = a.id order by a.n
$$;

create or replace function jobs.settle(ids uuid[], deliveries uuid[], dispositions text[], delays interval[]) returns setof jobs.lease_status language sql as $$
    with asked as (select * from unnest(settle.ids, settle.deliveries, settle.dispositions, settle.delays) with ordinality a (id, delivery, requested, delay, n)),
         held as (select j.id, a.delivery, a.requested, a.delay, j.lease_until > clock_timestamp() as live,
                         case when a.requested = 'done' and j.replayed < (select count(*) from jobs.workflow_step o where o.job = j.id) then 'diverged' else a.requested end as disposition
                  from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked),
         removed as (delete from jobs.job j using held h where j.id = h.id and h.live and h.disposition = 'done' and j.stream_group <> '' returning j.queue, jobs.unblocks(j) as wakes),
         moved as (update jobs.job j
                   set state = case when h.disposition = 'done' then 'done' when h.disposition in ('retry', 'release') then 'waiting' else 'dead' end::jobs.job_state,
                       attempt = j.attempt - case when h.disposition = 'release' then 1 else 0 end,
                       finished_at = case when h.disposition not in ('retry', 'release') then clock_timestamp() end,
                       visible_at = case when h.disposition in ('retry', 'release') then jobs.visible_after(h.delay) else j.visible_at end,
                       dead_cause = case when h.disposition not in ('done', 'retry', 'release') then h.disposition::jobs.dead_letter_cause end,
                       delivery = null, lease_until = null
                   from held h where j.id = h.id and h.live and not (h.disposition = 'done' and j.stream_group <> '')
                   returning j.queue, j.state = 'waiting' or jobs.unblocks(j) as wakes),
         recorded as (insert into jobs.attempt_result (job, delivery, disposition, delay) select h.id, h.delivery, h.requested, h.delay from held h where h.live),
         woken as (select jobs.notify_workers(w.queue) from (select queue from removed where wakes union select queue from moved where wakes) w)
    select case when h.live or exists (select from jobs.attempt_result r where r.job = a.id and r.delivery = a.delivery
                                       and r.disposition = a.requested and r.delay is not distinct from a.delay) then 'applied'
                when h.id is null and exists (select from jobs.job j where j.id = a.id and j.delivery = a.delivery) then 'busy'
                else 'lost' end::jobs.lease_status
    from asked a left join held h on h.id = a.id cross join (select count(*) from woken) woke order by a.n
$$;

create or replace function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql as $$
declare
    got jobs.job;
begin
    perform from jobs.job j where j.id = complete.id for update;
    if exists (select from jobs.attempt_result r where r.job = complete.id and r.delivery = complete.delivery and r.disposition = 'done') then
        return false;
    end if;
    got := jobs.lock_leased_job(complete.id, complete.delivery);
    if got.replayed < (select count(*) from jobs.workflow_step o where o.job = complete.id) then
        raise exception 'job % completes having replayed % of its recorded operations', complete.id, got.replayed using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(complete.id, 0);
    perform jobs.settle(array[complete.id], array[complete.delivery], array['done'], array[null::interval]);
    return true;
end $$;

create or replace function jobs.pause(name text, paused boolean) returns boolean language plpgsql as $$
begin
    update jobs.queue q set paused = pause.paused where q.name = pause.name and q.remote_app is null and q.paused is distinct from pause.paused;
    if found then
        perform jobs.notify_workers(pause.name);
    end if;
    return found;
end $$;

create or replace function jobs.retire_queue(name text) returns boolean language plpgsql as $$
begin
    perform from jobs.queue q where q.name = retire_queue.name for update;
    update jobs.queue q set retired = true, paused = false where q.name = retire_queue.name and not q.retired;
    if found then
        perform jobs.notify_workers(retire_queue.name);
    end if;
    return found;
end $$;
