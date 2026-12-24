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

create or replace function jobs.idempotency_key(job uuid, name text) returns uuid language sql immutable as $$
    select md5(idempotency_key.job::text || '/key:' || idempotency_key.name)::uuid
$$;

create or replace function jobs.enqueue(job_id uuid, queue_name text, message json, headers jsonb, dedup_key text, delay interval, sent_at timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
    prior jobs.job;
begin
    lock table jobs.job in row exclusive mode;
    loop
        insert into jobs.job (id, queue, message, headers, key, visible_at, enqueued_at) values (job_id, queue_name, enqueue.message, enqueue.headers, dedup_key, jobs.visible_after(delay), sent_at)
            on conflict do nothing returning id into got;
        if got is not null then
            perform jobs.notify_workers(queue_name);
            return got;
        end if;
        select * into prior from jobs.job j where j.id = job_id;
        if found then
            if (prior.queue, prior.key, prior.message::jsonb, jobs.without_trace(prior.headers)) is distinct from (queue_name, dedup_key, enqueue.message::jsonb, jobs.without_trace(enqueue.headers)) then
                raise exception 'job % already holds a different send', job_id using errcode = 'JB004';
            end if;
            return job_id;
        end if;
        select j.id into got from jobs.job j where j.queue = queue_name and j.key = dedup_key and j.state = 'waiting';
        if got is not null then
            return got;
        end if;
    end loop;
end $$;

create or replace function jobs.enqueue_outbox(id uuid, queue text, message json, headers jsonb, key text, signal text, delay interval) returns void language plpgsql as $$
#variable_conflict use_column
begin
    insert into jobs.outbox as o (id, queue, message, headers, key, signal, delay, digest)
        values (enqueue_outbox.id, enqueue_outbox.queue, enqueue_outbox.message, enqueue_outbox.headers, enqueue_outbox.key, enqueue_outbox.signal, enqueue_outbox.delay,
                jobs.digest(enqueue_outbox.queue, enqueue_outbox.id, enqueue_outbox.signal, enqueue_outbox.key, enqueue_outbox.delay, enqueue_outbox.message, enqueue_outbox.headers))
        on conflict (id) do update set digest = o.digest where o.digest = excluded.digest;
    if not found then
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
    if named.retired then
        raise exception 'queue or stream % has retired', send.name using errcode = 'JB006';
    end if;
    if send.delay < interval '0' then
        raise exception 'queue % takes no negative delay', send.name using errcode = 'JB003';
    end if;
    if named.stream and send.delay is not null then
        raise exception 'stream % takes no delay', send.name using errcode = 'JB003';
    end if;
    if named.remote_app is not null then
        perform jobs.enqueue_outbox(made, send.name, send.message, send.headers, send.key, null, send.delay);
        return made;
    end if;
    perform send.message::jsonb;
    if named.stream then
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at) values (made, send.name, send.key, send.message, send.headers, clock_timestamp()) on conflict do nothing;
        perform jobs.notify_relay(null);
        return made;
    end if;
    return jobs.enqueue(made, send.name, send.message, send.headers, send.key, send.delay, clock_timestamp());
end $$;

create or replace function jobs.enqueue_scheduled(name text, due timestamptz, first boolean, schedule_name text default null) returns timestamptz language plpgsql as $$
#variable_conflict use_column
declare
    queue jobs.queue;
    written timestamptz;
    last timestamptz;
begin
    if schedule_name is null then
        perform from jobs.queue q where q.name = enqueue_scheduled.name for no key update;
        queue := jobs.require_local_queue(enqueue_scheduled.name, false);
        update jobs.queue q set last_scheduled_at = due
            where q.name = enqueue_scheduled.name and (q.last_scheduled_at is null or not first and q.last_scheduled_at < due)
            returning q.last_scheduled_at into written;
        last := queue.last_scheduled_at;
    else
        perform from jobs.queue q where q.name = enqueue_scheduled.name for key share;
        queue := jobs.require_local_queue(enqueue_scheduled.name, false);
        insert into jobs.schedule as s (queue, name, last_scheduled_at) values (enqueue_scheduled.name, schedule_name, due)
            on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at
            where not first and s.last_scheduled_at < excluded.last_scheduled_at
            returning s.last_scheduled_at into written;
        if not found then
            select s.last_scheduled_at into last from jobs.schedule s where s.queue = enqueue_scheduled.name and s.name = schedule_name;
        end if;
    end if;
    if written is not null and not queue.retired then
        perform jobs.enqueue(uuidv7(), enqueue_scheduled.name, to_json(to_char(enqueue_scheduled.due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, null, clock_timestamp());
    end if;
    return coalesce(written, last);
end $$;

create or replace function jobs.lock_leased_job(job uuid, delivery uuid) returns jobs.job language plpgsql as $$
declare
    got jobs.job;
begin
    lock table jobs.job in row exclusive mode;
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
    where q.name = dead_letters.name and q.remote_app is null and j.state = 'dead' and j.finished_at > clock_timestamp() - q.retention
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
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    observed timestamptz := clock_timestamp();
begin
    return query
    with candidates as (
        select w.id, w.visible_at, w.attempt >= lease.attempts as exhausted,
               octet_length(w.message::text)::bigint + octet_length(w.headers::text) + pg_column_size(w.id) * 2
                 + pg_column_size(w.attempt) + pg_column_size(w.enqueued_at) as bytes
        from jobs.job w
        where not named.paused and w.queue = lease.name and w.stream_group = lease.group_name and w.state = 'waiting' and w.visible_at between named.visible_from and observed
          and (w.delivery is null or w.lease_until <= observed)
          and (w.run_version is null or w.run_version = lease.version or latest) and jobs.is_first(w)
        order by w.visible_at, w.id limit (lease.wanted::bigint * 4) for update skip locked
    ), ranked as (
        select c.*, sum(case when c.exhausted then 0 else c.bytes end) over ordered as spent,
               count(*) filter (where not c.exhausted) over ordered as eligible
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
        from ranked r where j.id = r.id and (r.exhausted or (r.eligible <= lease.wanted and (r.spent <= budget or r.spent = r.bytes)))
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

create or replace function jobs.renew(ids uuid[], deliveries uuid[], lease interval) returns setof jobs.lease_status language plpgsql as $$
begin
    lock table jobs.job in row exclusive mode;
    return query
    with asked as (select a.id, a.delivery, a.n from unnest(renew.ids, renew.deliveries) with ordinality a (id, delivery, n)),
         unlocked as (select j.id, j.delivery from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery
                  where j.lease_until > clock_timestamp() for update of j skip locked),
         moved as (update jobs.job j set lease_until = clock_timestamp() + renew.lease, visible_at = jobs.visible_after(renew.lease)
                   from unlocked f where j.id = f.id returning j.id, f.delivery)
    select case when m.id is not null then 'applied'::jobs.lease_status
                when exists (select from jobs.job j where j.id = a.id and j.delivery = a.delivery and j.lease_until > clock_timestamp()) then 'busy'
                else 'lost' end
    from asked a left join moved m on m.id = a.id and m.delivery = a.delivery order by a.n;
end $$;

create or replace function jobs.settle(ids uuid[], deliveries uuid[], dispositions text[], delays interval[]) returns setof jobs.lease_status language plpgsql as $$
begin
    lock table jobs.job in row exclusive mode;
    return query
    with asked as (select a.id, a.delivery, a.disposition, a.delay, a.n from unnest(settle.ids, settle.deliveries, settle.dispositions, settle.delays) with ordinality a (id, delivery, disposition, delay, n)),
         unlocked as (select j.id, j.delivery, j.lease_until, j.replayed, (select count(*) from jobs.workflow_step o where o.job = j.id) as recorded from jobs.job j
                  join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked),
         decided as (select distinct on (f.id, f.delivery) f.id, f.delivery, a.delay, a.disposition as requested,
                     case when a.disposition = 'done' and f.replayed < f.recorded then 'diverged' else a.disposition end as disposition
                     from unlocked f join asked a on a.id = f.id and a.delivery = f.delivery
                     where f.lease_until > clock_timestamp() order by f.id, f.delivery, a.n),
         removed as (delete from jobs.job j using decided d where j.id = d.id and d.disposition = 'done' and j.stream_group <> ''
                     returning j.id, d.delivery, d.requested, d.delay, j.queue, jobs.unblocks(j) as unblocks),
         moved as (update jobs.job j
                   set state = case when d.disposition = 'done' then 'done' when d.disposition in ('retry', 'release') then 'waiting' else 'dead' end::jobs.job_state,
                       attempt = j.attempt - case when d.disposition = 'release' then 1 else 0 end,
                       finished_at = case when d.disposition not in ('retry', 'release') then clock_timestamp() end,
                       visible_at = case when d.disposition in ('retry', 'release') then jobs.visible_after(d.delay) else j.visible_at end,
                       dead_cause = case when d.disposition not in ('done', 'retry', 'release') then d.disposition::jobs.dead_letter_cause end,
                       delivery = null, lease_until = null
                   from decided d where j.id = d.id and not (d.disposition = 'done' and j.stream_group <> '')
                   returning j.id, d.delivery, d.requested, d.delay, j.queue, j.state = 'waiting' or jobs.unblocks(j) as unblocks),
         ended as (select * from removed union all select * from moved),
         woken as (select jobs.notify_workers(w.queue) from (select distinct e.queue from ended e where e.unblocks) w),
         recorded as (insert into jobs.attempt_result (job, delivery, disposition, delay)
                      select e.id, e.delivery, e.requested, e.delay from ended e
                      on conflict do nothing returning job, delivery, disposition, delay)
    select case when exists (
                    select from recorded r where r.job = a.id and r.delivery = a.delivery and r.disposition = a.disposition and r.delay is not distinct from a.delay
                ) or exists (
                    select from jobs.attempt_result r where r.job = a.id and r.delivery = a.delivery and r.disposition = a.disposition and r.delay is not distinct from a.delay
                ) then 'applied'::jobs.lease_status
                when exists (select from jobs.job j where j.id = a.id and j.delivery = a.delivery and j.lease_until > clock_timestamp())
                  and not exists (select from unlocked f where f.id = a.id and f.delivery = a.delivery) then 'busy'
                else 'lost' end
    from asked a cross join (select count(*) from woken) woke order by a.n;
end $$;

create or replace function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql as $$
declare
    got jobs.job;
    recorded int;
begin
    lock table jobs.job in row exclusive mode;
    perform from jobs.job j where j.id = complete.id for update;
    if exists (select from jobs.attempt_result s where s.job = complete.id and s.delivery = complete.delivery and s.disposition = 'done') then
        return false;
    end if;
    got := jobs.lock_leased_job(complete.id, complete.delivery);
    select count(*) into recorded from jobs.workflow_step o where o.job = complete.id;
    if got.replayed < recorded then
        raise exception 'job % completes having replayed % of its % recorded operations', complete.id, got.replayed, recorded using errcode = 'JB004';
    end if;
    perform jobs.set_operation_context(complete.id, 0);
    delete from jobs.job j where j.id = complete.id and j.stream_group <> '';
    update jobs.job j set state = 'done', finished_at = clock_timestamp(), delivery = null, lease_until = null where j.id = complete.id;
    insert into jobs.attempt_result (job, delivery, disposition) values (complete.id, complete.delivery, 'done');
    if jobs.unblocks(got) then
        perform jobs.notify_workers(got.queue);
    end if;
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
    with active as materialized (select q.name from jobs.queue q where q.name = retire_queue.name and not q.retired for update)
    update jobs.queue q set retired = true, paused = false from active where q.name = active.name;
    if found then
        perform jobs.notify_workers(retire_queue.name);
    end if;
    return found;
end $$;

create or replace function jobs.advance_visibility_floor() returns boolean language plpgsql as $$
declare
    taken timestamptz := clock_timestamp();
    writers text[] := array(select l.virtualtransaction from pg_locks l
                            where l.locktype = 'relation' and l.database = (select d.oid from pg_database d where d.datname = current_database())
                              and l.relation = 'jobs.job'::regclass and l.mode = 'RowExclusiveLock');
    sampled jobs.installation;
begin
    select * into sampled from jobs.installation for update;
    if sampled.floor_sampled_at is not null and exists (select from pg_locks l where l.virtualtransaction = any(sampled.floor_writers)) then
        return false;
    end if;
    if sampled.floor_sampled_at is not null and cardinality(sampled.floor_writers) = 0 and cardinality(writers) = 0
        and not exists (select from jobs.job j where j.state = 'waiting') then
        return false;
    end if;
    if sampled.floor_sampled_at is not null then
        update jobs.queue q
            set visible_from = greatest(q.visible_from, least(sampled.floor_sampled_at, coalesce((
                select min(w.visible_at) from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = q.name) held cross join lateral (
                    select j.visible_at from jobs.job j where j.queue = q.name and j.stream_group = held.name and j.state = 'waiting' and j.visible_at >= q.visible_from order by j.visible_at limit 1
                ) w), sampled.floor_sampled_at)))
            where q.remote_app is null;
    end if;
    update jobs.installation set floor_sampled_at = taken, floor_writers = writers;
    return sampled.floor_sampled_at is not null;
end $$;
